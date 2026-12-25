//! Cloud mode: one server, many workspaces. Each workspace is its own single-writer Engine
//! (its own log in SQLite under the data dir, or rows in a shared Postgres), opened on first use.
//! Access is by bearer token; a token belongs to one workspace and has a role:
//!   agent    — hooks, MCP, coordination (claim, task, decide, remember, sync…)
//!   operator — everything an agent can do, plus interventions (pause, freeze, unlock others, wake…)
//!   admin    — operator + managing tokens
//! `accounts.rs` keeps the tokens, `cloud_api.rs` is the way in over HTTP.

use crate::access::{self, Access, Refusal};
use crate::accounts::{hash, valid_ws, Accounts, TokenInfo};
use crate::engine::Engine;
use crate::identities::{edge_of, reserved};
use crate::model::{now_ms, slug_kind, Body, Ms, State};
use crate::params::ps;
use crate::store::StoreCfg;
use crate::sync::Mutex;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

pub struct Cloud {
    pub dir: PathBuf,
    pub db_url: Option<String>,
    pub accounts: Mutex<Accounts>,
    engines: Mutex<HashMap<String, Arc<Engine>>>,
    /// opening a workspace claims its epoch: two concurrent opens would fence each other
    opening: Mutex<()>,
    /// (workspace, agent id) → the token name that speaks for it (agents not on an edge)
    owners: Mutex<HashMap<(String, String), String>>,
    /// credentials that worked, and when they were checked (`checked`)
    tokens: Mutex<HashMap<String, (TokenInfo, Ms)>>,
    /// hashes of credentials that failed in the last minute: a flood of bad tokens never
    /// reaches the database
    bad: Mutex<HashMap<String, Ms>>,
    /// request budgets: credential or client address -> (tokens left, refilled at)
    budgets: Mutex<HashMap<String, (f64, Ms)>>,
    /// credentials (their hashes) that were good once: only these have a budget of their own
    known: Mutex<HashSet<String>>,
    /// Google sign-in (Firebase Auth); None = links and tokens only
    pub firebase: Option<crate::auth::Firebase>,
}

/// How long a check of a credential counts: a hook must not pay a database round trip.
const CHECK_HOLDS: Ms = 60_000;

/// A session's key among the checked credentials: it is checked per workspace (membership), a
/// token is not.
fn session_key(sess: &str, ws: &str) -> String {
    format!("sess:{sess}#{ws}")
}

impl Cloud {
    pub fn open(dir: PathBuf) -> Result<Arc<Cloud>, String> {
        let db_url = std::env::var("DATABASE_URL").ok().filter(|u| u.starts_with("postgres"));
        let mut accounts = Accounts::open(&dir, db_url.as_deref())?;
        // which token each agent without a machine belongs to survives a restart
        let owners: HashMap<(String, String), String> = accounts.bindings()?.into_iter().map(|(ws, agent, token)| ((ws, agent), token)).collect();
        Ok(Arc::new(Cloud {
            dir,
            db_url,
            accounts: Mutex::new(accounts),
            engines: Default::default(),
            opening: Default::default(),
            owners: Mutex::new(owners),
            tokens: Default::default(),
            bad: Default::default(),
            budgets: Default::default(),
            known: Default::default(),
            firebase: crate::auth::Firebase::from_env(),
        }))
    }

    /// The workspace's engine, opened (snapshot + replay) on first use and kept warm.
    pub fn engine(&self, ws: &str) -> Result<Arc<Engine>, String> {
        if let Some(e) = self.engines.lock().unwrap().get(ws) {
            return Ok(e.clone());
        }
        let _opening = self.opening.lock().unwrap();
        if let Some(e) = self.engines.lock().unwrap().get(ws) {
            return Ok(e.clone());
        }
        if !valid_ws(ws) || !self.accounts.lock().unwrap().workspace_exists(ws) {
            return Err("no such workspace".into());
        }
        let cfg = match &self.db_url {
            Some(url) => StoreCfg::Postgres { url: url.clone(), workspace: ws.to_string() },
            None => StoreCfg::Sqlite,
        };
        let e = Engine::open_cfg(&self.dir.join("ws").join(ws), &cfg, true).map_err(|e| e.to_string())?;
        let mut map = self.engines.lock().unwrap();
        let e = map.entry(ws.to_string()).or_insert(e).clone();
        // each workspace has its own housekeeping
        let e2 = e.clone();
        if let Ok(h) = tokio::runtime::Handle::try_current() {
            h.spawn(async move {
                let mut t = tokio::time::interval(std::time::Duration::from_secs(5));
                loop {
                    t.tick().await;
                    let e = e2.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        e.tick();
                        crate::recall::look_again(&e);
                    })
                    .await;
                }
            });
        }
        Ok(e)
    }

    pub fn open_engines(&self) -> Vec<Arc<Engine>> {
        self.engines.lock().unwrap().values().cloned().collect()
    }

    /// Before exit: snapshot every open workspace and let the log catch up.
    pub fn shutdown(&self) {
        for e in self.open_engines() {
            e.snapshot_now();
            e.wait_durable(e.version(), 5_000);
        }
    }

    /// Only what is already in memory: a credential checked in the last minute, an open workspace.
    pub fn cached(&self, credential: &str, ws: &str) -> Option<(Arc<Engine>, TokenInfo)> {
        let info = match credential.strip_prefix("sess:") {
            Some(sess) => self.checked(&session_key(sess, ws))?,
            None => self.checked(credential)?,
        };
        Some((self.engines.lock().unwrap().get(ws).cloned()?, info))
    }

    fn checked(&self, key: &str) -> Option<TokenInfo> {
        self.tokens.lock().unwrap().get(key).filter(|(_, at)| now_ms() - at < CHECK_HOLDS).map(|(t, _)| t.clone())
    }

    /// A signed-in person acting in a workspace they belong to.
    pub fn auth_session(&self, sess: &str, ws: &str) -> Option<TokenInfo> {
        let key = session_key(sess, ws);
        if let Some(t) = self.checked(&key) {
            return Some(t);
        }
        let mut acc = self.accounts.lock().unwrap();
        let p = acc.session(sess)?;
        let role = acc.role_of(ws, &p.uid)?;
        drop(acc);
        let name = if p.name.is_empty() { p.email } else { p.name };
        let t = TokenInfo { workspace: ws.to_string(), name: name.clone(), role, owner: Some(p.uid), owner_name: Some(name) };
        self.tokens.lock().unwrap().insert(key, (t.clone(), now_ms()));
        Some(t)
    }

    /// Who a token is, if it works.
    pub fn auth(&self, token: &str) -> Option<TokenInfo> {
        if let Some(t) = self.checked(token) {
            return Some(t);
        }
        let (h, now) = (hash(token), now_ms());
        if self.bad.lock().unwrap().get(&h).is_some_and(|at| now - at < CHECK_HOLDS) {
            return None;
        }
        let Some(t) = self.accounts.lock().unwrap().check(token) else {
            let mut bad = self.bad.lock().unwrap();
            if bad.len() > 10_000 {
                bad.retain(|_, at| now - *at < CHECK_HOLDS);
            }
            bad.insert(h, now);
            return None;
        };
        self.tokens.lock().unwrap().insert(token.to_string(), (t.clone(), now));
        Some(t)
    }

    /// The accounts database, safe from an async handler too: the Postgres client blocks on a runtime
    /// of its own, which panics on an async worker thread.
    pub fn with_accounts<R>(&self, f: impl FnOnce(&mut Accounts) -> R) -> R {
        tokio::task::block_in_place(|| f(&mut self.accounts.lock().unwrap()))
    }

    /// Forget every cached credential: a revoked token stops at its next request, not a minute later.
    pub fn forget_credentials(&self) {
        self.tokens.lock().unwrap().clear();
    }

    /// Forget a session in every workspace.
    pub fn forget_session(&self, sess: &str) {
        let keys = session_key(sess, "");
        self.tokens.lock().unwrap().retain(|k, _| !k.starts_with(&keys));
    }

    /// This credential was good.
    pub fn vouch(&self, credential: &str) {
        let h = hash(credential);
        let mut known = self.known.lock().unwrap();
        if known.len() > 50_000 {
            known.clear();
        }
        known.insert(h);
    }

    /// Whether the credential was good once, since this server started.
    pub fn knows(&self, credential: &str) -> bool {
        self.known.lock().unwrap().contains(&hash(credential))
    }

    /// Token bucket: `rate` requests a second, bursts up to `burst`. False = over budget.
    pub fn spend(&self, key: &str, rate: f64, burst: f64) -> bool {
        self.afford(key, rate, burst, 1.0)
    }

    /// `spend` with a `cost`; 0 only asks whether there is budget left for one request.
    pub fn afford(&self, key: &str, rate: f64, burst: f64, cost: f64) -> bool {
        let now = now_ms();
        let mut b = self.budgets.lock().unwrap();
        if b.len() > 50_000 {
            b.retain(|_, (_, at)| now - *at < 600_000);
        }
        let (left, at) = b.entry(key.to_string()).or_insert((burst, now));
        *left = (*left + (now - *at) as f64 / 1000.0 * rate).min(burst);
        *at = now;
        if *left >= 1.0 {
            *left -= cost;
            true
        } else {
            false
        }
    }
}

impl Cloud {
    /// May this token speak for `agent`? An agent on an edge belongs to that edge's token; any
    /// other agent belongs to the first token that used it (`access::speaks_for` decides).
    pub fn bind_agent(&self, e: &Engine, ws: &str, token_name: &str, agent: &str) -> Result<(), String> {
        if reserved(agent) {
            return Err(refusal_text(Refusal::Reserved, agent));
        }
        let edge = machine_of(e, agent);
        self.bind_key(ws, token_name, agent, edge.as_deref()).map_err(|r| refusal_text(r, agent))
    }

    /// May this token speak for the session family of `session` (a session and its subagents,
    /// `<session>/<subagent>`)? State lets a family share its locks, tasks and notices, so a family
    /// belongs to one token, like an agent: the first that used it. Without this, a token could
    /// name its session after another token's (`<their session>/x`) and join that family.
    pub fn bind_family(&self, ws: &str, token_name: &str, kind: &str, session: &str) -> Result<(), String> {
        let family = session.split('/').next().unwrap_or(session);
        let key = format!("family:{kind}:{family}");
        self.bind_key(ws, token_name, &key, None).map_err(|_| format!("session {family} belongs to another token"))
    }

    /// The one binding step: `access::speaks_for` decides, and a first use binds `key` (an agent id
    /// or a session family) to the token, in memory and in the database.
    fn bind_key(&self, ws: &str, token_name: &str, key: &str, edge: Option<&str>) -> Result<(), Refusal> {
        let mut owners = self.owners.lock().unwrap();
        let k = (ws.to_string(), key.to_string());
        self.release_if_dead(&mut owners, &k, token_name);
        let bind = access::speaks_for(token_name, edge, owners.get(&k).map(String::as_str))?;
        if bind {
            self.remember_binding(ws, key, token_name);
            owners.insert(k, token_name.to_string());
        }
        Ok(())
    }

    /// An agent bound to a token that no longer works (revoked, expired, idle) is free again: after
    /// a token is rotated, the new one may speak for the old one's agents. Asked only when another
    /// token speaks for a bound agent, so the database is read only then.
    fn release_if_dead(&self, owners: &mut HashMap<(String, String), String>, key: &(String, String), token_name: &str) {
        let Some(bound) = owners.get(key).filter(|b| b.as_str() != token_name).cloned() else { return };
        self.with_accounts(|acc| {
            if acc.token_is_dead(&key.0, &bound) {
                if let Err(err) = acc.unbind(&key.0, &key.1, &bound) {
                    eprintln!("state: could not release {} in {} from revoked token {bound}: {err}", key.1, key.0);
                }
                owners.remove(key);
            }
        })
    }

    /// Store a new binding, so that it outlives this process. If the database refuses, the
    /// binding still holds until the server restarts.
    fn remember_binding(&self, ws: &str, agent: &str, token: &str) {
        if let Err(err) = self.with_accounts(|acc| acc.bind(ws, agent, token)) {
            eprintln!("state: could not store that {agent} in {ws} belongs to token {token}: {err}");
        }
    }

    /// Mark agents as belonging to the person behind the token they came through.
    pub fn own(&self, e: &Engine, info: &TokenInfo, agents: impl IntoIterator<Item = String>) {
        let (Some(owner), Some(owner_name)) = (&info.owner, &info.owner_name) else { return };
        let others = |agent: &String| e.read(|s| s.agents.get(agent).is_some_and(|a| a.owner.as_ref() != Some(owner)));
        // (a person's name is their own words, and stands in front of their agents' names)
        let owned = agents.into_iter().filter(others).map(|agent| Body::AgentOwner { agent, owner: owner.clone(), owner_name: crate::words::line(owner_name, 80) }).collect();
        let _ = e.commit("system", None, owned);
    }

    /// The one authorization step for every way in (RPC, remote MCP): the token's role decides
    /// which methods it may call, and an agent token's identity comes from the token, never from
    /// what the request claims.
    pub fn authorize(&self, e: &Engine, ws: &str, info: &TokenInfo, method: &str, params: &mut Value) -> Result<(), String> {
        if !params.is_object() {
            *params = json!({});
        }
        // the facts `access::decide` needs, read as the call itself will read them (`ps`: an empty
        // name is none). An agent token speaks as the agent the call names, or else as the token
        // itself, never as what the request claims otherwise
        let agent_token = info.role == "agent";
        let kind = ps(params, "kind").unwrap_or("agent").to_string();
        let agent = match ps(params, "agent") {
            Some(a) => a.to_string(),
            None => format!("{}-{}", slug_kind(&kind), slug_kind(&info.name)),
        };
        let edge = if agent_token { machine_of(e, &agent) } else { None };
        let pause = !agent_token && (method == "agent.control" || method == "agent.wake");
        let targets = if pause { reached(e, ps(params, "id").unwrap_or("")) } else { vec![] };
        let owners: Vec<Option<&str>> = targets.iter().map(|(_, owner)| owner.as_deref()).collect();
        let admin_token = ps(params, "role") == Some("admin");
        // checked and bound under one lock, so that two tokens can't both take a new agent
        let mut bindings = agent_token.then(|| self.owners.lock().unwrap());
        let key = (ws.to_string(), agent.clone());
        if let Some(b) = bindings.as_mut() {
            self.release_if_dead(b, &key, &info.name);
        }
        let bound_to = bindings.as_ref().and_then(|b| b.get(&key)).map(String::as_str);
        let verdict = access::decide(&info.role, &info.name, method, reserved(&kind), reserved(&agent), edge.as_deref(), bound_to, info.owner.as_deref(), &owners, admin_token);
        match verdict {
            Access::Refused(Refusal::NotYours(i)) => {
                let who = e.read(|s| s.agent_label(&targets[i].0));
                Err(format!("{who} is someone else's agent: only its owner or an admin can pause or wake it. Send it a note instead (note.send)."))
            }
            Access::Refused(r) => Err(refusal_text(r, &agent)),
            Access::Agent { bind } => {
                if let (true, Some(b)) = (bind, bindings.as_mut()) {
                    self.remember_binding(ws, &agent, &info.name);
                    b.insert(key, info.name.clone());
                }
                drop(bindings);
                let p = params.as_object_mut().unwrap();
                p.remove("by");
                p.remove("force");
                p.remove("others");
                // `from` names a note's sender: without it, the agent signs with its own label
                // (spec M-NOTE-2). Elsewhere it is a resource (edge.add's source) and stays.
                if method == "note.send" {
                    p.remove("from");
                }
                p.insert("agent".into(), json!(agent));
                Ok(())
            }
            Access::Operator => {
                if pause {
                    params["targets"] = targets.into_iter().map(|(agent, _)| json!(agent)).collect();
                }
                // operators act as "the human (via <token name>)" unless they speak as an agent or the
                // supervisor; and whatever person a call names, it is the one behind this token
                let me = format!("human via {}", info.name);
                // (in any spelling that reads as a person's, as `reserved` reads names)
                let person = |v: &str| reserved(v) && !supervisor(v);
                let named = |k: &str| ps(params, k).map(person);
                let (agent, from) = (named("agent"), method == "note.send" && named("from") == Some(true));
                if agent.is_none() && named("kind") == Some(true) && !crate::callers::KIND_IS_ITS_OWN.contains(&method) {
                    params["kind"] = json!("human");
                }
                // (`by` is who intervenes: this person, or the supervisor they run. A wake-up asked by
                // anyone else is refused, spec M-WAKE-1)
                let by = ps(params, "by").map(|by| !by.starts_with("supervisor") && (method != "agent.wake" || crate::reactor::is_operator(by)));
                let own = agent != Some(false) && by.is_none() && ps(params, "kind").is_none_or(|kind| kind == "human");
                if from {
                    params.as_object_mut().map(|p| p.remove("from"));
                }
                if own || by == Some(true) || from {
                    params["by"] = json!(me);
                }
                if agent == Some(true) && params["agent"] != "human" {
                    params["agent"] = json!(me);
                }
                crate::callers::by_the_human(method, params);
                Ok(())
            }
        }
    }
}

/// Whether a reserved name is the supervisor's, not a person's.
fn supervisor(name: &str) -> bool {
    let word: String = name.chars().filter(char::is_ascii_alphanumeric).collect::<String>().to_ascii_lowercase();
    word.trim_start_matches("the").starts_with("supervisor")
}

/// The machine an agent works on, if State knows the agent and it is on an edge.
fn machine_of(e: &Engine, agent: &str) -> Option<String> {
    e.read(|s| edge_of(&s.agents.get(agent)?.cwd).map(str::to_string))
}

/// The agents a pause or wake of `id` would reach, and the people they belong to. The call then
/// acts on exactly these (`targets`), not on what the name matches by the time it runs.
fn reached(e: &Engine, id: &str) -> Vec<(String, Option<String>)> {
    let mut agents = crate::rpc::resolve_agents(e, id);
    if !agents.iter().any(|a| a == id) {
        agents.push(id.to_string());
    }
    let with_owner = |s: &State, a: String| {
        let owner = s.agents.get(&a)?.owner.clone();
        Some((a, owner))
    };
    e.read(|s| agents.into_iter().filter_map(|a| with_owner(s, a)).collect())
}

/// What a refusal says.
pub fn refusal_text(r: Refusal, agent: &str) -> String {
    match r {
        Refusal::NeedsOperator => "this needs an operator token".into(),
        Refusal::Reserved => "an agent token cannot act as the human or the supervisor".into(),
        Refusal::OtherMachine => format!("{agent} belongs to another machine"),
        Refusal::OtherToken => format!("{agent} belongs to another token"),
        Refusal::NotYours(_) => "someone else's agent: only its owner or an admin can pause or wake it".into(),
        Refusal::AdminOnly => "only an admin can make admin tokens".into(),
        Refusal::UnknownRole => "this token's role is unknown to this server: ask an admin for a new token".into(),
    }
}
