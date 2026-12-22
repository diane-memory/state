//! Cloud mode: one server, many workspaces. Each workspace is its own single-writer Engine
//! (its own log in SQLite under the data dir, or rows in a shared Postgres), opened on first use.
//! Access is by bearer token; a token belongs to one workspace and has a role:
//!   agent    — hooks, MCP, coordination (claim, task, decide, remember, sync…)
//!   operator — everything an agent can do, plus interventions (pause, freeze, unlock others, wake…)
//!   admin    — operator + managing tokens
//! Tokens are stored only as SHA-256 hashes.

use crate::identities::{edge_of, reserved};
use crate::access::{self, Access, Refusal};
use crate::engine::Engine;
use crate::model::Body;
use crate::store::StoreCfg;
use axum::{
    body::Bytes,
    extract::{Path, Query, State as AxState},
    http::{header, HeaderMap, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::PathBuf;
use crate::sync::Mutex;
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct TokenInfo {
    pub workspace: String,
    pub name: String,
    pub role: String,
    /// the person behind the token (who connected the machine, or who is signed in)
    pub owner: Option<String>,
    pub owner_name: Option<String>,
}

enum Db {
    Sqlite(rusqlite::Connection),
    Pg(postgres::Client),
}

pub struct Accounts {
    db: Db,
}

/// A query parameter for either database.
pub enum Val {
    S(String),
    I(i64),
}

fn s(v: &str) -> Val {
    Val::S(v.to_string())
}

/// Random letters for a code people type: no 0/O, 1/I/L.
fn user_code() -> String {
    const A: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
    let t = new_token();
    let b = t.as_bytes();
    let c: String = (0..8).map(|i| A[(b[3 + i] as usize * 7 + b[11 + i] as usize) % A.len()] as char).collect();
    format!("{}-{}", &c[..4], &c[4..])
}

fn hash(token: &str) -> String {
    let d = Sha256::digest(token.as_bytes());
    d.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn new_token() -> String {
    let mut buf = [0u8; 24];
    use std::io::Read;
    // a token we cannot make random must never be issued
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut buf)).expect("no randomness for tokens (/dev/urandom)");
    format!("st_{}", buf.iter().map(|b| format!("{b:02x}")).collect::<String>())
}

pub fn valid_ws(id: &str) -> bool {
    (3..=48).contains(&id.len()) && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') && !id.starts_with('-')
}

fn slug(name: &str) -> String {
    let s: String = name.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let s = s.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    let s = if s.len() < 3 { format!("ws-{s}") } else { s };
    s.chars().take(40).collect()
}

impl Accounts {
    pub fn open(dir: &std::path::Path, db_url: Option<&str>) -> Result<Accounts, String> {
        let db = match db_url {
            Some(url) => {
                let mut c = crate::store::pg_connect(url)?;
                crate::store::pg_create(
                    &mut c,
                    "CREATE TABLE IF NOT EXISTS state_workspaces(id TEXT PRIMARY KEY, name TEXT NOT NULL, created BIGINT NOT NULL);
                     CREATE TABLE IF NOT EXISTS state_tokens(hash TEXT PRIMARY KEY, ws TEXT NOT NULL, name TEXT NOT NULL, role TEXT NOT NULL, created BIGINT NOT NULL);
                     CREATE TABLE IF NOT EXISTS state_users(uid TEXT PRIMARY KEY, email TEXT NOT NULL, name TEXT NOT NULL, created BIGINT NOT NULL);
                     CREATE TABLE IF NOT EXISTS state_members(ws TEXT NOT NULL, uid TEXT NOT NULL, role TEXT NOT NULL, PRIMARY KEY(ws, uid));
                     CREATE TABLE IF NOT EXISTS state_sessions(hash TEXT PRIMARY KEY, uid TEXT NOT NULL, created BIGINT NOT NULL);
                     CREATE TABLE IF NOT EXISTS state_devices(code TEXT PRIMARY KEY, user_code TEXT NOT NULL UNIQUE, name TEXT NOT NULL, created BIGINT NOT NULL, ws TEXT, token TEXT);
                     CREATE TABLE IF NOT EXISTS state_bindings(ws TEXT NOT NULL, agent TEXT NOT NULL, token TEXT NOT NULL, created BIGINT NOT NULL, PRIMARY KEY(ws, agent));",
                )?;
                crate::store::pg_schema(&mut c)?;
                Db::Pg(c)
            }
            None => {
                std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
                let c = rusqlite::Connection::open(dir.join("accounts.db")).map_err(|e| e.to_string())?;
                crate::store::wal(&c).map_err(|e| e.to_string())?;
                c.execute_batch(
                    "CREATE TABLE IF NOT EXISTS workspaces(id TEXT PRIMARY KEY, name TEXT NOT NULL, created INTEGER NOT NULL);
                     CREATE TABLE IF NOT EXISTS tokens(hash TEXT PRIMARY KEY, ws TEXT NOT NULL, name TEXT NOT NULL, role TEXT NOT NULL, created INTEGER NOT NULL);
                     CREATE TABLE IF NOT EXISTS state_users(uid TEXT PRIMARY KEY, email TEXT NOT NULL, name TEXT NOT NULL, created BIGINT NOT NULL);
                     CREATE TABLE IF NOT EXISTS state_members(ws TEXT NOT NULL, uid TEXT NOT NULL, role TEXT NOT NULL, PRIMARY KEY(ws, uid));
                     CREATE TABLE IF NOT EXISTS state_sessions(hash TEXT PRIMARY KEY, uid TEXT NOT NULL, created BIGINT NOT NULL);
                     CREATE TABLE IF NOT EXISTS state_devices(code TEXT PRIMARY KEY, user_code TEXT NOT NULL UNIQUE, name TEXT NOT NULL, created BIGINT NOT NULL, ws TEXT, token TEXT);
                     CREATE TABLE IF NOT EXISTS state_bindings(ws TEXT NOT NULL, agent TEXT NOT NULL, token TEXT NOT NULL, created BIGINT NOT NULL, PRIMARY KEY(ws, agent));",
                )
                .map_err(|e| e.to_string())?;
                Db::Sqlite(c)
            }
        };
        let mut acc = Accounts { db };
        // older databases: tokens gained an owner
        match &acc.db {
            Db::Sqlite(_) => {
                for col in ["owner TEXT", "expires INTEGER", "revoked INTEGER", "last_used INTEGER"] {
                    let _ = acc.exec(&format!("ALTER TABLE tokens ADD COLUMN {col}"), &[]);
                }
            }
            Db::Pg(_) => {
                for col in ["owner TEXT", "expires BIGINT", "revoked BIGINT", "last_used BIGINT"] {
                    let _ = acc.exec(&format!("ALTER TABLE state_tokens ADD COLUMN IF NOT EXISTS {col}"), &[]);
                }
            }
        }
        Ok(acc)
    }

    /// One statement on either database (`$1`-style placeholders).
    fn exec(&mut self, sql: &str, ps: &[Val]) -> Result<usize, String> {
        match &mut self.db {
            Db::Sqlite(c) => c.execute(&sql.replace('$', "?"), rusqlite::params_from_iter(ps.iter().map(|v| match v { Val::S(x) => rusqlite::types::Value::Text(x.clone()), Val::I(i) => rusqlite::types::Value::Integer(*i) }))).map_err(|e| e.to_string()),
            Db::Pg(c) => {
                let owned: Vec<Box<dyn postgres::types::ToSql + Sync>> = ps.iter().map(|v| -> Box<dyn postgres::types::ToSql + Sync> { match v { Val::S(x) => Box::new(x.clone()), Val::I(i) => Box::new(*i) } }).collect();
                let refs: Vec<&(dyn postgres::types::ToSql + Sync)> = owned.iter().map(|b| b.as_ref()).collect();
                c.execute(sql, &refs).map(|n| n as usize).map_err(|e| e.to_string())
            }
        }
    }

    /// Rows of text columns.
    fn rows(&mut self, sql: &str, ps: &[Val]) -> Result<Vec<Vec<String>>, String> {
        match &mut self.db {
            Db::Sqlite(c) => {
                let mut st = c.prepare(&sql.replace('$', "?")).map_err(|e| e.to_string())?;
                let n = st.column_count();
                let it = st
                    .query_map(rusqlite::params_from_iter(ps.iter().map(|v| match v { Val::S(x) => rusqlite::types::Value::Text(x.clone()), Val::I(i) => rusqlite::types::Value::Integer(*i) })), |r| (0..n).map(|i| r.get::<_, Option<String>>(i).map(|x| x.unwrap_or_default())).collect::<Result<Vec<_>, _>>())
                    .map_err(|e| e.to_string())?;
                it.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
            }
            Db::Pg(c) => {
                let owned: Vec<Box<dyn postgres::types::ToSql + Sync>> = ps.iter().map(|v| -> Box<dyn postgres::types::ToSql + Sync> { match v { Val::S(x) => Box::new(x.clone()), Val::I(i) => Box::new(*i) } }).collect();
                let refs: Vec<&(dyn postgres::types::ToSql + Sync)> = owned.iter().map(|b| b.as_ref()).collect();
                let rows = c.query(sql, &refs).map_err(|e| e.to_string())?;
                Ok(rows.iter().map(|r| (0..r.len()).map(|i| r.get::<_, Option<String>>(i).unwrap_or_default()).collect()).collect())
            }
        }
    }

    // ------------------------------------------------------------ people, sessions, devices

    pub fn upsert_user(&mut self, p: &crate::auth::Person) -> Result<(), String> {
        let now = crate::model::now_ms();
        self.exec("INSERT INTO state_users(uid,email,name,created) VALUES($1,$2,$3,$4) ON CONFLICT(uid) DO UPDATE SET email=excluded.email, name=excluded.name", &[s(&p.uid), s(&p.email), s(&p.name), Val::I(now)]).map(|_| ())
    }

    pub fn add_member(&mut self, ws: &str, uid: &str, role: &str) -> Result<(), String> {
        self.exec("INSERT INTO state_members(ws,uid,role) VALUES($1,$2,$3) ON CONFLICT(ws,uid) DO UPDATE SET role=excluded.role", &[s(ws), s(uid), s(role)]).map(|_| ())
    }

    pub fn role_of(&mut self, ws: &str, uid: &str) -> Option<String> {
        self.rows("SELECT role FROM state_members WHERE ws=$1 AND uid=$2", &[s(ws), s(uid)]).ok()?.into_iter().next().map(|r| r[0].clone())
    }

    pub fn workspace_name(&mut self, id: &str) -> String {
        let sql = match self.db { Db::Sqlite(_) => "SELECT name FROM workspaces WHERE id=$1", Db::Pg(_) => "SELECT name FROM state_workspaces WHERE id=$1" };
        self.rows(sql, &[s(id)]).ok().and_then(|r| r.into_iter().next()).map(|r| r[0].clone()).unwrap_or_else(|| id.to_string())
    }

    /// (workspace id, name, role) for everything a person belongs to.
    pub fn workspaces_of(&mut self, uid: &str) -> Vec<(String, String, String)> {
        let mine = self.rows("SELECT ws, role FROM state_members WHERE uid=$1 ORDER BY ws", &[s(uid)]).unwrap_or_default();
        mine.into_iter().map(|r| (r[0].clone(), self.workspace_name(&r[0]), r[1].clone())).collect()
    }

    pub fn new_session(&mut self, uid: &str) -> Result<String, String> {
        let t = new_token().replacen("st_", "ss_", 1);
        self.exec("INSERT INTO state_sessions(hash,uid,created) VALUES($1,$2,$3)", &[s(&hash(&t)), s(uid), Val::I(crate::model::now_ms())])?;
        Ok(t)
    }

    /// The person behind a session cookie (sessions last 30 days).
    pub fn session(&mut self, token: &str) -> Option<crate::auth::Person> {
        let since = crate::model::now_ms() - 30 * 86_400_000;
        let r = self.rows("SELECT u.uid, u.email, u.name FROM state_sessions s JOIN state_users u ON u.uid = s.uid WHERE s.hash=$1 AND s.created > $2", &[s(&hash(token)), Val::I(since)]).ok()?;
        r.into_iter().next().map(|r| crate::auth::Person { uid: r[0].clone(), email: r[1].clone(), name: r[2].clone() })
    }

    pub fn drop_session(&mut self, token: &str) {
        let _ = self.exec("DELETE FROM state_sessions WHERE hash=$1", &[s(&hash(token))]);
    }

    /// A machine asks to join: (device code it keeps, code the person confirms in the browser).
    pub fn device_start(&mut self, name: &str) -> Result<(String, String), String> {
        let now = crate::model::now_ms();
        let _ = self.exec("DELETE FROM state_devices WHERE created < $1", &[Val::I(now - 15 * 60_000)]);
        let (device, code) = (new_token().replacen("st_", "dc_", 1), user_code());
        self.exec("INSERT INTO state_devices(code,user_code,name,created) VALUES($1,$2,$3,$4)", &[s(&hash(&device)), s(&code), s(name), Val::I(now)])?;
        Ok((device, code))
    }

    /// The machine name waiting under a code people typed (if it has not expired or been used).
    pub fn device_name(&mut self, code: &str) -> Option<String> {
        let since = crate::model::now_ms() - 10 * 60_000;
        self.rows("SELECT name FROM state_devices WHERE user_code=$1 AND created > $2 AND token IS NULL", &[s(&code.trim().to_uppercase()), Val::I(since)]).ok()?.into_iter().next().map(|r| r[0].clone())
    }

    pub fn device_approve(&mut self, code: &str, ws: &str, token: &str) -> bool {
        let since = crate::model::now_ms() - 10 * 60_000;
        self.exec("UPDATE state_devices SET ws=$1, token=$2 WHERE user_code=$3 AND created > $4 AND token IS NULL", &[s(ws), s(token), s(&code.trim().to_uppercase()), Val::I(since)]).map(|n| n == 1).unwrap_or(false)
    }

    /// None: unknown or expired; Some(None): still waiting; Some(Some): approved (handed out once).
    pub fn device_poll(&mut self, device: &str) -> Option<Option<(String, String)>> {
        let since = crate::model::now_ms() - 10 * 60_000;
        let h = hash(device);
        let r = self.rows("SELECT COALESCE(ws,''), COALESCE(token,'') FROM state_devices WHERE code=$1 AND created > $2", &[s(&h), Val::I(since)]).ok()?.into_iter().next()?;
        if r[1].is_empty() {
            return Some(None);
        }
        let _ = self.exec("DELETE FROM state_devices WHERE code=$1", &[s(&h)]);
        Some(Some((r[0].clone(), r[1].clone())))
    }

    pub fn workspace_exists(&mut self, id: &str) -> bool {
        match &mut self.db {
            Db::Sqlite(c) => c.query_row("SELECT 1 FROM workspaces WHERE id=?1", [id], |_| Ok(())).is_ok(),
            Db::Pg(c) => c.query_opt("SELECT 1 FROM state_workspaces WHERE id=$1", &[&id]).ok().flatten().is_some(),
        }
    }

    pub fn create_workspace(&mut self, name: &str) -> Result<(String, String), String> {
        let mut id = slug(name);
        let mut n = 2;
        while self.workspace_exists(&id) {
            id = format!("{}-{n}", slug(name));
            n += 1;
        }
        let now = crate::model::now_ms();
        match &mut self.db {
            Db::Sqlite(c) => c.execute("INSERT INTO workspaces(id,name,created) VALUES(?1,?2,?3)", rusqlite::params![id, name, now]).map(|_| ()).map_err(|e| e.to_string())?,
            Db::Pg(c) => c.execute("INSERT INTO state_workspaces(id,name,created) VALUES($1,$2,$3)", &[&id, &name, &now]).map(|_| ()).map_err(|e| e.to_string())?,
        }
        let token = self.create_token(&id, "admin", "admin")?;
        Ok((id, token))
    }

    pub fn create_token(&mut self, ws: &str, name: &str, role: &str) -> Result<String, String> {
        self.create_token_for(ws, name, role, None)
    }

    /// A token that stops working after `days` (0 = only the idle limit applies).
    pub fn create_token_expiring(&mut self, ws: &str, name: &str, role: &str, days: i64) -> Result<String, String> {
        let t = self.create_token_plain(ws, name, role)?;
        if days > 0 {
            let at = crate::model::now_ms() + days * 86_400_000;
            self.exec(&format!("UPDATE {} SET expires=$1 WHERE hash=$2", self.tokens_table()), &[Val::I(at), s(&hash(&t))])?;
        }
        Ok(t)
    }

    /// The workspace's tokens, never their secrets: a short id (the start of the hash), name,
    /// role, owner, and when it was made, last used, expires, was revoked (ms, 0 = never).
    pub fn list_tokens(&mut self, ws: &str) -> Result<Vec<Value>, String> {
        let sql = format!(
            "SELECT substr(hash,1,12), name, role, COALESCE(owner,''), CAST(created AS TEXT), CAST(COALESCE(last_used,0) AS TEXT), CAST(COALESCE(expires,0) AS TEXT), CAST(COALESCE(revoked,0) AS TEXT) FROM {} WHERE ws=$1 ORDER BY created",
            self.tokens_table()
        );
        let n = |x: &str| x.parse::<i64>().unwrap_or(0);
        Ok(self
            .rows(&sql, &[s(ws)])?
            .into_iter()
            .map(|r| json!({"id": r[0], "name": r[1], "role": r[2], "owner": if r[3].is_empty() { Value::Null } else { json!(r[3]) }, "created": n(&r[4]), "last_used": n(&r[5]), "expires": n(&r[6]), "revoked": n(&r[7])}))
            .collect())
    }

    /// Revoke a workspace's token by id (from `list_tokens`) or name. Returns how many stopped.
    pub fn revoke_token(&mut self, ws: &str, id_or_name: &str) -> Result<usize, String> {
        let key = id_or_name.trim();
        if key.len() < 4 {
            return Err("name a token by its id (at least 4 characters) or its name".into());
        }
        let sql = format!("UPDATE {} SET revoked=$1 WHERE ws=$2 AND COALESCE(revoked,0)=0 AND (substr(hash,1,{})=$3 OR name=$3)", self.tokens_table(), key.len().min(64));
        self.exec(&sql, &[Val::I(crate::model::now_ms()), s(ws), s(key)])
    }

    /// A token that speaks for a person's machine: its agents are that person's.
    pub fn create_token_for(&mut self, ws: &str, name: &str, role: &str, owner: Option<&str>) -> Result<String, String> {
        let t = self.create_token_plain(ws, name, role)?;
        if let Some(o) = owner {
            self.exec("UPDATE {tokens} SET owner=$1 WHERE hash=$2".replace("{tokens}", self.tokens_table()).as_str(), &[s(o), s(&hash(&t))])?;
        }
        Ok(t)
    }

    /// Every agent bound to the token that first used it: (workspace, agent, token name).
    pub fn bindings(&mut self) -> Result<Vec<(String, String, String)>, String> {
        Ok(self.rows("SELECT ws, agent, token FROM state_bindings", &[])?.into_iter().filter_map(|r| match r.as_slice() {
            [ws, agent, token] => Some((ws.clone(), agent.clone(), token.clone())),
            _ => None,
        }).collect())
    }

    /// Whether the token named `name` in `ws` existed and no longer works (`token_works`). A name
    /// is never given to a second token in a workspace (`create_token_plain` adds a suffix,
    /// revoked tokens included), so a dead token's name stays dead. A name no token has is not
    /// dead: a binding to it holds.
    pub fn token_is_dead(&mut self, ws: &str, name: &str) -> bool {
        let (now, idle) = (crate::model::now_ms(), idle_days());
        let sql = format!("SELECT {LIFE} FROM {} t WHERE t.ws=$1 AND t.name=$2", self.tokens_table());
        let rows = self.rows(&sql, &[s(ws), s(name)]).unwrap_or_default();
        rows.iter().any(|r| !token_works(num(&r[0]), num(&r[1]), num(&r[2]), now, idle))
    }

    /// Forget that `agent` in `ws` belongs to the token `token`.
    pub fn unbind(&mut self, ws: &str, agent: &str, token: &str) -> Result<(), String> {
        self.exec("DELETE FROM state_bindings WHERE ws=$1 AND agent=$2 AND token=$3", &[s(ws), s(agent), s(token)]).map(|_| ())
    }

    /// Bind `agent` in `ws` to the token `token`, once: a later binding never replaces it.
    pub fn bind(&mut self, ws: &str, agent: &str, token: &str) -> Result<(), String> {
        self.exec("INSERT INTO state_bindings(ws,agent,token,created) VALUES($1,$2,$3,$4) ON CONFLICT(ws, agent) DO NOTHING", &[s(ws), s(agent), s(token), Val::I(crate::model::now_ms())]).map(|_| ())
    }

    fn tokens_table(&self) -> &'static str {
        match self.db {
            Db::Sqlite(_) => "tokens",
            Db::Pg(_) => "state_tokens",
        }
    }

    fn create_token_plain(&mut self, ws: &str, name: &str, role: &str) -> Result<String, String> {
        if !["agent", "operator", "admin"].contains(&role) {
            return Err("role must be agent, operator or admin".into());
        }
        // a token's name is a machine's ("<name>:/path"): `identities::edge_of` reads it back
        if !crate::identities::is_machine(name) {
            return Err("a token's name names a machine (\"<name>:/path\"): it can't be empty or hold a '/'".into());
        }
        if !self.workspace_exists(ws) {
            return Err(format!("no workspace {ws}"));
        }
        // a token's name is a machine's identity in the workspace ("laptop:/path"): two machines
        // called "laptop" would speak for each other's agents, so a taken name gets a suffix
        let taken: std::collections::HashSet<String> = self.rows(&format!("SELECT name FROM {} WHERE ws=$1", self.tokens_table()), &[s(ws)])?.into_iter().filter_map(|r| r.into_iter().next()).collect();
        let mut name = name.to_string();
        if taken.contains(&name) {
            name = (2..).map(|i| format!("{name}-{i}")).find(|n| !taken.contains(n)).unwrap_or(name);
        }
        let name = name.as_str();
        let token = new_token();
        let (h, now) = (hash(&token), crate::model::now_ms());
        match &mut self.db {
            Db::Sqlite(c) => c.execute("INSERT INTO tokens(hash,ws,name,role,created) VALUES(?1,?2,?3,?4,?5)", rusqlite::params![h, ws, name, role, now]).map(|_| ()).map_err(|e| e.to_string())?,
            Db::Pg(c) => c.execute("INSERT INTO state_tokens(hash,ws,name,role,created) VALUES($1,$2,$3,$4,$5)", &[&h, &ws, &name, &role, &now]).map(|_| ()).map_err(|e| e.to_string())?,
        }
        Ok(token)
    }

    /// A machine that joined again takes back the name of the token it had (`old`): its paths, its
    /// agents and what waits in its outbox carry that name. Only for a token meant as that machine's
    /// next one: made for the same name (so ours carries a suffix, and the old one may too) and the
    /// same person. The old token stops working and gives up the name. Returns the machine's name.
    pub fn continue_token(&mut self, ws: &str, token: &str, old: &str) -> Result<String, String> {
        let t = self.tokens_table();
        let mut find = |h: &str| self.rows(&format!("SELECT name, COALESCE(owner,'') FROM {t} WHERE ws=$1 AND hash=$2"), &[s(ws), s(h)]).ok().and_then(|r| r.into_iter().next());
        let (new_hash, old_hash) = (hash(token), hash(old));
        let (Some(new), Some(was)) = (find(&new_hash), find(&old_hash)) else { return Err("no such token".into()) };
        // "laptop-3" was made for "laptop"; so was "laptop-2" while another token has that name
        let made_for = |n: &str| n.rsplit_once('-').filter(|(_, i)| i.parse::<u32>().is_ok()).map(|(name, _)| name.to_string());
        let next = made_for(&new[0]).is_some_and(|name| was[0] == name || (made_for(&was[0]).as_ref() == Some(&name) && self.rows(&format!("SELECT name FROM {t} WHERE ws=$1 AND name=$2"), &[s(ws), s(&name)]).is_ok_and(|r| !r.is_empty())));
        if !next || new[1] != was[1] {
            return Err(format!("{} is not the next token of {}", new[0], was[0]));
        }
        // one statement, so that the name never belongs to both or to none
        self.exec(
            &format!("UPDATE {t} SET name = CASE WHEN hash=$1 THEN $2 ELSE $3 END, revoked = CASE WHEN hash=$1 OR COALESCE(revoked,0) > 0 THEN revoked ELSE $4 END WHERE ws=$5 AND hash IN ($1, $6)"),
            &[s(&new_hash), s(&was[0]), s(&format!("{} (until {})", was[0], &old_hash[..8])), Val::I(crate::model::now_ms()), s(ws), s(&old_hash)],
        )?;
        Ok(was[0].clone())
    }

    /// The token, if it works (`token_works`). A successful check records the use.
    pub fn check(&mut self, token: &str) -> Option<TokenInfo> {
        let h = hash(token);
        let (now, idle) = (crate::model::now_ms(), idle_days());
        let (info, life) = match &mut self.db {
            Db::Sqlite(c) => c
                .query_row(&format!("SELECT t.ws, t.name, t.role, t.owner, u.name, {LIFE} FROM tokens t LEFT JOIN state_users u ON u.uid = t.owner WHERE t.hash=?1"), rusqlite::params![h], |r| {
                    Ok((TokenInfo { workspace: r.get(0)?, name: r.get(1)?, role: r.get(2)?, owner: r.get(3)?, owner_name: r.get(4)? }, [r.get::<_, String>(5)?, r.get(6)?, r.get(7)?]))
                })
                .ok(),
            Db::Pg(c) => c
                .query_opt(&format!("SELECT t.ws, t.name, t.role, t.owner, u.name, {LIFE} FROM state_tokens t LEFT JOIN state_users u ON u.uid = t.owner WHERE t.hash=$1"), &[&h])
                .ok()
                .flatten()
                .map(|r| (TokenInfo { workspace: r.get(0), name: r.get(1), role: r.get(2), owner: r.get(3), owner_name: r.get(4) }, [r.get::<_, String>(5), r.get(6), r.get(7)])),
        }?;
        if !token_works(num(&life[0]), num(&life[1]), num(&life[2]), now, idle) {
            return None;
        }
        let _ = self.exec(&format!("UPDATE {} SET last_used=$1 WHERE hash=$2", self.tokens_table()), &[Val::I(now), s(&h)]);
        Some(info)
    }

    pub fn list(&mut self) -> Vec<(String, String)> {
        match &mut self.db {
            Db::Sqlite(c) => {
                let Ok(mut st) = c.prepare("SELECT id,name FROM workspaces ORDER BY created") else { return vec![] };
                st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map(|it| it.filter_map(|x| x.ok()).collect()).unwrap_or_default()
            }
            Db::Pg(c) => c.query("SELECT id,name FROM state_workspaces ORDER BY created", &[]).map(|rows| rows.iter().map(|r| (r.get(0), r.get(1))).collect()).unwrap_or_default(),
        }
    }
}

pub struct Cloud {
    pub dir: PathBuf,
    pub db_url: Option<String>,
    pub accounts: Mutex<Accounts>,
    engines: Mutex<HashMap<String, Arc<Engine>>>,
    /// opening a workspace claims its epoch: two concurrent opens would fence each other
    opening: Mutex<()>,
    /// (workspace, agent id) → the token name that speaks for it (agents not on an edge)
    owners: Mutex<HashMap<(String, String), String>>,
    tokens: Mutex<HashMap<String, (TokenInfo, i64)>>,
    /// hashes of credentials that failed in the last minute: a flood of bad tokens never
    /// reaches the database
    bad: Mutex<HashMap<String, i64>>,
    /// request budgets: credential or client address -> (tokens left, refilled at)
    budgets: Mutex<HashMap<String, (f64, i64)>>,
    /// Google sign-in (Firebase Auth); None = links and tokens only
    pub firebase: Option<crate::auth::Firebase>,
}

/// The columns `token_works` judges a token by (the tokens table as `t`), as text: revoked (0 = no), expires (0 = never), and
/// the last use (or, never used, the creation).
const LIFE: &str = "CAST(COALESCE(t.revoked,0) AS TEXT), CAST(COALESCE(t.expires,0) AS TEXT), CAST(COALESCE(t.last_used, t.created) AS TEXT)";

fn num(v: &str) -> i64 {
    v.parse().unwrap_or(0)
}

/// The idle limit in days: `STATE_TOKEN_IDLE_DAYS`, default 90; 0 = none.
fn idle_days() -> i64 {
    std::env::var("STATE_TOKEN_IDLE_DAYS").ok().and_then(|v| v.parse::<i64>().ok()).unwrap_or(90)
}

/// Whether a token works at `now`: not revoked, not past its expiry (0 = none), and used (or,
/// never used, made) within the last `idle_days` days (0 or less = no limit). The one rule both
/// `Accounts::check` (may this token act?) and `Accounts::token_is_dead` (does its binding of an
/// agent still hold?) apply.
pub fn token_works(revoked: i64, expires: i64, last_used: i64, now: i64, idle_days: i64) -> bool {
    revoked == 0 && (expires == 0 || expires > now) && (idle_days <= 0 || last_used > now.saturating_sub(idle_days.saturating_mul(86_400_000)))
}

/// Cache key for a credential: a session is per workspace (membership), a token is not.
fn cred_key(tok: &str, ws: &str) -> String {
    if tok.starts_with("sess:") {
        format!("{tok}#{ws}")
    } else {
        tok.to_string()
    }
}

impl Cloud {
    pub fn open(dir: PathBuf) -> Result<Arc<Cloud>, String> {
        let db_url = std::env::var("DATABASE_URL").ok().filter(|u| u.starts_with("postgres"));
        let mut accounts = Accounts::open(&dir, db_url.as_deref())?;
        // which token each agent without a machine belongs to survives a restart
        let owners: HashMap<(String, String), String> = accounts.bindings()?.into_iter().map(|(ws, agent, token)| ((ws, agent), token)).collect();
        Ok(Arc::new(Cloud { dir, db_url, accounts: Mutex::new(accounts), engines: Mutex::new(HashMap::new()), opening: Mutex::new(()), owners: Mutex::new(owners), tokens: Mutex::new(HashMap::new()), bad: Mutex::new(HashMap::new()), budgets: Mutex::new(HashMap::new()), firebase: crate::auth::Firebase::from_env() }))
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
        // housekeeping per workspace: expire locks, mark quiet agents
        let e2 = e.clone();
        if let Ok(h) = tokio::runtime::Handle::try_current() {
            h.spawn(async move {
                let mut t = tokio::time::interval(std::time::Duration::from_secs(5));
                loop {
                    t.tick().await;
                    let e = e2.clone();
                    let _ = tokio::task::spawn_blocking(move || e.tick()).await;
                }
            });
        }
        Ok(e)
    }

    /// Before exit: snapshot every open workspace and let the log catch up.
    pub fn shutdown(&self) {
        let engines: Vec<Arc<Engine>> = self.engines.lock().unwrap().values().cloned().collect();
        for e in engines {
            e.snapshot_now();
            e.wait_durable(e.version(), 5_000);
        }
    }

    /// Only what is already in memory: a token checked in the last minute, an open workspace.
    fn cached(&self, token: &str, ws: &str) -> Option<(Arc<Engine>, TokenInfo)> {
        let info = match self.tokens.lock().unwrap().get(&cred_key(token, ws)) {
            Some((t, at)) if crate::model::now_ms() - at < 60_000 => t.clone(),
            _ => return None,
        };
        let e = self.engines.lock().unwrap().get(ws).cloned()?;
        Some((e, info))
    }

    /// A signed-in person acting in a workspace they belong to.
    pub fn auth_session(&self, sess: &str, ws: &str) -> Option<TokenInfo> {
        let key = format!("sess:{sess}#{ws}");
        let now = crate::model::now_ms();
        if let Some((t, at)) = self.tokens.lock().unwrap().get(&key) {
            if now - at < 60_000 {
                return Some(t.clone());
            }
        }
        let mut acc = self.accounts.lock().unwrap();
        let p = acc.session(sess)?;
        let role = acc.role_of(ws, &p.uid)?;
        drop(acc);
        let display = if p.name.is_empty() { p.email.clone() } else { p.name.clone() };
        let t = TokenInfo { workspace: ws.to_string(), name: display.clone(), role, owner: Some(p.uid.clone()), owner_name: Some(display) };
        self.tokens.lock().unwrap().insert(key, (t.clone(), now));
        Some(t)
    }

    /// Token check with a short cache (a hook must not pay a database round trip).
    pub fn auth(&self, token: &str) -> Option<TokenInfo> {
        let now = crate::model::now_ms();
        if let Some((t, at)) = self.tokens.lock().unwrap().get(token) {
            if now - at < 60_000 {
                return Some(t.clone());
            }
        }
        let h = hash(token);
        if self.bad.lock().unwrap().get(&h).map(|at| now - at < 60_000).unwrap_or(false) {
            return None;
        }
        let Some(t) = self.accounts.lock().unwrap().check(token) else {
            let mut bad = self.bad.lock().unwrap();
            if bad.len() > 10_000 {
                bad.retain(|_, at| now - *at < 60_000);
            }
            bad.insert(h, now);
            return None;
        };
        self.tokens.lock().unwrap().insert(token.to_string(), (t.clone(), now));
        Some(t)
    }

    /// The accounts database, safe from an async handler too: the Postgres client blocks on a runtime
    /// of its own, which panics on an async worker thread.
    fn with_accounts<R>(&self, f: impl FnOnce(&mut Accounts) -> R) -> R {
        tokio::task::block_in_place(|| f(&mut self.accounts.lock().unwrap()))
    }

    /// Forget every cached credential: a revoked token stops at its next request, not a minute later.
    pub fn forget_credentials(&self) {
        self.tokens.lock().unwrap().clear();
    }

    /// Token bucket: `rate` requests a second, bursts up to `burst`. False = over budget.
    pub fn spend(&self, key: &str, rate: f64, burst: f64) -> bool {
        let now = crate::model::now_ms();
        let mut b = self.budgets.lock().unwrap();
        if b.len() > 50_000 {
            b.retain(|_, (_, at)| now - *at < 600_000);
        }
        let (left, at) = b.entry(key.to_string()).or_insert((burst, now));
        *left = (*left + (now - *at) as f64 / 1000.0 * rate).min(burst);
        *at = now;
        if *left >= 1.0 {
            *left -= 1.0;
            true
        } else {
            false
        }
    }
}

// ---------------------------------------------------------------- HTTP

type St = Arc<Cloud>;

fn cookie_name(ws: &str) -> String {
    format!("state_{}", ws.replace('-', "_"))
}

/// The caller's token: a Bearer header (agents, edges, scripts) or the dashboard's HttpOnly
/// cookie. Tokens are never accepted in query strings, which end up in logs.
fn bearer(headers: &HeaderMap, ws: &str) -> Option<(String, bool)> {
    if let Some(t) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")) {
        return Some((t.trim().to_string(), false));
    }
    let name = cookie_name(ws);
    cookie(headers, &name).map(|v| (v, true)).or_else(|| cookie(headers, SESSION).map(|v| (format!("sess:{v}"), true)))
}

const SESSION: &str = "state_session";

fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get(header::COOKIE).and_then(|v| v.to_str().ok()).and_then(|c| c.split(';').filter_map(|kv| kv.trim().split_once('=')).find(|(k, _)| *k == name).map(|(_, v)| v.to_string()))
}

fn deny(code: StatusCode, msg: &str) -> Response {
    crate::errors::answer(code, msg)
}

/// Authenticate a request for workspace `ws`; returns its engine and the token's identity.
/// Accounts and workspace opens may hit Postgres through a blocking client: never on an async
/// worker thread.
fn gate(c: &Cloud, ws: &str, headers: &HeaderMap, q: &HashMap<String, String>) -> Result<(Arc<Engine>, TokenInfo), Response> {
    // the common case (a known token, an open workspace) never leaves the async thread
    if let Some((tok, by_cookie)) = bearer(headers, ws) {
        if !(by_cookie && headers.get("x-state").is_none()) {
            if let Some((e, info)) = c.cached(&tok, ws) {
                if info.workspace == ws {
                    return Ok((e, info));
                }
            }
        }
    }
    tokio::task::block_in_place(|| gate_sync(c, ws, headers, q, false))
}

fn gate_sync(c: &Cloud, ws: &str, headers: &HeaderMap, _q: &HashMap<String, String>, read_stream: bool) -> Result<(Arc<Engine>, TokenInfo), Response> {
    let Some((tok, by_cookie)) = bearer(headers, ws) else { return Err(deny(StatusCode::UNAUTHORIZED, "missing token")) };
    // a cookie rides along on any request the browser makes: demand proof it came from our page
    // (EventSource cannot send headers; the stream only reads)
    if by_cookie && headers.get("x-state").is_none() && !read_stream {
        return Err(deny(StatusCode::FORBIDDEN, "missing x-state header"));
    }
    let info = match tok.strip_prefix("sess:") {
        Some(sess) => c.auth_session(sess, ws),
        None => c.auth(&tok),
    };
    let Some(info) = info else {
        let msg = if tok.starts_with("sess:") { "you are not a member of this workspace (or your sign-in expired)" } else { "invalid token" };
        return Err(deny(StatusCode::UNAUTHORIZED, msg));
    };
    if info.workspace != ws {
        return Err(deny(StatusCode::FORBIDDEN, "token is for another workspace"));
    }
    let e = c.engine(ws).map_err(|m| deny(StatusCode::NOT_FOUND, &m))?;
    Ok((e, info))
}

/// Drops from an edge's push the sessions whose family another token holds (`Cloud::bind_family`).
fn family_filter(c: &Cloud, ws: &str, edge: &str, body: &mut Value) -> usize {
    let mut dropped = 0;
    for b in body["batches"].as_array_mut().into_iter().flatten() {
        if let Some(bodies) = b["bodies"].as_array_mut() {
            let n = bodies.len();
            bodies.retain(|x| {
                if x["type"] != "agent_seen" {
                    return true;
                }
                let (kind, session) = (x["kind"].as_str().unwrap_or(""), x["session"].as_str().unwrap_or(""));
                session.is_empty() || c.bind_family(ws, edge, kind, session).is_ok()
            });
            dropped += n - bodies.len();
        }
    }
    dropped
}

/// The machine a hook payload's working directory names, if it is on an edge: every field a
/// supported agent kind takes its working directory from.
fn payload_edge(body: &[u8]) -> Option<String> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let found = [&v["cwd"], &v["workspacePaths"][0], &v["workspace_roots"][0]].into_iter().filter_map(|x| x.as_str()).find_map(|c| edge_of(c).map(str::to_string));
    found
}

impl Cloud {
    /// May this token speak for `agent`? An agent on an edge belongs to that edge's token; any
    /// other agent belongs to the first token that used it (`access::speaks_for` decides).
    pub fn bind_agent(&self, e: &Engine, ws: &str, token_name: &str, agent: &str) -> Result<(), String> {
        if reserved(agent) {
            return Err(refusal_text(Refusal::Reserved, agent));
        }
        let edge = e.read(|s| s.agents.get(agent).and_then(|a| edge_of(&a.cwd).map(str::to_string)));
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

    /// Mark an agent as belonging to the person behind the token it came through.
    pub fn own(&self, e: &Engine, info: &TokenInfo, agent: &str) {
        let (Some(o), Some(n)) = (&info.owner, &info.owner_name) else { return };
        if e.read(|s| s.agents.get(agent).map(|a| a.owner.as_deref() != Some(o.as_str())).unwrap_or(false)) {
            let _ = e.commit("system", None, vec![Body::AgentOwner { agent: agent.to_string(), owner: o.clone(), owner_name: n.clone() }]);
        }
    }

    /// The one authorization step for every way in (RPC, remote MCP): the token's role decides
    /// which methods it may call, and an agent token's identity comes from the token, never from
    /// what the request claims.
    pub fn authorize(&self, e: &Engine, ws: &str, info: &TokenInfo, method: &str, params: &mut Value) -> Result<(), String> {
        if !params.is_object() {
            *params = json!({});
        }
        let p = params.as_object_mut().unwrap();
        // the facts `access::decide` needs. An agent token speaks as the agent the call names, or
        // else as the token itself, never as what the request claims otherwise
        let agent_token = info.role == "agent";
        let kind = p.get("kind").and_then(|v| v.as_str()).unwrap_or("agent").to_string();
        let agent = match p.get("agent").and_then(|v| v.as_str()) {
            Some(a) => a.to_string(),
            None => format!("{}-{}", crate::model::slug_kind(&kind), crate::model::slug_kind(&info.name)),
        };
        let edge = if agent_token { e.read(|s| s.agents.get(&agent).and_then(|a| edge_of(&a.cwd).map(str::to_string))) } else { None };
        // the agents a pause or wake would reach, and the people they belong to; the call then acts
        // on exactly these (`targets`), not on what the name matches by the time it runs
        let pause = !agent_token && (method == "agent.control" || method == "agent.wake");
        let (targets, owners): (Vec<String>, Vec<Option<String>>) = if pause {
            let id = p.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let mut targets = crate::rpc::resolve_agents(e, id);
            targets.push(id.to_string());
            let mut seen = std::collections::BTreeSet::new();
            targets.retain(|a| seen.insert(a.clone()));
            e.read(|s| targets.into_iter().filter_map(|a| s.agents.get(&a).map(|ag| (a, ag.owner.clone()))).unzip())
        } else {
            (Vec::new(), Vec::new())
        };
        let owners: Vec<Option<&str>> = owners.iter().map(|o| o.as_deref()).collect();
        let admin_token = p.get("role").and_then(|v| v.as_str()) == Some("admin");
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
                let who = e.read(|s| s.agent_label(&targets[i]));
                Err(format!("{who} is someone else's agent: only its owner or an admin can pause or wake it. Send it a note instead (note.send)."))
            }
            Access::Refused(r) => Err(refusal_text(r, &agent)),
            Access::Agent { bind } => {
                if let (true, Some(b)) = (bind, bindings.as_mut()) {
                    self.remember_binding(ws, &agent, &info.name);
                    b.insert(key, info.name.clone());
                }
                drop(bindings);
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
                    p.insert("targets".into(), json!(targets));
                }
                // operators act as "the human (via <token name>)" unless they speak as an agent or the supervisor
                let by = p.get("by").and_then(|v| v.as_str()).unwrap_or("");
                let kind = p.get("kind").and_then(|v| v.as_str()).unwrap_or("human");
                if p.get("agent").is_none() && (by.is_empty() || by == "human") && kind == "human" {
                    p.insert("by".into(), json!(format!("human via {}", info.name)));
                }
                Ok(())
            }
        }
    }
}

/// What a refusal says.
fn refusal_text(r: Refusal, agent: &str) -> String {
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

async fn rpc(AxState(c): AxState<St>, Path(ws): Path<String>, Query(q): Query<HashMap<String, String>>, headers: HeaderMap, Json(mut body): Json<Value>) -> Response {
    let (e, info) = match gate(&c, &ws, &headers, &q) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let method = body["method"].as_str().unwrap_or("").to_string();
    // who is looking: the dashboard's "Mine" filter
    if method == "whoami" {
        return Json(json!({"ok": true, "result": {"owner": info.owner, "name": info.owner_name.clone().unwrap_or(info.name.clone()), "role": info.role, "operator": info.role != "agent"}})).into_response();
    }
    if let Err(m) = c.authorize(&e, &ws, &info, &method, &mut body["params"]) {
        return deny(StatusCode::FORBIDDEN, &m);
    }
    if method == "state.wait" && body["params"]["events"] == json!(true) {
        e.live.lock().unwrap().edges.insert(info.name.clone(), crate::model::now_ms());
    }
    // admins manage the workspace's tokens over the same endpoint
    if method == "token.create" {
        let p = &body["params"];
        let (name, role) = (crate::model::slug_kind(p["name"].as_str().unwrap_or("agent")), p["role"].as_str().unwrap_or("agent").to_string());
        if role == "admin" && info.role != "admin" {
            return deny(StatusCode::FORBIDDEN, "only an admin can make admin tokens");
        }
        let days = p["ttl_days"].as_i64().unwrap_or(0).clamp(0, 3650);
        return match c.with_accounts(|acc| acc.create_token_expiring(&ws, &name, &role, days)) {
            Ok(t) => {
                // the name it got: a taken one has a suffix
                let name = tokio::task::block_in_place(|| c.auth(&t)).map(|i| i.name).unwrap_or(name);
                let join = format!("state join {}/w/{ws}#token={t}", base_url(&headers));
                Json(json!({"ok": true, "result": {"token": t, "name": name, "role": role, "workspace": ws, "join": join}})).into_response()
            }
            Err(m) => deny(StatusCode::BAD_REQUEST, &m),
        };
    }
    if method == "token.list" || method == "token.revoke" {
        if info.role != "admin" {
            return deny(StatusCode::FORBIDDEN, "only an admin manages tokens");
        }
        let p = body["params"].clone();
        let res = tokio::task::block_in_place(|| {
            let mut acc = c.accounts.lock().unwrap();
            if method == "token.list" {
                acc.list_tokens(&ws).map(|t| json!({"tokens": t}))
            } else {
                acc.revoke_token(&ws, p["id"].as_str().or(p["name"].as_str()).unwrap_or("")).map(|n| json!({"revoked": n}))
            }
        });
        if method == "token.revoke" {
            c.forget_credentials();
        }
        return match res {
            Ok(r) => Json(json!({"ok": true, "result": r})).into_response(),
            Err(m) => deny(StatusCode::BAD_REQUEST, &m),
        };
    }
    crate::api::rpc_body(e, body).await
}

async fn hook(AxState(c): AxState<St>, Path((ws, kind)): Path<(String, String)>, Query(q): Query<HashMap<String, String>>, headers: HeaderMap, body: Bytes) -> Response {
    let (e, info) = match gate(&c, &ws, &headers, &q) {
        Ok(x) => x,
        Err(r) => return r,
    };
    // hooks speak for working agents only
    if !crate::callers::is_kind(&kind) {
        return deny(StatusCode::BAD_REQUEST, "unknown agent kind");
    }
    // a payload State ignores (unreadable, no session) speaks for no agent and binds nothing
    let session = crate::hooks::session_of(&kind, &body);
    let agent = session.as_ref().map(|s| crate::hooks::agent_id(&kind, s));
    // a working directory on an edge (`<machine>:/path`) belongs to that machine's token: another
    // token can't place an agent there, where that machine's edge would act for it
    if let Some(m) = payload_edge(&body) {
        if let Err(r) = access::speaks_for(&info.name, Some(&m), None) {
            return deny(StatusCode::FORBIDDEN, &refusal_text(r, &format!("{m}:")));
        }
    }
    if let Some(s) = &session {
        if let Err(m) = c.bind_family(&ws, &info.name, &kind, s) {
            return deny(StatusCode::FORBIDDEN, &m);
        }
    }
    if let Some(a) = &agent {
        if let Err(m) = c.bind_agent(&e, &ws, &info.name, a) {
            return deny(StatusCode::FORBIDDEN, &m);
        }
    }
    let out = tokio::task::spawn_blocking(move || {
        let out = crate::hooks::handle(&e, &kind, &body);
        if let Some(a) = &agent {
            c.own(&e, &info, a);
        }
        out
    })
    .await
    .unwrap_or_default();
    ([(header::CONTENT_TYPE, "application/json")], out).into_response()
}

/// Edge endpoints: push batches, sync a worktree's index (manifest, then missing files), go on as
/// the machine this one was before it joined again.
async fn edge_call(AxState(c): AxState<St>, Path((ws, what)): Path<(String, String)>, Query(q): Query<HashMap<String, String>>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    let (e, info) = match gate(&c, &ws, &headers, &q) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let edge = info.name.clone();
    if what == "continue" {
        let (Some((new, _)), Some(old)) = (bearer(&headers, &ws), body["token"].as_str()) else { return deny(StatusCode::BAD_REQUEST, "missing 'token'") };
        let r = c.with_accounts(|acc| acc.continue_token(&ws, &new, old));
        c.forget_credentials();
        return match r {
            Ok(name) => Json(json!({"ok": true, "result": {"name": name}})).into_response(),
            Err(m) => deny(StatusCode::BAD_REQUEST, &m),
        };
    }
    let mut body = body;
    // a push that can be read fails only on this side (storage, another server taking over): the
    // edge keeps its batches and sends them again
    let failed = if what == "push" && body["batches"].is_array() { StatusCode::SERVICE_UNAVAILABLE } else { StatusCode::BAD_REQUEST };
    // a session family belongs to one token, an edge's as a hook's: a session this machine names
    // after another token's is not taken in, and counts as refused
    let dropped = if what == "push" { family_filter(&c, &ws, &edge, &mut body) } else { 0 };
    let res = tokio::task::spawn_blocking(move || match what.as_str() {
        "push" => crate::edge::push(&e, &edge, &body).map(|mut v| {
            if dropped > 0 {
                v["refused"] = json!(v["refused"].as_u64().unwrap_or(0) + dropped as u64);
            }
            // the agents this machine introduced belong to the person who connected it
            if let (Some(o), Some(n)) = (&info.owner, &info.owner_name) {
                let fresh: Vec<Body> = v["seen"].as_array().into_iter().flatten().filter_map(|a| a.as_str()).filter(|a| e.read(|s| s.agents.get(*a).map(|x| x.owner.as_deref() != Some(o)).unwrap_or(false))).map(|a| Body::AgentOwner { agent: a.to_string(), owner: o.clone(), owner_name: n.clone() }).collect();
                if !fresh.is_empty() {
                    let _ = e.commit("system", None, fresh);
                }
            }
            v
        }),
        "manifest" => crate::edge::manifest(&e, &edge, &body),
        "files" => crate::edge::files(&e, &edge, &body),
        _ => Err("unknown edge call".to_string()),
    })
    .await;
    match res {
        Ok(Ok(v)) => Json(json!({"ok": true, "result": v})).into_response(),
        Ok(Err(m)) => deny(failed, &m),
        Err(_) => deny(StatusCode::INTERNAL_SERVER_ERROR, "panic"),
    }
}

/// The dashboard trades its link token (from the URL fragment, which browsers never send to the
/// server) for an HttpOnly cookie scoped to this workspace.
async fn session(AxState(c): AxState<St>, Path(ws): Path<String>, headers: HeaderMap) -> Response {
    let Some(tok) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")).map(|s| s.trim().to_string()) else {
        return deny(StatusCode::UNAUTHORIZED, "missing token");
    };
    match tokio::task::block_in_place(|| c.auth(&tok)) {
        Some(info) if info.workspace == ws => {
            let secure = headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok()) == Some("https") || std::env::var("STATE_COOKIE_SECURE").is_ok();
            let cookie = format!("{}={}; HttpOnly; SameSite=Strict; Path=/w/{}/; Max-Age=2592000{}", cookie_name(&ws), tok, ws, if secure { "; Secure" } else { "" });
            ([(header::SET_COOKIE, cookie)], Json(json!({"ok": true, "role": info.role, "name": info.name}))).into_response()
        }
        _ => deny(StatusCode::UNAUTHORIZED, "invalid token"),
    }
}

/// Sign out of a workspace opened through a link: this browser forgets the link's token.
async fn end_session(Path(ws): Path<String>, headers: HeaderMap) -> Response {
    if headers.get("x-state").is_none() {
        return deny(StatusCode::FORBIDDEN, "missing x-state header");
    }
    // the id goes into a header: only ids a workspace can have
    if !ws.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_') {
        return deny(StatusCode::NOT_FOUND, "no such workspace");
    }
    let cookie = format!("{}=; HttpOnly; SameSite=Strict; Path=/w/{}/; Max-Age=0{}", cookie_name(&ws), ws, secure(&headers));
    ([(header::SET_COOKIE, cookie)], Json(json!({"ok": true}))).into_response()
}

async fn stream(AxState(c): AxState<St>, Path(ws): Path<String>, Query(q): Query<HashMap<String, String>>, headers: HeaderMap) -> Response {
    match tokio::task::block_in_place(|| gate_sync(&c, &ws, &headers, &q, true)) {
        Ok((e, _)) => crate::api::sse(e).into_response(),
        Err(r) => r,
    }
}

/// Remote MCP (stateless JSON-RPC over HTTP POST) for agents that cannot run a local daemon.
/// The agent's identity is its token's name plus `X-State-Kind` (claude, codex, …).
async fn mcp(AxState(c): AxState<St>, Path(ws): Path<String>, Query(q): Query<HashMap<String, String>>, headers: HeaderMap, Json(msg): Json<Value>) -> Response {
    let (e, info) = match gate(&c, &ws, &headers, &q) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let kind = headers.get("x-state-kind").and_then(|v| v.to_str().ok()).unwrap_or("agent").to_string();
    if !crate::callers::is_kind(&kind) {
        return deny(StatusCode::BAD_REQUEST, "unknown agent kind");
    }
    let operator = info.role != "agent";
    let res = tokio::task::spawn_blocking(move || {
        let agent = if operator {
            format!("human via {}", info.name)
        } else {
            let (id, _, bodies) = crate::hooks::ensure_agent(&e, &kind, &format!("remote:{}", info.name), "");
            if c.bind_agent(&e, &ws, &info.name, &id).is_err() {
                return Some(json!({"jsonrpc": "2.0", "id": msg["id"].clone(), "error": {"code": -32001, "message": "this agent belongs to another token"}}));
            }
            let _ = e.commit(&id, None, bodies);
            c.own(&e, &info, &id);
            id
        };
        let ctx = crate::mcp::Ctx { kind: if operator { "human".into() } else { kind }, cwd: String::new(), process: None, agent: Some(agent), operator, channel: false };
        let call = |m: &str, mut p: Value, _ms: u64| {
            c.authorize(&e, &ws, &info, m, &mut p)?;
            // a remote long-poll must not hold a server thread for long
            if m == "state.wait" {
                p["timeout_s"] = json!(p["timeout_s"].as_u64().unwrap_or(10).min(10));
            }
            crate::rpc::call(&e, m, &p)
        };
        crate::mcp::handle_message(&msg, &ctx, &call)
    })
    .await
    .unwrap_or(None);
    match res {
        Some(v) => Json(v).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    }
}

/// Hosted sign-up: create a workspace and return its admin token. Off unless the server sets
/// STATE_SIGNUP=open, or the caller presents STATE_ADMIN_KEY.
async fn create_workspace(AxState(c): AxState<St>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    let open = std::env::var("STATE_SIGNUP").map(|v| v == "open").unwrap_or(false);
    let key_ok = std::env::var("STATE_ADMIN_KEY").ok().filter(|k| k.len() >= 16).map(|k| headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) == Some(&format!("Bearer {k}"))).unwrap_or(false);
    if !open && !key_ok {
        return deny(StatusCode::FORBIDDEN, "sign-up is closed on this server");
    }
    let name = body["name"].as_str().unwrap_or("workspace").chars().take(60).collect::<String>();
    match c.with_accounts(|acc| acc.create_workspace(&name)) {
        Ok((id, token)) => Json(json!({"ok": true, "result": {"workspace": id, "token": token, "dashboard": format!("/w/{id}/#token={token}")}})).into_response(),
        Err(m) => deny(StatusCode::BAD_REQUEST, &m),
    }
}

// ---------------------------------------------------------------- people

fn base_url(headers: &HeaderMap) -> String {
    if let Ok(u) = std::env::var("STATE_PUBLIC_URL") {
        return u.trim_end_matches('/').to_string();
    }
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("localhost:8080");
    let proto = headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok()).unwrap_or("http");
    format!("{proto}://{host}")
}

fn page(c: &Cloud, headers: &HeaderMap, html: &str) -> Html<String> {
    let cfg = json!({"firebase": c.firebase, "base": base_url(headers)});
    Html(html.replace("/*STATE_CONFIG*/null", &cfg.to_string()))
}

fn secure(headers: &HeaderMap) -> &'static str {
    if headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok()) == Some("https") || std::env::var("STATE_COOKIE_SECURE").is_ok() {
        "; Secure"
    } else {
        ""
    }
}

/// The signed-in person (session cookie + the X-State header that proves it is our page).
fn person(c: &Cloud, headers: &HeaderMap) -> Result<(String, crate::auth::Person), Response> {
    if headers.get("x-state").is_none() {
        return Err(deny(StatusCode::FORBIDDEN, "missing x-state header"));
    }
    let Some(sess) = cookie(headers, SESSION) else { return Err(deny(StatusCode::UNAUTHORIZED, "not signed in")) };
    match c.with_accounts(|acc| acc.session(&sess)) {
        Some(p) => Ok((sess, p)),
        None => Err(deny(StatusCode::UNAUTHORIZED, "not signed in")),
    }
}

async fn sign_in(AxState(c): AxState<St>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    let Some(fb) = c.firebase.clone() else { return deny(StatusCode::NOT_FOUND, "sign-in is not enabled on this server") };
    let id_token = body["id_token"].as_str().unwrap_or("").to_string();
    let c2 = c.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<(crate::auth::Person, String), String> {
        let p = crate::auth::verify(&fb, &id_token)?;
        let mut acc = c2.accounts.lock().unwrap();
        acc.upsert_user(&p)?;
        let sess = acc.new_session(&p.uid)?;
        Ok((p, sess))
    })
    .await;
    match res {
        Ok(Ok((p, sess))) => {
            let cookie = format!("{SESSION}={sess}; HttpOnly; SameSite=Lax; Path=/; Max-Age=2592000{}", secure(&headers));
            ([(header::SET_COOKIE, cookie)], Json(json!({"ok": true, "user": {"email": p.email, "name": p.name}}))).into_response()
        }
        Ok(Err(m)) => deny(StatusCode::UNAUTHORIZED, &m),
        Err(_) => deny(StatusCode::INTERNAL_SERVER_ERROR, "panic"),
    }
}

async fn sign_out(AxState(c): AxState<St>, headers: HeaderMap) -> Response {
    if let Some(sess) = cookie(&headers, SESSION) {
        c.with_accounts(|acc| acc.drop_session(&sess));
        c.tokens.lock().unwrap().retain(|k, _| !k.starts_with(&format!("sess:{sess}#")));
    }
    let cookie = format!("{SESSION}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0{}", secure(&headers));
    ([(header::SET_COOKIE, cookie)], Json(json!({"ok": true}))).into_response()
}

async fn me(AxState(c): AxState<St>, headers: HeaderMap) -> Response {
    let (_, p) = match person(&c, &headers) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let ws = c.with_accounts(|acc| acc.workspaces_of(&p.uid));
    Json(json!({"ok": true, "user": {"email": p.email, "name": p.name}, "workspaces": ws.iter().map(|(id, name, role)| json!({"id": id, "name": name, "role": role})).collect::<Vec<_>>()})).into_response()
}

async fn my_workspace(AxState(c): AxState<St>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    let (_, p) = match person(&c, &headers) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let name: String = body["name"].as_str().unwrap_or("").trim().chars().take(60).collect();
    if name.is_empty() {
        return deny(StatusCode::BAD_REQUEST, "give the workspace a name");
    }
    let r = tokio::task::block_in_place(|| {
        let mut acc = c.accounts.lock().unwrap();
        if acc.workspaces_of(&p.uid).len() >= 20 {
            return Err("you already have 20 workspaces".to_string());
        }
        let (id, _admin) = acc.create_workspace(&name)?;
        acc.add_member(&id, &p.uid, "admin")?;
        Ok(id)
    });
    match r {
        Ok(id) => Json(json!({"ok": true, "id": id})).into_response(),
        Err(m) => deny(StatusCode::BAD_REQUEST, &m),
    }
}

/// A one-line command that connects a machine to a workspace the person runs.
async fn connect_machine(AxState(c): AxState<St>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    let (_, p) = match person(&c, &headers) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let ws = body["ws"].as_str().unwrap_or("").to_string();
    let machine = crate::model::slug_kind(body["name"].as_str().unwrap_or("machine"));
    let base = base_url(&headers);
    let r = tokio::task::block_in_place(|| {
        let mut acc = c.accounts.lock().unwrap();
        match acc.role_of(&ws, &p.uid).as_deref() {
            Some("admin") | Some("operator") => acc.create_token_for(&ws, &machine, "operator", Some(&p.uid)),
            _ => Err("you are not an operator of this workspace".into()),
        }
    });
    match r {
        Ok(t) => Json(json!({"ok": true, "command": format!("state join {base}/w/{ws}#token={t}")})).into_response(),
        Err(m) => deny(StatusCode::FORBIDDEN, &m),
    }
}

// ---------------------------------------------------------------- device login (`state login`)

async fn device_start(AxState(c): AxState<St>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if c.firebase.is_none() {
        return deny(StatusCode::NOT_FOUND, "sign-in is not enabled on this server: use `state join <workspace link>`");
    }
    let name = crate::model::slug_kind(body["name"].as_str().unwrap_or("machine"));
    match c.with_accounts(|acc| acc.device_start(&name)) {
        Ok((device, code)) => Json(json!({"ok": true, "device_code": device, "user_code": code, "verify_url": format!("{}/device?code={code}", base_url(&headers)), "interval": 2, "expires_in": 600})).into_response(),
        Err(m) => deny(StatusCode::INTERNAL_SERVER_ERROR, &m),
    }
}

async fn device_poll(AxState(c): AxState<St>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    let device = body["device_code"].as_str().unwrap_or("").to_string();
    match c.with_accounts(|acc| acc.device_poll(&device)) {
        None => deny(StatusCode::GONE, "this login expired: run `state login` again"),
        Some(None) => Json(json!({"ok": true, "status": "pending"})).into_response(),
        Some(Some((ws, token))) => Json(json!({"ok": true, "status": "approved", "workspace": ws, "token": token, "upstream": format!("{}/w/{ws}", base_url(&headers))})).into_response(),
    }
}

async fn device_info(AxState(c): AxState<St>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if let Err(r) = person(&c, &headers) {
        return r;
    }
    let code = body["user_code"].as_str().unwrap_or("").to_string();
    match c.with_accounts(|acc| acc.device_name(&code)) {
        Some(name) => Json(json!({"ok": true, "name": name})).into_response(),
        None => deny(StatusCode::NOT_FOUND, "this code is unknown or expired"),
    }
}

async fn device_approve(AxState(c): AxState<St>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    let (_, p) = match person(&c, &headers) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let (code, ws) = (body["user_code"].as_str().unwrap_or("").to_string(), body["ws"].as_str().unwrap_or("").to_string());
    let r = tokio::task::block_in_place(|| {
        let mut acc = c.accounts.lock().unwrap();
        let name = acc.device_name(&code).ok_or("this code is unknown or expired")?;
        match acc.role_of(&ws, &p.uid).as_deref() {
            Some("admin") | Some("operator") => {}
            _ => return Err("you are not an operator of this workspace".to_string()),
        }
        let token = acc.create_token_for(&ws, &name, "operator", Some(&p.uid))?;
        if acc.device_approve(&code, &ws, &token) {
            Ok(name)
        } else {
            Err("this code is unknown or expired".into())
        }
    });
    match r {
        Ok(name) => Json(json!({"ok": true, "name": name})).into_response(),
        Err(m) => deny(StatusCode::BAD_REQUEST, &m),
    }
}

// ---------------------------------------------------------------- install and agent-readable pages

const INSTALL: &str = include_str!("../web/install.sh");
const LLMS: &str = include_str!("../web/llms.txt");

fn text(body: String, ctype: &'static str) -> Response {
    ([(header::CONTENT_TYPE, ctype), (header::CACHE_CONTROL, "public, max-age=300")], body).into_response()
}

/// Prebuilt binaries shipped in the image (STATE_DIST, default /opt/state/dist/<platform>/<name>).
async fn download(Path(file): Path<String>) -> Response {
    let dir = std::env::var("STATE_DIST").unwrap_or_else(|_| "/opt/state/dist".into());
    // the checksums install.sh verifies these downloads against
    if file == "SHA256SUMS" {
        let sums = tokio::task::spawn_blocking(move || {
            let mut out = String::new();
            for p in ["linux-x86_64", "linux-arm64", "darwin-arm64", "darwin-x86_64"] {
                for b in ["state", "state-hook"] {
                    if let Ok(bytes) = std::fs::read(std::path::Path::new(&dir).join(p).join(b)) {
                        let d = Sha256::digest(&bytes);
                        out.push_str(&format!("{}  {b}-{p}\n", d.iter().map(|x| format!("{x:02x}")).collect::<String>()));
                    }
                }
            }
            out
        })
        .await
        .unwrap_or_default();
        return ([(header::CONTENT_TYPE, "text/plain; charset=utf-8"), (header::CACHE_CONTROL, "public, max-age=300")], sums).into_response();
    }
    let ok = ["state", "state-hook"].iter().any(|b| ["linux-x86_64", "linux-arm64", "darwin-arm64", "darwin-x86_64"].iter().any(|p| file == format!("{b}-{p}")));
    if !ok {
        return deny(StatusCode::NOT_FOUND, "no such download");
    }
    let (name, plat) = if let Some(p) = file.strip_prefix("state-hook-") { ("state-hook", p) } else { ("state", file.trim_start_matches("state-")) };
    let path = std::path::Path::new(&dir).join(plat).join(name);
    match tokio::task::spawn_blocking(move || std::fs::read(path)).await.unwrap_or_else(|_| Err(std::io::Error::other("panic"))) {
        Ok(bytes) => ([(header::CONTENT_TYPE, "application/octet-stream"), (header::CACHE_CONTROL, "public, max-age=300")], bytes).into_response(),
        Err(_) => deny(StatusCode::NOT_FOUND, "this build is not available on this server"),
    }
}

/// One workspace's health, in the shape of the local `/v1/health` (spec HTTP-6), for a token of it.
async fn ws_health(AxState(c): AxState<St>, Path(ws): Path<String>, Query(q): Query<HashMap<String, String>>, headers: HeaderMap) -> Response {
    match tokio::task::block_in_place(|| gate_sync(&c, &ws, &headers, &q, true)) {
        Ok((e, _)) => Json(json!({"ok": true, "protocol": crate::api::PROTOCOL, "version": e.durable_seq(), "skipped_events": e.skipped, "failed_steps": e.metrics.failed_steps.load(std::sync::atomic::Ordering::Relaxed)})).into_response(),
        Err(r) => r,
    }
}

/// The server's health, across workspaces (for its operators; spec HTTP-6 deprecates it as the
/// protocol's health in favour of `/w/<ws>/v1/health`).
async fn health(AxState(c): AxState<St>) -> Json<Value> {
    let (open, skipped) = {
        let engines = c.engines.lock().unwrap();
        (engines.len(), engines.values().map(|e| e.skipped).sum::<usize>())
    };
    Json(json!({"ok": true, "protocol": crate::api::PROTOCOL, "workspaces_open": open, "skipped_events": skipped, "storage": if c.db_url.is_some() { "postgres" } else { "sqlite" }}))
}

pub(crate) const LANDING: &str = include_str!("../web/landing.html");
pub(crate) const APP: &str = include_str!("../web/app.html");
pub(crate) const PRIVACY: &str = include_str!("../web/privacy.html");
pub(crate) const TERMS: &str = include_str!("../web/terms.html");

pub fn router(c: St) -> Router {
    crate::brand::routes(Router::new())
        .route("/", get(|AxState(c): AxState<St>, h: HeaderMap| async move { page(&c, &h, LANDING) }))
        .route("/app", get(|AxState(c): AxState<St>, h: HeaderMap| async move { page(&c, &h, APP) }))
        .route("/device", get(|AxState(c): AxState<St>, h: HeaderMap| async move { page(&c, &h, APP) }))
        .route("/privacy", get(|| async { Html(PRIVACY) }))
        .route("/terms", get(|| async { Html(TERMS) }))
        .route("/healthz", get(health))
        .route("/install.sh", get(|h: HeaderMap| async move { text(INSTALL.replace("__BASE__", &base_url(&h)), "text/x-shellscript; charset=utf-8") }))
        .route("/llms.txt", get(|h: HeaderMap| async move { text(LLMS.replace("__BASE__", &base_url(&h)), "text/plain; charset=utf-8") }))
        .route("/dl/:file", get(download))
        .route("/docs", get(|| async { crate::docs::page("") }))
        .route("/docs/", get(|| async { crate::docs::page("") }))
        .route("/docs/:page", get(|Path(p): Path<String>| async move { crate::docs::page(&p) }))
        .route("/docs/img/:file", get(|Path(f): Path<String>| async move { crate::docs::image(&f) }))
        .route("/v1/auth/session", post(sign_in))
        .route("/v1/auth/logout", post(sign_out))
        .route("/v1/me", get(me))
        .route("/v1/me/workspaces", post(my_workspace))
        .route("/v1/me/connect", post(connect_machine))
        .route("/v1/device/start", post(device_start))
        .route("/v1/device/poll", post(device_poll))
        .route("/v1/device/info", post(device_info))
        .route("/v1/device/approve", post(device_approve))
        .route("/v1/workspaces", post(create_workspace))
        .route("/w/:ws/", get(|| async { Html(crate::api::INDEX) }))
        .route("/w/:ws", get(|| async { Html(crate::api::INDEX) }))
        .route("/w/:ws/v1/rpc", post(rpc))
        .route("/w/:ws/v1/hook/:kind", post(hook))
        .route("/w/:ws/v1/edge/:what", post(edge_call).layer(axum::extract::DefaultBodyLimit::max(16 << 20)))
        .route("/w/:ws/v1/session", post(session).delete(end_session))
        .route("/w/:ws/v1/stream", get(stream))
        .route("/w/:ws/v1/health", get(ws_health))
        .route("/w/:ws/mcp", post(mcp))
        .layer(axum::middleware::from_fn_with_state(c.clone(), limit))
        .with_state(c)
}

/// The client's address as the proxy in front of us saw it (the last X-Forwarded-For hop: one
/// the client cannot forge), or "direct".
fn client_addr(headers: &HeaderMap) -> String {
    headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()).and_then(|v| v.rsplit(',').next()).map(|v| v.trim().to_string()).unwrap_or_else(|| "direct".into())
}

/// Request budgets. A credential (token, session) gets `STATE_RATE_PER_S` requests a second
/// (default 200) with bursts of ten seconds' worth; anonymous writes (sign-up, sign-in, device
/// login) get 1 a second per address with bursts of 20. Pages and docs are not limited.
async fn limit(AxState(c): AxState<St>, req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let h = req.headers();
    let rate = std::env::var("STATE_RATE_PER_S").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(200.0);
    let cred = h.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).map(|v| format!("t:{}", &hash(v)[..16])).or_else(|| cookie(h, SESSION).map(|v| format!("s:{}", &hash(&v)[..16])));
    let ok = match cred {
        Some(k) => c.spend(&k, rate, rate * 10.0),
        None if req.method() == axum::http::Method::POST => c.spend(&format!("ip:{}", client_addr(h)), 1.0, 20.0),
        None => true,
    };
    if !ok {
        let mut r = deny(StatusCode::TOO_MANY_REQUESTS, "too many requests: slow down");
        r.headers_mut().insert(header::RETRY_AFTER, axum::http::HeaderValue::from_static("1"));
        return r;
    }
    next.run(req).await
}
