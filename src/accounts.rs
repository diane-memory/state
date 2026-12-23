//! Who may use a cloud server: workspaces, their tokens, and the people who sign in. One small
//! database, SQLite in the data dir or tables in the shared Postgres. Tokens are stored only as
//! SHA-256 hashes.

use crate::model::{now_ms, Ms};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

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
    /// the connection, and the address to connect to again
    Pg(postgres::Client, String),
}

/// A parameter of a statement.
enum Val {
    S(String),
    I(i64),
}

impl Val {
    fn sqlite(&self) -> rusqlite::types::Value {
        match self {
            Val::S(x) => x.clone().into(),
            Val::I(i) => (*i).into(),
        }
    }

    fn pg(&self) -> &(dyn postgres::types::ToSql + Sync) {
        match self {
            Val::S(x) => x,
            Val::I(i) => i,
        }
    }
}

fn s(v: &str) -> Val {
    Val::S(v.to_string())
}

fn now() -> Val {
    ago(0)
}

fn ago(ms: Ms) -> Val {
    Val::I(now_ms() - ms)
}

/// A device's code as the person typed it.
fn typed(code: &str) -> Val {
    Val::S(code.trim().to_uppercase())
}

const MINUTE: Ms = 60_000;
const DAY: Ms = 86_400_000;

/// How long a machine that asked to join waits for its person.
const DEVICE_WAITS: Ms = 10 * MINUTE;
pub const CODE_GONE: &str = "this code is unknown or expired";

/// A statement for SQLite, from the one for Postgres: other placeholders, and two tables that were
/// there before they shared a database with anything and have no prefix.
fn for_sqlite(sql: &str) -> String {
    sql.replace('$', "?").replace("state_tokens", "tokens").replace("state_workspaces", "workspaces")
}

fn text<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

/// Run a statement on Postgres, on a new connection if the old one turns out to be cut (the database
/// restarted, a proxy closed it): else no token would work until this server restarts too.
fn on_pg<T>(client: &mut postgres::Client, url: &str, run: impl Fn(&mut postgres::Client) -> Result<T, postgres::Error>) -> Result<T, String> {
    let done = run(client);
    if done.is_err() && client.is_closed() {
        *client = crate::store::pg_connect(url)?;
        return run(client).map_err(text);
    }
    done.map_err(text)
}

impl Db {
    /// Run a statement; how many rows it changed.
    fn exec(&mut self, sql: &str, ps: &[Val]) -> Result<usize, String> {
        match self {
            Db::Sqlite(c) => c.execute(&for_sqlite(sql), rusqlite::params_from_iter(ps.iter().map(Val::sqlite))).map_err(text),
            Db::Pg(c, url) => on_pg(c, url, |c| c.execute(sql, &ps.iter().map(Val::pg).collect::<Vec<_>>())).map(|n| n as usize),
        }
    }

    /// Rows of text columns.
    fn rows(&mut self, sql: &str, ps: &[Val]) -> Result<Vec<Vec<Option<String>>>, String> {
        match self {
            Db::Sqlite(c) => {
                let mut st = c.prepare(&for_sqlite(sql)).map_err(text)?;
                let n = st.column_count();
                let rows = st.query_map(rusqlite::params_from_iter(ps.iter().map(Val::sqlite)), |r| (0..n).map(|i| r.get(i)).collect()).map_err(text)?;
                rows.collect::<Result<_, _>>().map_err(text)
            }
            Db::Pg(c, url) => {
                let rows = on_pg(c, url, |c| c.query(sql, &ps.iter().map(Val::pg).collect::<Vec<_>>()))?;
                Ok(rows.iter().map(|r| (0..r.len()).map(|i| r.get(i)).collect()).collect())
            }
        }
    }
}

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS state_workspaces(id TEXT PRIMARY KEY, name TEXT NOT NULL, created BIGINT NOT NULL);
    CREATE TABLE IF NOT EXISTS state_tokens(hash TEXT PRIMARY KEY, ws TEXT NOT NULL, name TEXT NOT NULL, role TEXT NOT NULL, created BIGINT NOT NULL);
    CREATE TABLE IF NOT EXISTS state_users(uid TEXT PRIMARY KEY, email TEXT NOT NULL, name TEXT NOT NULL, created BIGINT NOT NULL);
    CREATE TABLE IF NOT EXISTS state_members(ws TEXT NOT NULL, uid TEXT NOT NULL, role TEXT NOT NULL, PRIMARY KEY(ws, uid));
    CREATE TABLE IF NOT EXISTS state_sessions(hash TEXT PRIMARY KEY, uid TEXT NOT NULL, created BIGINT NOT NULL);
    CREATE TABLE IF NOT EXISTS state_devices(code TEXT PRIMARY KEY, user_code TEXT NOT NULL UNIQUE, name TEXT NOT NULL, created BIGINT NOT NULL, ws TEXT, token TEXT);
    CREATE TABLE IF NOT EXISTS state_bindings(ws TEXT NOT NULL, agent TEXT NOT NULL, token TEXT NOT NULL, created BIGINT NOT NULL, PRIMARY KEY(ws, agent));";

/// What tokens gained since the first databases.
const TOKEN_COLUMNS: &[&str] = &["owner TEXT", "expires BIGINT", "revoked BIGINT", "last_used BIGINT"];

/// Who let a waiting machine in. (`state_devices.token` held the machine's token until it asked for
/// it, and is not written any more: the token is made when it is handed out.)
const DEVICE_COLUMNS: &[&str] = &["uid TEXT"];

pub struct Accounts {
    db: Db,
}

/// Random letters for a code people type: no 0/O, 1/I/L.
fn user_code() -> String {
    const A: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
    let t = new_token();
    let b = t.as_bytes();
    let c: String = (0..8).map(|i| A[(b[3 + i] as usize * 7 + b[11 + i] as usize) % A.len()] as char).collect();
    format!("{}-{}", &c[..4], &c[4..])
}

pub fn hash(token: &str) -> String {
    hex(&Sha256::digest(token.as_bytes()))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn new_token() -> String {
    let mut buf = [0u8; 24];
    use std::io::Read;
    // a token we cannot make random must never be issued
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut buf)).expect("no randomness for tokens (/dev/urandom)");
    format!("st_{}", hex(&buf))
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
        let (db, unless) = match db_url {
            Some(url) => {
                let mut c = crate::store::pg_connect(url)?;
                crate::store::pg_create(&mut c, SCHEMA)?;
                crate::store::pg_schema(&mut c)?;
                (Db::Pg(c, url.to_string()), "IF NOT EXISTS")
            }
            None => {
                std::fs::create_dir_all(dir).map_err(text)?;
                let c = rusqlite::Connection::open(dir.join("accounts.db")).map_err(text)?;
                crate::store::wal(&c).map_err(text)?;
                c.execute_batch(&for_sqlite(SCHEMA)).map_err(text)?;
                (Db::Sqlite(c), "")
            }
        };
        let mut acc = Accounts { db };
        for (table, col) in TOKEN_COLUMNS.iter().map(|c| ("state_tokens", c)).chain(DEVICE_COLUMNS.iter().map(|c| ("state_devices", c))) {
            // (SQLite can only be told again, and refuses)
            let _ = acc.exec(&format!("ALTER TABLE {table} ADD COLUMN {unless} {col}"), &[]);
        }
        // what an earlier version left there: that machine asks again
        let _ = acc.exec("DELETE FROM state_devices WHERE token IS NOT NULL", &[]);
        Ok(acc)
    }

    /// One statement, written for Postgres (`$1`-style placeholders) and run on either database.
    fn exec(&mut self, sql: &str, ps: &[Val]) -> Result<usize, String> {
        self.db.exec(sql, ps)
    }

    /// Rows of text columns, NULL as an empty text.
    fn rows(&mut self, sql: &str, ps: &[Val]) -> Result<Vec<Vec<String>>, String> {
        let rows = self.db.rows(sql, ps)?;
        Ok(rows.into_iter().map(|r| r.into_iter().map(Option::unwrap_or_default).collect()).collect())
    }

    /// The first row, if there is one and the database answers.
    fn row(&mut self, sql: &str, ps: &[Val]) -> Option<Vec<String>> {
        self.rows(sql, ps).ok()?.into_iter().next()
    }

    // ------------------------------------------------------------ people, sessions, devices

    pub fn upsert_user(&mut self, p: &crate::auth::Person) -> Result<(), String> {
        self.exec("INSERT INTO state_users(uid,email,name,created) VALUES($1,$2,$3,$4) ON CONFLICT(uid) DO UPDATE SET email=excluded.email, name=excluded.name", &[s(&p.uid), s(&p.email), s(&p.name), now()])?;
        Ok(())
    }

    pub fn add_member(&mut self, ws: &str, uid: &str, role: &str) -> Result<(), String> {
        self.exec("INSERT INTO state_members(ws,uid,role) VALUES($1,$2,$3) ON CONFLICT(ws,uid) DO UPDATE SET role=excluded.role", &[s(ws), s(uid), s(role)])?;
        Ok(())
    }

    pub fn role_of(&mut self, ws: &str, uid: &str) -> Option<String> {
        Some(self.row("SELECT role FROM state_members WHERE ws=$1 AND uid=$2", &[s(ws), s(uid)])?.remove(0))
    }

    /// (workspace id, name, role) for everything a person belongs to.
    pub fn workspaces_of(&mut self, uid: &str) -> Vec<(String, String, String)> {
        let sql = "SELECT m.ws, COALESCE(w.name, m.ws), m.role FROM state_members m LEFT JOIN state_workspaces w ON w.id = m.ws WHERE m.uid=$1 ORDER BY m.ws";
        self.rows(sql, &[s(uid)]).unwrap_or_default().into_iter().filter_map(|r| <[String; 3]>::try_from(r).ok()).map(|[ws, name, role]| (ws, name, role)).collect()
    }

    pub fn new_session(&mut self, uid: &str) -> Result<String, String> {
        let t = new_token().replacen("st_", "ss_", 1);
        self.exec("INSERT INTO state_sessions(hash,uid,created) VALUES($1,$2,$3)", &[s(&hash(&t)), s(uid), now()])?;
        Ok(t)
    }

    /// The person behind a session cookie (sessions last 30 days).
    pub fn session(&mut self, token: &str) -> Option<crate::auth::Person> {
        let sql = "SELECT u.uid, u.email, u.name FROM state_sessions s JOIN state_users u ON u.uid = s.uid WHERE s.hash=$1 AND s.created > $2";
        let [uid, email, name] = self.row(sql, &[s(&hash(token)), ago(30 * DAY)])?.try_into().ok()?;
        Some(crate::auth::Person { uid, email, name })
    }

    pub fn drop_session(&mut self, token: &str) {
        let _ = self.exec("DELETE FROM state_sessions WHERE hash=$1", &[s(&hash(token))]);
    }

    /// A machine asks to join: (device code it keeps, code the person confirms in the browser).
    pub fn device_start(&mut self, name: &str) -> Result<(String, String), String> {
        let _ = self.exec("DELETE FROM state_devices WHERE created < $1", &[ago(15 * MINUTE)]);
        let (device, code) = (new_token().replacen("st_", "dc_", 1), user_code());
        self.exec("INSERT INTO state_devices(code,user_code,name,created) VALUES($1,$2,$3,$4)", &[s(&hash(&device)), s(&code), s(name), now()])?;
        Ok((device, code))
    }

    /// The machine name waiting under a code people typed (if it has not expired or been used).
    pub fn device_name(&mut self, code: &str) -> Option<String> {
        Some(self.row("SELECT name FROM state_devices WHERE user_code=$1 AND created > $2 AND uid IS NULL", &[typed(code), ago(DEVICE_WAITS)])?.remove(0))
    }

    /// The person `uid` lets the machine in that waits under `code`.
    pub fn device_approve(&mut self, code: &str, ws: &str, uid: &str) -> Result<(), String> {
        self.runs(ws, uid)?;
        match self.exec("UPDATE state_devices SET ws=$1, uid=$2 WHERE user_code=$3 AND created > $4 AND uid IS NULL", &[s(ws), s(uid), typed(code), ago(DEVICE_WAITS)])? {
            1 => Ok(()),
            _ => Err(CODE_GONE.into()),
        }
    }

    /// None: unknown or expired; Some(None): still waiting; Some(Some): approved, the workspace and
    /// a new token for it (made and handed out once).
    pub fn device_poll(&mut self, device: &str) -> Option<Option<(String, String)>> {
        let h = hash(device);
        let [ws, name, uid] = self.row("SELECT ws, name, uid FROM state_devices WHERE code=$1 AND created > $2", &[s(&h), ago(DEVICE_WAITS)])?.try_into().ok()?;
        if uid.is_empty() {
            return Some(None);
        }
        if self.exec("DELETE FROM state_devices WHERE code=$1", &[s(&h)]) != Ok(1) {
            return None;
        }
        let token = self.machine_token(&ws, &name, &uid).ok()?;
        Some(Some((ws, token)))
    }

    /// Whether the person runs this workspace: only then their machines work in it.
    fn runs(&mut self, ws: &str, uid: &str) -> Result<(), String> {
        match self.role_of(ws, uid).as_deref() {
            Some("admin" | "operator") => Ok(()),
            _ => Err("you are not an operator of this workspace".into()),
        }
    }

    /// A token for a person's machine, in a workspace the person runs.
    pub fn machine_token(&mut self, ws: &str, machine: &str, uid: &str) -> Result<String, String> {
        self.runs(ws, uid)?;
        self.create_token_for(ws, machine, "operator", uid)
    }

    // ------------------------------------------------------------ workspaces

    /// (id, name) of every workspace, the oldest first.
    pub fn list(&mut self) -> Vec<(String, String)> {
        let rows = self.rows("SELECT id, name FROM state_workspaces ORDER BY created", &[]).unwrap_or_default();
        rows.into_iter().filter_map(|r| <[String; 2]>::try_from(r).ok()).map(|[id, name]| (id, name)).collect()
    }

    pub fn workspace_exists(&mut self, id: &str) -> bool {
        self.row("SELECT id FROM state_workspaces WHERE id=$1", &[s(id)]).is_some()
    }

    /// The new workspace's id and its admin token.
    pub fn create_workspace(&mut self, name: &str) -> Result<(String, String), String> {
        let mut id = slug(name);
        let mut n = 2;
        while self.workspace_exists(&id) {
            id = format!("{}-{n}", slug(name));
            n += 1;
        }
        self.exec("INSERT INTO state_workspaces(id,name,created) VALUES($1,$2,$3)", &[s(&id), s(name), now()])?;
        let token = self.create_token(&id, "admin", "admin")?;
        Ok((id, token))
    }

    // ------------------------------------------------------------ tokens

    /// A new token. A token's name is a machine's identity in the workspace ("<name>:/path",
    /// `identities::edge_of` reads it back): two machines called "laptop" would speak for each
    /// other's agents, so a taken name gets a suffix.
    pub fn create_token(&mut self, ws: &str, name: &str, role: &str) -> Result<String, String> {
        if !["agent", "operator", "admin"].contains(&role) {
            return Err("role must be agent, operator or admin".into());
        }
        if !crate::identities::is_machine(name) {
            return Err("a token's name names a machine (\"<name>:/path\"): it can't be empty or hold a '/'".into());
        }
        if !self.workspace_exists(ws) {
            return Err(format!("no workspace {ws}"));
        }
        let taken: HashSet<String> = self.rows("SELECT name FROM state_tokens WHERE ws=$1", &[s(ws)])?.into_iter().flatten().collect();
        let suffixed = (2..).map(|i| format!("{name}-{i}"));
        let name = std::iter::once(name.to_string()).chain(suffixed).find(|n| !taken.contains(n)).unwrap_or_default();
        let token = new_token();
        self.exec("INSERT INTO state_tokens(hash,ws,name,role,created) VALUES($1,$2,$3,$4,$5)", &[s(&hash(&token)), s(ws), s(&name), s(role), now()])?;
        Ok(token)
    }

    /// A token that speaks for a person's machine: its agents are that person's.
    pub fn create_token_for(&mut self, ws: &str, name: &str, role: &str, owner: &str) -> Result<String, String> {
        let t = self.create_token(ws, name, role)?;
        self.exec("UPDATE state_tokens SET owner=$1 WHERE hash=$2", &[s(owner), s(&hash(&t))])?;
        Ok(t)
    }

    /// A token that stops working after `days` (0 = only the idle limit applies).
    pub fn create_token_expiring(&mut self, ws: &str, name: &str, role: &str, days: i64) -> Result<String, String> {
        let t = self.create_token(ws, name, role)?;
        if days > 0 {
            self.exec("UPDATE state_tokens SET expires=$1 WHERE hash=$2", &[Val::I(now_ms() + days * DAY), s(&hash(&t))])?;
        }
        Ok(t)
    }

    /// The workspace's tokens, never their secrets: a short id (the start of the hash), name,
    /// role, owner, and when it was made, last used, expires, was revoked (ms, 0 = never).
    pub fn list_tokens(&mut self, ws: &str) -> Result<Vec<Value>, String> {
        let sql = "SELECT substr(hash,1,12), name, role, owner, CAST(created AS TEXT), CAST(last_used AS TEXT), CAST(expires AS TEXT), CAST(revoked AS TEXT) FROM state_tokens WHERE ws=$1 ORDER BY created";
        let token = |r: Vec<String>| json!({"id": r[0], "name": r[1], "role": r[2], "owner": (!r[3].is_empty()).then_some(&r[3]), "created": num(&r[4]), "last_used": num(&r[5]), "expires": num(&r[6]), "revoked": num(&r[7])});
        Ok(self.rows(sql, &[s(ws)])?.into_iter().map(token).collect())
    }

    /// Revoke a workspace's token by id (from `list_tokens`) or name. Returns how many stopped.
    pub fn revoke_token(&mut self, ws: &str, id_or_name: &str) -> Result<usize, String> {
        let key = id_or_name.trim();
        if key.is_empty() {
            return Err("name a token by its id (at least 4 characters) or its name".into());
        }
        // (fewer than 4 characters are a name, and no part of an id)
        let id = if key.len() < 4 { String::new() } else { format!("substr(hash,1,{})=$3 OR ", key.len().min(64)) };
        let sql = format!("UPDATE state_tokens SET revoked=$1 WHERE ws=$2 AND COALESCE(revoked,0)=0 AND ({id}name=$3)");
        self.exec(&sql, &[now(), s(ws), s(key)])
    }

    /// A machine that joined again takes back the name of the token it had (`old`): its paths, its
    /// agents and what waits in its outbox carry that name. Only for a token meant as that machine's
    /// next one: made for the same name (so ours carries a suffix, and the old one may too) and the
    /// same person. The old token stops working and gives up the name. Returns the machine's name.
    pub fn continue_token(&mut self, ws: &str, token: &str, old: &str) -> Result<String, String> {
        let mut find = |h: &str| -> Option<[String; 2]> { self.row("SELECT name, owner FROM state_tokens WHERE ws=$1 AND hash=$2", &[s(ws), s(h)])?.try_into().ok() };
        let (new_hash, old_hash) = (hash(token), hash(old));
        let (Some([new, new_owner]), Some([was, was_owner])) = (find(&new_hash), find(&old_hash)) else { return Err("no such token".into()) };
        // "laptop-3" was made for "laptop"; so was "laptop-2" while another token has that name
        let made_for = |n: &str| n.rsplit_once('-').filter(|(_, i)| i.parse::<u32>().is_ok()).map(|(name, _)| name.to_string());
        let next = made_for(&new).is_some_and(|name| was == name || (made_for(&was).as_ref() == Some(&name) && self.row("SELECT name FROM state_tokens WHERE ws=$1 AND name=$2", &[s(ws), s(&name)]).is_some()));
        if !next || new_owner != was_owner {
            return Err(format!("{new} is not the next token of {was}"));
        }
        // one statement, so that the name never belongs to both or to none
        self.exec(
            "UPDATE state_tokens SET name = CASE WHEN hash=$1 THEN $2 ELSE $3 END, revoked = CASE WHEN hash=$1 OR COALESCE(revoked,0) > 0 THEN revoked ELSE $4 END WHERE ws=$5 AND hash IN ($1, $6)",
            &[s(&new_hash), s(&was), s(&format!("{was} (until {})", &old_hash[..8])), now(), s(ws), s(&old_hash)],
        )?;
        Ok(was)
    }

    /// The token, if it works (`token_works`). A successful check records the use.
    pub fn check(&mut self, token: &str) -> Option<TokenInfo> {
        let h = hash(token);
        let sql = format!("SELECT {LIFE}, t.ws, t.name, t.role, t.owner, u.name FROM state_tokens t LEFT JOIN state_users u ON u.uid = t.owner WHERE t.hash=$1");
        let mut row = self.db.rows(&sql, &[s(&h)]).ok()?.into_iter().next()?.into_iter();
        let life: Vec<Option<String>> = row.by_ref().take(3).collect();
        if !alive(&life) {
            return None;
        }
        let mut next = || row.next().flatten();
        let info = TokenInfo { workspace: next()?, name: next()?, role: next()?, owner: next(), owner_name: next() };
        let _ = self.exec("UPDATE state_tokens SET last_used=$1 WHERE hash=$2", &[now(), s(&h)]);
        Some(info)
    }

    /// Whether the token named `name` in `ws` existed and no longer works (`token_works`). A name
    /// is never given to a second token in a workspace (`create_token` adds a suffix, revoked
    /// tokens included), so a dead token's name stays dead. A name no token has is not dead: a
    /// binding to it holds.
    pub fn token_is_dead(&mut self, ws: &str, name: &str) -> bool {
        let rows = self.db.rows(&format!("SELECT {LIFE} FROM state_tokens t WHERE t.ws=$1 AND t.name=$2"), &[s(ws), s(name)]);
        rows.unwrap_or_default().iter().any(|life| !alive(life))
    }

    // ------------------------------------------------------------ whose agent is whose

    /// Every agent bound to the token that first used it: (workspace, agent, token name).
    pub fn bindings(&mut self) -> Result<Vec<(String, String, String)>, String> {
        let rows = self.rows("SELECT ws, agent, token FROM state_bindings", &[])?;
        Ok(rows.into_iter().filter_map(|r| <[String; 3]>::try_from(r).ok()).map(|[ws, agent, token]| (ws, agent, token)).collect())
    }

    /// Bind `agent` in `ws` to the token `token`, once: a later binding never replaces it.
    pub fn bind(&mut self, ws: &str, agent: &str, token: &str) -> Result<(), String> {
        self.exec("INSERT INTO state_bindings(ws,agent,token,created) VALUES($1,$2,$3,$4) ON CONFLICT(ws, agent) DO NOTHING", &[s(ws), s(agent), s(token), now()])?;
        Ok(())
    }

    /// Forget that `agent` in `ws` belongs to the token `token`.
    pub fn unbind(&mut self, ws: &str, agent: &str, token: &str) -> Result<(), String> {
        self.exec("DELETE FROM state_bindings WHERE ws=$1 AND agent=$2 AND token=$3", &[s(ws), s(agent), s(token)])?;
        Ok(())
    }
}

/// The columns `token_works` judges a token by (the tokens table as `t`), as text: revoked (0 = no),
/// expires (0 = never), and the last use (or, never used, the creation).
const LIFE: &str = "CAST(COALESCE(t.revoked,0) AS TEXT), CAST(COALESCE(t.expires,0) AS TEXT), CAST(COALESCE(t.last_used, t.created) AS TEXT)";

fn num(v: &str) -> i64 {
    v.parse().unwrap_or(0)
}

/// `token_works` for a row of `LIFE`, now.
fn alive(life: &[Option<String>]) -> bool {
    let at = |i: usize| life.get(i).and_then(|v| v.as_deref()).map(num).unwrap_or(0);
    token_works(at(0), at(1), at(2), now_ms(), idle_days())
}

/// The idle limit in days: `STATE_TOKEN_IDLE_DAYS`, default 90; 0 = none.
fn idle_days() -> i64 {
    crate::settings::number("STATE_TOKEN_IDLE_DAYS", 90)
}

/// Whether a token works at `now`: not revoked, not past its expiry (0 = none), and used (or,
/// never used, made) within the last `idle_days` days (0 or less = no limit). The one rule both
/// `Accounts::check` (may this token act?) and `Accounts::token_is_dead` (does its binding of an
/// agent still hold?) apply.
pub fn token_works(revoked: i64, expires: i64, last_used: i64, now: i64, idle_days: i64) -> bool {
    revoked == 0 && (expires == 0 || expires > now) && (idle_days <= 0 || last_used > now.saturating_sub(idle_days.saturating_mul(86_400_000)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every statement runs on both databases (on Postgres when STATE_TEST_PG points at one), and
    /// they answer the same.
    #[test]
    fn a_workspace_its_people_and_its_machines_on_either_database() {
        let dir = crate::scratch::dir("accounts");
        a_day(Accounts::open(&dir, None).unwrap());
        assert!(Accounts::open(&dir, None).is_ok(), "opened again");
        if let Ok(url) = std::env::var("STATE_TEST_PG") {
            a_day(Accounts::open(&dir, Some(&url)).unwrap());
        }
    }

    /// A Postgres that restarted (or a proxy that closed an idle connection) must not leave a server
    /// that takes every token for an unknown one.
    #[test]
    fn postgres_accounts_answer_after_the_connection_was_cut() {
        let Ok(url) = std::env::var("STATE_TEST_PG") else { return };
        let mut acc = Accounts::open(&crate::scratch::dir("cut"), Some(&url)).unwrap();
        let (ws, token) = acc.create_workspace("cut").unwrap();
        for _ in 0..2 {
            assert!(acc.exec("SELECT pg_terminate_backend(pg_backend_pid())", &[]).is_err(), "cut");
            assert_eq!(acc.check(&token).map(|t| t.workspace), Some(ws.clone()));
        }
    }

    /// The database holds no token that works, only hashes; also between the moment a person lets a
    /// machine in and the moment that machine asks for its token, which may never come.
    #[test]
    fn the_database_holds_no_token_as_it_is() {
        let dir = crate::scratch::dir("accounts-plain");
        let mut acc = Accounts::open(&dir, None).unwrap();
        let (ws, _) = acc.create_workspace("team").unwrap();
        acc.add_member(&ws, "u-1", "operator").unwrap();
        let (device, code) = acc.device_start("laptop").unwrap();
        acc.device_approve(&code, &ws, "u-1").unwrap();
        let kept = acc.rows("SELECT code, user_code, name, ws, uid, token FROM state_devices", &[]).unwrap();
        assert!(kept.len() == 1 && !kept.iter().flatten().any(|t| t.starts_with("st_")), "{kept:?}");
        let (_, token) = acc.device_poll(&device).unwrap().unwrap();
        assert_eq!(acc.check(&token).map(|t| (t.name, t.role, t.owner)), Some(("laptop".into(), "operator".into(), Some("u-1".into()))));

        // one an earlier version left there goes when the server starts
        acc.device_start("desk").unwrap();
        acc.exec("UPDATE state_devices SET token='st_old'", &[]).unwrap();
        let mut acc = Accounts::open(&dir, None).unwrap();
        assert!(acc.rows("SELECT token FROM state_devices", &[]).unwrap().is_empty());

        // who no longer runs the workspace lets no machine in
        let (device, code) = acc.device_start("laptop").unwrap();
        acc.device_approve(&code, &ws, "u-1").unwrap();
        acc.add_member(&ws, "u-1", "agent").unwrap();
        assert_eq!(acc.device_poll(&device), None);
    }

    fn a_day(mut acc: Accounts) {
        let name = format!("Team {}", now_ms());
        let (ws, admin) = acc.create_workspace(&name).unwrap();
        let (second, _) = acc.create_workspace(&name).unwrap();
        assert_eq!(second, format!("{ws}-2"));
        assert!(acc.workspace_exists(&ws) && acc.list().contains(&(ws.clone(), name.clone())));
        assert_eq!(acc.check(&admin).map(|t| (t.workspace, t.role, t.owner, t.owner_name)), Some((ws.clone(), "admin".into(), None, None)));

        // a person signs in, runs a workspace, and lets a machine in
        let uid = format!("u-{ws}");
        acc.upsert_user(&crate::auth::Person { uid: uid.clone(), email: "ada@example.com".into(), name: "Ada".into() }).unwrap();
        let cookie = acc.new_session(&uid).unwrap();
        assert_eq!(acc.session(&cookie).map(|p| p.email), Some("ada@example.com".into()));
        acc.drop_session(&cookie);
        assert!(acc.session(&cookie).is_none());
        acc.add_member(&ws, &uid, "agent").unwrap();
        acc.add_member(&ws, &uid, "admin").unwrap();
        assert_eq!((acc.role_of(&ws, &uid), acc.workspaces_of(&uid)), (Some("admin".into()), vec![(ws.clone(), name, "admin".into())]));
        let (device, code) = acc.device_start("laptop").unwrap();
        assert_eq!((acc.device_name(&code.to_lowercase()), acc.device_poll(&device)), (Some("laptop".into()), Some(None)));
        assert!(acc.device_approve(&code, &ws, "nobody").is_err());
        assert!(acc.device_approve(&code, &ws, &uid).is_ok() && acc.device_approve(&code, &ws, &uid).is_err());
        let (of, laptop) = acc.device_poll(&device).unwrap().unwrap();
        assert_eq!((of, acc.device_poll(&device)), (ws.clone(), None));
        assert_eq!(acc.check(&laptop).map(|t| (t.name, t.owner_name)), Some(("laptop".into(), Some("Ada".into()))));

        // the machine joins again and is itself again
        let again = acc.create_token_for(&ws, "laptop", "operator", &uid).unwrap();
        assert_eq!(acc.check(&again).map(|t| t.name), Some("laptop-2".into()));
        assert_eq!(acc.continue_token(&ws, &again, &laptop), Ok("laptop".into()));
        assert!(acc.check(&laptop).is_none() && acc.check(&again).is_some_and(|t| t.name == "laptop"));

        // its agents are its own, until the token is revoked
        acc.bind(&ws, "claude-1", "laptop").unwrap();
        acc.bind(&ws, "claude-1", "admin").unwrap();
        let bound = |acc: &mut Accounts| acc.bindings().unwrap().into_iter().filter(|(w, ..)| *w == ws).map(|(_, a, t)| (a, t)).collect::<Vec<_>>();
        assert_eq!((bound(&mut acc), acc.token_is_dead(&ws, "laptop")), (vec![("claude-1".into(), "laptop".into())], false));
        assert_eq!((acc.revoke_token(&ws, "laptop"), acc.revoke_token(&ws, "laptop")), (Ok(1), Ok(0)));
        assert!(acc.token_is_dead(&ws, "laptop") && !acc.token_is_dead(&ws, "nobody"));
        acc.unbind(&ws, "claude-1", "laptop").unwrap();
        assert_eq!(bound(&mut acc), vec![]);

        acc.create_token_expiring(&ws, "guest", "agent", 1).unwrap();
        let tokens = acc.list_tokens(&ws).unwrap();
        let guest = tokens.iter().find(|t| t["name"] == "guest").unwrap();
        assert_eq!((tokens.len(), &guest["owner"], &guest["last_used"], &guest["revoked"]), (4, &Value::Null, &json!(0), &json!(0)));
        assert!(guest["expires"].as_i64().unwrap() > now_ms());
    }
}
