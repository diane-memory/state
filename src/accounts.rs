//! Who may use a cloud server: workspaces, their tokens, and the people who sign in. One small
//! database, SQLite in the data dir or tables in the shared Postgres. Tokens are stored only as
//! SHA-256 hashes.

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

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

pub fn hash(token: &str) -> String {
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

/// The columns `token_works` judges a token by (the tokens table as `t`), as text: revoked (0 = no), expires (0 = never), and
/// the last use (or, never used, the creation).
const LIFE: &str = "CAST(COALESCE(t.revoked,0) AS TEXT), CAST(COALESCE(t.expires,0) AS TEXT), CAST(COALESCE(t.last_used, t.created) AS TEXT)";

fn num(v: &str) -> i64 {
    v.parse().unwrap_or(0)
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
