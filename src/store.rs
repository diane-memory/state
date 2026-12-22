//! Durable storage. The coordination log (events + snapshots) lives in SQLite (`state.db`, the
//! default: one file, zero setup) or in Postgres (`DATABASE_URL`, for servers without a local
//! disk and for shared hosting; many workspaces share one database, keyed by workspace id).
//! Raw telemetry always goes to a separate local `traces.db`, so high-volume activity never
//! competes with authoritative writes.
//!
//! The engine is the single writer of a workspace: it assigns sequence numbers in memory and
//! appends each step as one atomic batch.

use crate::model::{Event, Seq, State};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;

pub type Res<T> = Result<T, String>;
fn e<E: std::fmt::Display>(x: E) -> String {
    x.to_string()
}

#[derive(Clone, Debug)]
pub enum StoreCfg {
    Sqlite,
    Postgres { url: String, workspace: String },
}

impl StoreCfg {
    /// From the environment: Postgres when DATABASE_URL is set, otherwise SQLite in the data dir.
    pub fn from_env(workspace: &str) -> StoreCfg {
        match std::env::var("DATABASE_URL") {
            Ok(url) if url.starts_with("postgres") => StoreCfg::Postgres { url, workspace: workspace.to_string() },
            _ => StoreCfg::Sqlite,
        }
    }
}

pub enum Log {
    Sqlite(SqliteLog),
    Postgres(PgLog),
}

impl Log {
    pub fn open(dir: &Path) -> Res<Log> {
        Ok(Log::Sqlite(SqliteLog::open(dir).map_err(e)?))
    }

    pub fn open_cfg(dir: &Path, cfg: &StoreCfg) -> Res<Log> {
        match cfg {
            StoreCfg::Sqlite => Log::open(dir),
            StoreCfg::Postgres { url, workspace } => Ok(Log::Postgres(PgLog::open(url, workspace)?)),
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Log::Sqlite(_) => "sqlite",
            Log::Postgres(_) => "postgres",
        }
    }

    pub fn last_seq(&mut self) -> Res<Seq> {
        match self {
            Log::Sqlite(l) => l.last_seq().map_err(e),
            Log::Postgres(l) => l.last_seq(),
        }
    }

    pub fn seq_for_idem(&mut self, idem: &str) -> Res<Option<Seq>> {
        match self {
            Log::Sqlite(l) => l.seq_for_idem(idem).map_err(e),
            Log::Postgres(l) => l.seq_for_idem(idem),
        }
    }

    /// Append a batch atomically: all events or none. Returns the bytes written.
    pub fn append(&mut self, events: &[Event]) -> Res<usize> {
        match self {
            Log::Sqlite(l) => l.append(events).map_err(e),
            Log::Postgres(l) => l.append(events),
        }
    }

    pub fn events_after(&mut self, seq: Seq, limit: usize) -> Res<Vec<Event>> {
        match self {
            Log::Sqlite(l) => l.events_after(seq, limit).map_err(e),
            Log::Postgres(l) => l.events_after(seq, limit),
        }
    }

    pub fn events_before(&mut self, before: Seq, limit: usize) -> Res<Vec<Event>> {
        match self {
            Log::Sqlite(l) => l.events_before(before, limit).map_err(e),
            Log::Postgres(l) => l.events_before(before, limit),
        }
    }

    /// Keep `data`, the state at `version` as JSON, for the next start.
    pub fn put_snapshot(&mut self, version: Seq, data: &[u8]) -> Res<()> {
        match self {
            Log::Sqlite(l) => l.save_snapshot(version, data).map_err(e),
            Log::Postgres(l) => l.save_snapshot(version, data),
        }
    }

    fn latest_snapshot(&mut self) -> Res<Option<Vec<u8>>> {
        match self {
            Log::Sqlite(l) => l.latest_snapshot().map_err(e),
            Log::Postgres(l) => l.latest_snapshot(),
        }
    }

    pub fn count(&mut self) -> i64 {
        match self {
            Log::Sqlite(l) => l.conn.query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0)).unwrap_or(0),
            Log::Postgres(l) => l.count(),
        }
    }

    /// Events in the log after `seq`, readable or not.
    fn count_after(&mut self, seq: Seq) -> i64 {
        match self {
            Log::Sqlite(l) => l.conn.query_row("SELECT COUNT(*) FROM events WHERE seq>?1", [seq as i64], |r| r.get(0)).unwrap_or(0),
            Log::Postgres(l) => l.count_after(seq),
        }
    }

    /// Latest snapshot + replay of everything after it.
    pub fn recover(&mut self) -> Res<(State, usize)> {
        self.recover_counted().map(|(state, replayed, _)| (state, replayed))
    }

    /// `recover`, and how many events after the snapshot could not be read and were skipped: the
    /// state lacks their effects. Starting anyway keeps an upgrade from locking users out; the
    /// count is logged at start and shown in the health check and on the dashboard.
    pub fn recover_counted(&mut self) -> Res<(State, usize, usize)> {
        // a snapshot's lock table counts only if State's proved steps could have built it; if not,
        // the whole log is replayed, through those steps
        let mut state = match self.latest_snapshot()?.and_then(|d| serde_json::from_slice::<State>(&d).ok()).map(|s| s.loaded(crate::model::now_ms())) {
            Some(Some(s)) => s,
            Some(None) => {
                eprintln!("state: the latest snapshot holds a lock table State's steps could not have built; replaying the log from its start");
                State::default()
            }
            None => State::default(),
        };
        let from = state.version;
        let mut replayed = 0;
        let last = self.last_seq()?;
        let mut cursor = state.version;
        while cursor < last {
            let batch = self.events_after(cursor, 5000)?;
            if batch.is_empty() {
                break;
            }
            for ev in &batch {
                state.apply(ev);
                replayed += 1;
            }
            cursor = batch.last().map(|e| e.seq).unwrap_or(last);
        }
        if state.version < last {
            eprintln!("state: {} trailing event(s) could not be replayed; continuing after seq {last}", last - state.version);
            state.version = last;
        }
        let skipped = (self.count_after(from) as usize).saturating_sub(replayed);
        Ok((state, replayed, skipped))
    }
}

fn body_json(ev: &Event) -> String {
    serde_json::to_string(&ev.body).expect("serialize body")
}

fn decode(seq: i64, ts: i64, v: i32, actor: String, idem: Option<String>, body: &str, cause: Option<i64>) -> Option<Event> {
    match serde_json::from_str(body) {
        Ok(body) => Some(Event { seq: seq as Seq, ts, v: v as u16, actor, idem, cause: cause.map(|c| c as Seq), body }),
        Err(err) => {
            // an unreadable event must not vanish silently: `recover_counted` counts it, and the
            // count is shown at start, in the health check and on the dashboard
            eprintln!("state: skipping unreadable event {seq}: {err}");
            None
        }
    }
}

// ---------------------------------------------------------------- SQLite

pub struct SqliteLog {
    pub conn: Connection,
}

/// Write-ahead logging, for a file that another process may be opening for the first time too: SQLite
/// waits for it elsewhere, but not always in this step.
pub fn wal(conn: &Connection) -> rusqlite::Result<()> {
    let t0 = std::time::Instant::now();
    while let Err(e) = conn.execute_batch("PRAGMA journal_mode=WAL") {
        if t0.elapsed().as_secs() >= 5 || e.sqlite_error_code() != Some(rusqlite::ErrorCode::DatabaseBusy) {
            return Err(e);
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    Ok(())
}

fn tune(conn: &Connection) -> rusqlite::Result<()> {
    wal(conn)?;
    conn.execute_batch(
        "PRAGMA synchronous=NORMAL;
         PRAGMA temp_store=MEMORY;
         PRAGMA cache_size=-4000;
         PRAGMA busy_timeout=2000;",
    )
}

impl SqliteLog {
    pub fn open(dir: &Path) -> rusqlite::Result<SqliteLog> {
        let mut conn = Connection::open(dir.join("state.db"))?;
        tune(&conn)?;
        // (the last thing made below)
        let whole = |c: &Connection| c.prepare("SELECT 1 FROM pragma_table_info('events') WHERE name='cause'")?.exists([]);
        if !whole(&conn)? {
            // one process at a time looks at what is there and adds what is missing
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            if !whole(&tx)? {
                tx.execute_batch(
                    "CREATE TABLE IF NOT EXISTS events(
                        seq INTEGER PRIMARY KEY,
                        ts INTEGER NOT NULL,
                        v INTEGER NOT NULL,
                        actor TEXT NOT NULL,
                        kind TEXT NOT NULL,
                        idem TEXT UNIQUE,
                        body TEXT NOT NULL
                     );
                     CREATE INDEX IF NOT EXISTS events_kind ON events(kind, seq);
                     CREATE TABLE IF NOT EXISTS snapshots(
                        seq INTEGER PRIMARY KEY,
                        ts INTEGER NOT NULL,
                        data BLOB NOT NULL
                     );
                     -- (v1 logs had no such column)
                     ALTER TABLE events ADD COLUMN cause INTEGER;
                     CREATE INDEX events_cause ON events(cause);",
                )?;
            }
            tx.commit()?;
        }
        Ok(SqliteLog { conn })
    }

    fn last_seq(&self) -> rusqlite::Result<Seq> {
        self.conn.query_row("SELECT COALESCE(MAX(seq),0) FROM events", [], |r| r.get::<_, i64>(0)).map(|v| v as Seq)
    }

    fn seq_for_idem(&self, idem: &str) -> rusqlite::Result<Option<Seq>> {
        self.conn.query_row("SELECT seq FROM events WHERE idem=?1", [idem], |r| r.get::<_, i64>(0)).optional().map(|o| o.map(|v| v as Seq))
    }

    fn append(&self, events: &[Event]) -> rusqlite::Result<usize> {
        let tx = self.conn.unchecked_transaction()?;
        let mut bytes = 0;
        {
            let mut st = tx.prepare_cached("INSERT INTO events(seq,ts,v,actor,kind,idem,body,cause) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)")?;
            for ev in events {
                let body = body_json(ev);
                bytes += body.len();
                st.execute(params![ev.seq as i64, ev.ts, ev.v, ev.actor, ev.body.kind(), ev.idem, body, ev.cause.map(|c| c as i64)])?;
            }
        }
        tx.commit()?;
        Ok(bytes)
    }

    fn rows(&self, sql: &str, a: i64, b: i64) -> rusqlite::Result<Vec<Event>> {
        let mut st = self.conn.prepare_cached(sql)?;
        let rows = st.query_map(params![a, b], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i32>(2)?, r.get::<_, String>(3)?, r.get::<_, Option<String>>(4)?, r.get::<_, String>(5)?, r.get::<_, Option<i64>>(6)?))
        })?;
        Ok(rows.filter_map(|r| r.ok()).filter_map(|(s, t, v, a, i, b, c)| decode(s, t, v, a, i, &b, c)).collect())
    }

    fn events_after(&self, seq: Seq, limit: usize) -> rusqlite::Result<Vec<Event>> {
        self.rows("SELECT seq,ts,v,actor,idem,body,cause FROM events WHERE seq>?1 ORDER BY seq LIMIT ?2", seq as i64, limit as i64)
    }

    fn events_before(&self, before: Seq, limit: usize) -> rusqlite::Result<Vec<Event>> {
        self.rows("SELECT seq,ts,v,actor,idem,body,cause FROM events WHERE seq<?1 ORDER BY seq DESC LIMIT ?2", before.min(i64::MAX as u64) as i64, limit as i64)
    }

    fn save_snapshot(&self, version: Seq, data: &[u8]) -> rusqlite::Result<()> {
        self.conn.execute("INSERT OR REPLACE INTO snapshots(seq,ts,data) VALUES(?1,?2,?3)", params![version as i64, crate::model::now_ms(), data])?;
        // keep the last three
        self.conn.execute("DELETE FROM snapshots WHERE seq NOT IN (SELECT seq FROM snapshots ORDER BY seq DESC LIMIT 3)", [])?;
        Ok(())
    }

    fn latest_snapshot(&self) -> rusqlite::Result<Option<Vec<u8>>> {
        self.conn.query_row("SELECT data FROM snapshots ORDER BY seq DESC LIMIT 1", [], |r| r.get(0)).optional()
    }
}

// ---------------------------------------------------------------- Postgres

pub struct PgLog {
    client: postgres::Client,
    ws: String,
}

/// TLS unless the URL says sslmode=disable (local servers, docker networks).
#[allow(deprecated)]
pub fn pg_connect(url: &str) -> Res<postgres::Client> {
    if url.contains("sslmode=disable") {
        return postgres::Client::connect(url, postgres::NoTls).map_err(e);
    }
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = rustls::ClientConfig::builder().with_root_certificates(roots).with_no_client_auth();
    let tls = tokio_postgres_rustls::MakeRustlsConnect::new(config);
    postgres::Client::connect(url, tls).map_err(e)
}

/// Create what is missing. `CREATE … IF NOT EXISTS` fails when two servers start on an empty database
/// at the same moment and both find nothing, so one waits for the other (the batch is one
/// transaction, and the lock ends with it).
pub fn pg_create(client: &mut postgres::Client, sql: &str) -> Res<()> {
    client.batch_execute(&format!("SELECT pg_advisory_xact_lock(7823659);\n{sql}")).map_err(e)
}

pub fn pg_schema(client: &mut postgres::Client) -> Res<()> {
    pg_create(
        client,
        "CREATE TABLE IF NOT EXISTS state_events(
                ws TEXT NOT NULL,
                seq BIGINT NOT NULL,
                ts BIGINT NOT NULL,
                v INT NOT NULL,
                actor TEXT NOT NULL,
                kind TEXT NOT NULL,
                idem TEXT,
                cause BIGINT,
                body TEXT NOT NULL,
                PRIMARY KEY (ws, seq)
             );
             CREATE UNIQUE INDEX IF NOT EXISTS state_events_idem ON state_events(ws, idem) WHERE idem IS NOT NULL;
             CREATE TABLE IF NOT EXISTS state_snapshots(
                ws TEXT NOT NULL,
                seq BIGINT NOT NULL,
                ts BIGINT NOT NULL,
                data BYTEA NOT NULL,
                PRIMARY KEY (ws, seq)
             );",
    )
}

impl PgLog {
    pub fn open(url: &str, ws: &str) -> Res<PgLog> {
        let mut client = pg_connect(url)?;
        pg_schema(&mut client)?;
        Ok(PgLog { client, ws: ws.to_string() })
    }

    fn last_seq(&mut self) -> Res<Seq> {
        let row = self.client.query_one("SELECT COALESCE(MAX(seq),0) FROM state_events WHERE ws=$1", &[&self.ws]).map_err(e)?;
        Ok(row.get::<_, i64>(0) as Seq)
    }

    fn seq_for_idem(&mut self, idem: &str) -> Res<Option<Seq>> {
        let row = self.client.query_opt("SELECT seq FROM state_events WHERE ws=$1 AND idem=$2", &[&self.ws, &idem]).map_err(e)?;
        Ok(row.map(|r| r.get::<_, i64>(0) as Seq))
    }

    fn append(&mut self, events: &[Event]) -> Res<usize> {
        let mut tx = self.client.transaction().map_err(e)?;
        let st = tx.prepare("INSERT INTO state_events(ws,seq,ts,v,actor,kind,idem,cause,body) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)").map_err(e)?;
        let mut bytes = 0;
        for ev in events {
            let body = body_json(ev);
            bytes += body.len();
            let (seq, v, cause) = (ev.seq as i64, ev.v as i32, ev.cause.map(|c| c as i64));
            tx.execute(&st, &[&self.ws, &seq, &ev.ts, &v, &ev.actor, &ev.body.kind(), &ev.idem, &cause, &body]).map_err(e)?;
        }
        tx.commit().map_err(e)?;
        Ok(bytes)
    }

    fn decode_rows(rows: Vec<postgres::Row>) -> Vec<Event> {
        rows.iter().filter_map(|r| decode(r.get(0), r.get(1), r.get(2), r.get(3), r.get(4), r.get::<_, String>(5).as_str(), r.get(6))).collect()
    }

    fn events_after(&mut self, seq: Seq, limit: usize) -> Res<Vec<Event>> {
        let rows = self.client.query("SELECT seq,ts,v,actor,idem,body,cause FROM state_events WHERE ws=$1 AND seq>$2 ORDER BY seq LIMIT $3", &[&self.ws, &(seq as i64), &(limit as i64)]).map_err(e)?;
        Ok(Self::decode_rows(rows))
    }

    fn events_before(&mut self, before: Seq, limit: usize) -> Res<Vec<Event>> {
        let before = before.min(i64::MAX as u64) as i64;
        let rows = self.client.query("SELECT seq,ts,v,actor,idem,body,cause FROM state_events WHERE ws=$1 AND seq<$2 ORDER BY seq DESC LIMIT $3", &[&self.ws, &before, &(limit as i64)]).map_err(e)?;
        Ok(Self::decode_rows(rows))
    }

    fn save_snapshot(&mut self, version: Seq, data: &[u8]) -> Res<()> {
        let (v, ts) = (version as i64, crate::model::now_ms());
        self.client
            .execute("INSERT INTO state_snapshots(ws,seq,ts,data) VALUES($1,$2,$3,$4) ON CONFLICT (ws, seq) DO UPDATE SET data=EXCLUDED.data, ts=EXCLUDED.ts", &[&self.ws, &v, &ts, &data])
            .map_err(e)?;
        self.client
            .execute("DELETE FROM state_snapshots WHERE ws=$1 AND seq NOT IN (SELECT seq FROM state_snapshots WHERE ws=$1 ORDER BY seq DESC LIMIT 3)", &[&self.ws])
            .map_err(e)?;
        Ok(())
    }

    fn latest_snapshot(&mut self) -> Res<Option<Vec<u8>>> {
        let row = self.client.query_opt("SELECT data FROM state_snapshots WHERE ws=$1 ORDER BY seq DESC LIMIT 1", &[&self.ws]).map_err(e)?;
        Ok(row.map(|r| r.get(0)))
    }

    fn count(&mut self) -> i64 {
        self.client.query_one("SELECT COUNT(*) FROM state_events WHERE ws=$1", &[&self.ws]).map(|r| r.get(0)).unwrap_or(0)
    }

    fn count_after(&mut self, seq: Seq) -> i64 {
        self.client.query_one("SELECT COUNT(*) FROM state_events WHERE ws=$1 AND seq>$2", &[&self.ws, &(seq as i64)]).map(|r| r.get(0)).unwrap_or(0)
    }
}

// ---------------------------------------------------------------- traces

pub struct TraceDb {
    pub conn: Connection,
}

impl TraceDb {
    pub fn open(dir: &Path) -> rusqlite::Result<TraceDb> {
        let conn = Connection::open(dir.join("traces.db"))?;
        tune(&conn)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS traces(
                id INTEGER PRIMARY KEY,
                ts INTEGER NOT NULL,
                last_ts INTEGER NOT NULL,
                agent TEXT NOT NULL,
                hook TEXT NOT NULL,
                tool TEXT NOT NULL,
                target TEXT NOT NULL,
                status TEXT NOT NULL,
                detail TEXT NOT NULL,
                raw_bytes INTEGER NOT NULL,
                count INTEGER NOT NULL DEFAULT 1
             );
             CREATE INDEX IF NOT EXISTS traces_agent ON traces(agent, id);",
        )?;
        Ok(TraceDb { conn })
    }
}
