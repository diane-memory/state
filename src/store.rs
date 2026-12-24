//! Durable storage. The coordination log (events + snapshots) lives in SQLite (`state.db`, the
//! default: one file, zero setup) or in Postgres (`DATABASE_URL`, for servers without a local
//! disk and for shared hosting; many workspaces share one database, keyed by workspace id).
//!
//! The engine is the single writer of a workspace: it assigns sequence numbers in memory and
//! appends each step as one atomic batch.

use crate::model::{Event, Seq, State};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::BTreeSet;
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

    fn last_seq(&mut self) -> Res<Seq> {
        match self {
            Log::Sqlite(l) => l.last_seq().map_err(e),
            Log::Postgres(l) => l.last_seq(),
        }
    }

    /// The log as a file, which the engine writes itself. One in Postgres is written behind the
    /// engine, by `persist.rs`.
    pub fn file(&self) -> Res<&SqliteLog> {
        match self {
            Log::Sqlite(l) => Ok(l),
            Log::Postgres(_) => Err("a log in Postgres is written by its persister".into()),
        }
    }

    pub fn events_after(&mut self, seq: Seq, limit: usize) -> Res<Vec<Event>> {
        Ok(self.rows_after(seq, limit)?.into_iter().filter_map(|(_, ev)| ev).collect())
    }

    /// The events after `seq`, those that cannot be read too (None).
    fn rows_after(&mut self, seq: Seq, limit: usize) -> Res<Vec<(Seq, Option<Event>)>> {
        match self {
            Log::Sqlite(l) => l.rows_after(seq, limit).map_err(e),
            Log::Postgres(l) => l.rows_after(seq, limit),
        }
    }

    pub fn events_before(&mut self, before: Seq, limit: usize) -> Res<Vec<Event>> {
        match self {
            Log::Sqlite(l) => l.events_before(before, limit).map_err(e),
            Log::Postgres(l) => l.events_before(before, limit),
        }
    }

    /// The newest snapshot of a version before `seq`, and its version.
    fn snapshot_before(&mut self, seq: Seq) -> Res<Option<(Seq, Vec<u8>)>> {
        let seq = seq.min(i64::MAX as u64) as i64;
        match self {
            Log::Sqlite(l) => l.snapshot_before(seq).map_err(e),
            Log::Postgres(l) => l.snapshot_before(seq),
        }
    }

    pub fn count(&mut self) -> i64 {
        match self {
            Log::Sqlite(l) => l.conn.query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0)).unwrap_or(0),
            Log::Postgres(l) => l.count(),
        }
    }

    /// The events the state lacks, and its snapshots with it, since State could not read them.
    fn missed(&mut self) -> Res<BTreeSet<Seq>> {
        match self {
            Log::Sqlite(l) => l.missed().map_err(e),
            Log::Postgres(l) => l.missed(),
        }
    }

    fn set_missed(&mut self, missed: &BTreeSet<Seq>) -> Res<()> {
        match self {
            Log::Sqlite(l) => l.set_missed(missed).map_err(e),
            Log::Postgres(l) => l.set_missed(missed),
        }
    }

    fn drop_snapshots(&mut self) -> Res<()> {
        match self {
            Log::Sqlite(l) => l.conn.execute("DELETE FROM snapshots", []).map(drop).map_err(e),
            Log::Postgres(l) => l.client.execute("DELETE FROM state_snapshots WHERE ws=$1", &[&l.ws]).map(drop).map_err(e),
        }
    }

    /// Latest snapshot + replay of everything after it.
    pub fn recover(&mut self) -> Res<(State, usize)> {
        self.recover_counted().map(|(state, replayed, _)| (state, replayed))
    }

    /// `recover`, and how many events of the log could not be read and were skipped: the state lacks
    /// their effects. Starting anyway keeps an upgrade from locking users out; the count is logged at
    /// start and shown in the health check and on the dashboard. They are tried again at every start:
    /// a later State may read them.
    pub fn recover_counted(&mut self) -> Res<(State, usize, usize)> {
        let (mut state, mut before) = (State::default(), Seq::MAX);
        while let Some((seq, data)) = self.snapshot_before(before)? {
            // a snapshot's lock table counts only if State's proved steps could have built it; if not,
            // the whole log is replayed, through those steps
            match serde_json::from_slice::<State>(&data).map(|s| s.loaded(crate::model::now_ms())) {
                Ok(Some(s)) => state = s,
                Ok(None) => eprintln!("state: the latest snapshot holds a lock table State's steps could not have built; replaying the log from its start"),
                Err(err) => {
                    eprintln!("state: the snapshot after event {seq} cannot be read ({err}); starting from the one before it, or from the log");
                    before = seq;
                    continue;
                }
            }
            break;
        }
        let known = self.missed()?;
        let mut missed: BTreeSet<Seq> = known.range(..=state.version).copied().collect();
        // (asked once for all that are gone in one place)
        let mut there = 0;
        for seq in missed.clone() {
            if seq < there {
                continue;
            }
            let (at, read) = self.rows_after(seq - 1, 1)?.first().map_or((Seq::MAX, false), |(at, ev)| (*at, ev.is_some()));
            there = at;
            if at == seq && read {
                eprintln!("state: event {seq}, which an earlier start could not read, can be read now; replaying the log from its start");
                self.drop_snapshots()?;
                (state, missed) = (State::default(), BTreeSet::new());
                break;
            }
        }
        let mut replayed = 0;
        // (the last ones may be among those that are gone: their numbers are not given out again)
        let last = self.last_seq()?.max(known.last().copied().unwrap_or(0));
        let mut cursor = state.version;
        while cursor < last {
            let rows = self.rows_after(cursor, 5000)?;
            if rows.is_empty() {
                missed.extend(cursor + 1..=last);
                break;
            }
            for (seq, ev) in rows {
                // (a number that is not there is an event that was; so many at once, and unknown so
                // far, is a damaged number)
                if seq - cursor > 1_000_000 && !known.contains(&(cursor + 1)) {
                    return Err(format!("malformed: event {cursor} is followed by {seq}"));
                }
                missed.extend(cursor + 1..seq);
                match ev {
                    Some(ev) => {
                        state.apply(&ev);
                        replayed += 1;
                    }
                    None => drop(missed.insert(seq)),
                }
                cursor = seq;
            }
        }
        if state.version < last {
            eprintln!("state: {} trailing event(s) could not be replayed; continuing after seq {last}", last - state.version);
            // (when that was is in an event it could not read)
            (state.version, state.at) = (last, 0);
        }
        if missed != known {
            self.set_missed(&missed)?;
        }
        Ok((state, replayed, missed.len()))
    }
}

/// What a start found in the log.
pub struct Start {
    pub log: Log,
    pub state: State,
    pub replayed: usize,
    pub skipped: usize,
    /// the last `recent` events, newest first
    pub recent: Vec<Event>,
}

/// Open the log in `dir` and fold it. What a person should know of it is added to `problems`: a
/// damaged file is set aside, and State goes on with what can be read of it. `copy`: it is a machine's
/// copy of a workspace, which its server has whole.
pub fn start(dir: &Path, cfg: &StoreCfg, copy: bool, recent: usize, problems: &mut Vec<String>) -> Res<Start> {
    let go = || -> Res<Start> {
        let mut log = Log::open_cfg(dir, cfg)?;
        let (state, replayed, skipped) = log.recover_counted()?;
        let recent = log.events_before(u64::MAX / 2, recent)?;
        Ok(Start { log, state, replayed, skipped, recent })
    };
    let file = dir.join("state.db");
    if matches!(cfg, StoreCfg::Sqlite) {
        finish_replace(dir, "state.db")?;
    }
    match go() {
        Err(why) if damaged(&why) && matches!(cfg, StoreCfg::Sqlite) => {
            nobody_else(dir)?;
            eprintln!("state: {} is damaged ({why}); reading what is whole into a new file", file.display());
            if copy {
                let aside = salvage(dir).or_else(|_| set_aside(dir, "state.db"))?;
                problems.push(format!("this machine's copy of the team's state was damaged ({why}) and is made again from the server; nothing of the team's is lost, and the damaged file is kept as {aside} in {}", dir.display()));
                return go();
            }
            let aside = salvage(dir).map_err(|err| {
                if damaged(&err) || err == NO_END {
                    format!("state.db is damaged and nothing in it can be read ({err}). Put a backup of it in its place, or move it out of the folder to start with an empty log")
                } else {
                    format!("state.db is damaged, and what can be read of it could not be written into a new file beside it ({err}). Nothing was changed: leave state.db where it is, make room on the disk (as much as it takes twice) if that is full, and start State again")
                }
            })?;
            problems.push(format!("state.db was damaged ({why}). State goes on with what could be read of it; the damaged file is kept beside it as {aside}. If something is missing, a backup may still have it"));
            go()
        }
        r => r,
    }
}

/// Whether a database's error says that its file is damaged (and not busy, full or out of reach).
pub fn damaged(err: &str) -> bool {
    err.contains("malformed") || err.contains("not a database")
}

/// A damaged `state.db`, to read what can be read. SQLite reads nothing of a file that is shorter than
/// it should be (a copy that was cut off), unless it may expect anything (`writable_schema`).
fn damaged_file(dir: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open(dir.join("state.db"))?;
    conn.execute_batch("PRAGMA writable_schema=ON; PRAGMA busy_timeout=2000;")?;
    Ok(conn)
}

/// Whether no other process has `state.db` open: one that has would go on writing into the file that is
/// set aside. SQLite leaves its write-ahead log only when nobody else uses the file.
fn nobody_else(dir: &Path) -> Res<()> {
    let Ok(conn) = damaged_file(dir) else { return Ok(()) };
    match conn.query_row("PRAGMA journal_mode=DELETE", [], |r| r.get::<_, String>(0)) {
        Err(err) if damaged(&err.to_string()) => Ok(()),
        Ok(mode) if mode == "delete" => Ok(()),
        _ => Err(format!("state.db in {} is damaged, and another State is using it. Stop that one (state down) and start again: what can be read is then kept", dir.display())),
    }
}

/// Why `salvage` finds nothing in a file that it can open.
const NO_END: &str = "it does not say how many events it had";

/// A new file for a database, beside it, to be filled and then given to `replace`: what is left of one
/// that did not get so far is removed.
pub fn beside(dir: &Path, name: &str) -> std::path::PathBuf {
    for part in ["-wal", "-shm", "-journal", ""] {
        let _ = std::fs::remove_file(dir.join(format!("{name}.new{part}")));
    }
    dir.join(format!("{name}.new"))
}

/// Put the finished file from `beside` in the place of a damaged database, which is set aside under the
/// name returned. From its first step on the new one is known to be whole (`finish_replace`).
pub fn replace(dir: &Path, name: &str) -> Res<String> {
    std::fs::rename(dir.join(format!("{name}.new")), dir.join(format!("{name}.whole"))).map_err(e)?;
    let aside = set_aside(dir, name)?;
    finish_replace(dir, name)?;
    Ok(aside)
}

/// The last step of `replace`, also for one that was stopped before it.
pub fn finish_replace(dir: &Path, name: &str) -> Res<()> {
    let (file, whole) = (dir.join(name), dir.join(format!("{name}.whole")));
    if !file.exists() && whole.exists() {
        std::fs::rename(whole, file).map_err(e)?;
    }
    Ok(())
}

/// Move a damaged database out of the way, under a new name beside it, which is returned.
pub fn set_aside(dir: &Path, name: &str) -> Res<String> {
    let aside = format!("{name}.damaged-{}", crate::model::now_ms());
    // (its log first: SQLite would take one that is left for the next file's)
    for part in ["-wal", "-shm", ""] {
        match std::fs::rename(dir.join(format!("{name}{part}")), dir.join(format!("{aside}{part}"))) {
            Err(err) if part.is_empty() || err.kind() != std::io::ErrorKind::NotFound => return Err(err.to_string()),
            _ => {}
        }
    }
    Ok(aside)
}

/// Copy what is whole in a damaged `state.db` into a new one that takes its place; the damaged one is
/// set aside, under the name returned. Events that cannot be read are noted as missed.
fn salvage(dir: &Path) -> Res<String> {
    // (half a copy only takes room)
    copy_whole(dir).inspect_err(|_| drop(beside(dir, "state.db")))?;
    replace(dir, "state.db")
}

fn copy_whole(dir: &Path) -> Res<()> {
    let new = beside(dir, "state.db");
    let old = damaged_file(dir).and_then(SqliteLog::on).map_err(e)?;
    let to = SqliteLog::open_file(&new).map_err(e)?;
    old.conn.execute("ATTACH ?1 AS new", [new.to_string_lossy()]).map_err(e)?;
    let number = |sql: &str| old.conn.query_row(sql, [], |r| r.get::<_, Option<i64>>(0)).ok().flatten();
    // where the log ended, from whatever still knows it, or how far it can be read; an event takes some
    // room, so a number beyond what fits into the file is damage too (an edge's copy has snapshots only)
    let ends = ["SELECT COALESCE(MAX(seq),0) FROM events", "SELECT COALESCE(MAX(seq),0) FROM (SELECT seq FROM events INDEXED BY events_kind)"];
    let room: u64 = ["state.db", "state.db-wal"].iter().filter_map(|f| std::fs::metadata(dir.join(f)).ok()).map(|m| m.len() / 20).sum();
    let room = room as i64;
    let from = |a: i64| number(&format!("SELECT seq FROM events WHERE seq>={a} ORDER BY seq LIMIT 1")).filter(|n| *n <= room);
    let readable = || {
        // (looked for from many places: there may be more than one hole)
        let step = room / 4096 + 1;
        let (mut end, mut beyond) = ((0..4096).filter_map(|n| from(n * step + 1)).max()?, room + 1);
        while beyond - end > 1 {
            let middle = end + (beyond - end) / 2;
            match from(middle) {
                Some(n) => end = n,
                None => beyond = middle,
            }
        }
        Some(end)
    };
    let known = || readable().max(number("SELECT MAX(seq) FROM snapshots").filter(|n| *n <= room));
    let last = ends.iter().filter_map(|sql| number(sql)).find(|n| *n <= room).or_else(known).ok_or(NO_END)?;
    let copy = |table: &str, a: i64, b: i64| old.conn.execute(&format!("INSERT OR IGNORE INTO new.{table} SELECT * FROM main.{table} WHERE seq BETWEEN ?1 AND ?2"), [a, b]);
    // a range with something damaged in it is halved until that stands alone
    let mut ranges: Vec<(i64, i64)> = (0..=last / 10_000).map(|n| (n * 10_000 + 1, (n + 1) * 10_000)).collect();
    while let Some((a, b)) = ranges.pop() {
        match copy("events", a, b) {
            Err(err) if !damaged(&err.to_string()) => return Err(err.to_string()),
            Err(_) if a < b => ranges.extend([(a, (a + b) / 2), ((a + b) / 2 + 1, b)]),
            _ => {}
        }
    }
    let mut before = i64::MAX;
    while let Some(seq) = number(&format!("SELECT MAX(seq) FROM snapshots WHERE seq<{before}")) {
        // (one that cannot be read only saved time)
        let _ = copy("snapshots", seq, seq);
        before = seq;
    }
    let mut missed = old.missed().unwrap_or_default();
    let mut st = to.conn.prepare("SELECT seq FROM events ORDER BY seq").map_err(e)?;
    let mut next = 1;
    for seq in st.query_map([], |r| r.get::<_, i64>(0)).map_err(e)? {
        let seq = seq.map_err(e)?;
        missed.extend((next..seq).map(|s| s as Seq));
        next = seq + 1;
    }
    missed.extend((next..=last).map(|s| s as Seq));
    drop(st);
    to.set_missed(&missed).map_err(e)?;
    drop(old);
    // all of it in the one file that will be moved. (Closing it does that too, but does not say when it
    // could not, on a full disk.)
    to.conn.query_row("PRAGMA journal_mode=DELETE", [], |_| Ok(())).map_err(e)
}

pub fn body_json(ev: &Event) -> String {
    serde_json::to_string(&ev.body).expect("serialize body")
}

fn decode(seq: i64, ts: i64, v: i32, actor: String, idem: Option<String>, body: &str, cause: Option<i64>) -> Option<Event> {
    match serde_json::from_str(body) {
        Ok(body) => Some(Event { seq: seq as Seq, ts, v: v as u16, actor, idem, cause: cause.map(|c| c as Seq), body }),
        Err(err) => unreadable(seq, err),
    }
}

/// An unreadable event must not vanish silently: `recover_counted` counts it, and the count is shown
/// at start, in the health check and on the dashboard.
fn unreadable<E: std::fmt::Display>(seq: i64, err: E) -> Option<Event> {
    eprintln!("state: skipping unreadable event {seq}: {err}");
    None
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

/// How State opens a SQLite file of its own.
pub fn tune(conn: &Connection) -> rusqlite::Result<()> {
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
        Self::open_file(&dir.join("state.db"))
    }

    fn open_file(file: &Path) -> rusqlite::Result<SqliteLog> {
        Self::on(Connection::open(file)?)
    }

    fn on(mut conn: Connection) -> rusqlite::Result<SqliteLog> {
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

    /// Whether a step with this idempotency key was recorded.
    pub fn has_idem(&self, idem: &str) -> rusqlite::Result<bool> {
        self.conn.prepare_cached("SELECT 1 FROM events WHERE idem=?1")?.exists([idem])
    }

    /// Append a batch atomically: all events or none. Returns the bytes written.
    pub fn append(&self, events: &[Event]) -> rusqlite::Result<usize> {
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

    fn rows(&self, sql: &str, a: i64, b: i64) -> rusqlite::Result<Vec<(Seq, Option<Event>)>> {
        let mut st = self.conn.prepare_cached(sql)?;
        let mut rows = st.query(params![a, b])?;
        let mut out = vec![];
        while let Some(r) = rows.next()? {
            let seq: i64 = r.get(0)?;
            let read = || Ok::<_, rusqlite::Error>(decode(seq, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, &r.get::<_, String>(5)?, r.get(6)?));
            // (a column of another type or text that is none: one row, not the file)
            out.push((seq as Seq, read().unwrap_or_else(|err| unreadable(seq, err))));
        }
        Ok(out)
    }

    fn rows_after(&self, seq: Seq, limit: usize) -> rusqlite::Result<Vec<(Seq, Option<Event>)>> {
        self.rows("SELECT seq,ts,v,actor,idem,body,cause FROM events WHERE seq>?1 ORDER BY seq LIMIT ?2", seq as i64, limit as i64)
    }

    fn events_before(&self, before: Seq, limit: usize) -> rusqlite::Result<Vec<Event>> {
        let rows = self.rows("SELECT seq,ts,v,actor,idem,body,cause FROM events WHERE seq<?1 ORDER BY seq DESC LIMIT ?2", before.min(i64::MAX as u64) as i64, limit as i64)?;
        Ok(rows.into_iter().filter_map(|(_, ev)| ev).collect())
    }

    // (the table is there once there is something to put into it)
    fn missed(&self) -> rusqlite::Result<BTreeSet<Seq>> {
        if !self.conn.prepare("SELECT 1 FROM sqlite_master WHERE name='missed'")?.exists([])? {
            return Ok(BTreeSet::new());
        }
        let mut st = self.conn.prepare("SELECT seq FROM missed")?;
        let seqs = st.query_map([], |r| r.get::<_, i64>(0).map(|s| s as Seq))?.collect();
        seqs
    }

    fn set_missed(&self, missed: &BTreeSet<Seq>) -> rusqlite::Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute_batch("CREATE TABLE IF NOT EXISTS missed(seq INTEGER PRIMARY KEY); DELETE FROM missed;")?;
        for seq in missed {
            tx.prepare_cached("INSERT INTO missed(seq) VALUES(?1)")?.execute([*seq as i64])?;
        }
        tx.commit()
    }

    /// Keep `data`, the state at `version` as JSON, for the next start.
    pub fn put_snapshot(&self, version: Seq, data: &[u8]) -> rusqlite::Result<()> {
        self.conn.execute("INSERT OR REPLACE INTO snapshots(seq,ts,data) VALUES(?1,?2,?3)", params![version as i64, crate::model::now_ms(), data])?;
        // keep the last three; one from further on is of another log (an edge's copy, whose server
        // was restored from a backup)
        self.conn.execute("DELETE FROM snapshots WHERE seq > ?1 OR seq NOT IN (SELECT seq FROM snapshots WHERE seq <= ?1 ORDER BY seq DESC LIMIT 3)", [version as i64])?;
        Ok(())
    }

    fn snapshot_before(&self, seq: i64) -> rusqlite::Result<Option<(Seq, Vec<u8>)>> {
        self.conn.query_row("SELECT seq,data FROM snapshots WHERE seq<?1 ORDER BY seq DESC LIMIT 1", [seq], |r| Ok((r.get::<_, i64>(0)? as Seq, r.get(1)?))).optional()
    }
}

// ---------------------------------------------------------------- Postgres

/// The log of a workspace in Postgres, to read. `persist.rs` writes it.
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
             );
             CREATE TABLE IF NOT EXISTS state_missed(
                ws TEXT NOT NULL,
                seq BIGINT NOT NULL,
                PRIMARY KEY (ws, seq)
             );",
    )
}

/// Keep `data`, the state of `ws` at `version` as JSON, for the next start.
pub fn pg_put_snapshot(client: &mut postgres::Client, ws: &str, version: Seq, data: &[u8]) -> Res<()> {
    let (seq, ts) = (version as i64, crate::model::now_ms());
    client.execute("INSERT INTO state_snapshots(ws,seq,ts,data) VALUES($1,$2,$3,$4) ON CONFLICT (ws, seq) DO UPDATE SET data=EXCLUDED.data", &[&ws, &seq, &ts, &data]).map_err(e)?;
    // keep the last three
    client.execute("DELETE FROM state_snapshots WHERE ws=$1 AND seq NOT IN (SELECT seq FROM state_snapshots WHERE ws=$1 ORDER BY seq DESC LIMIT 3)", &[&ws]).map_err(e)?;
    Ok(())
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

    fn decode(r: &postgres::Row) -> Option<Event> {
        decode(r.get(0), r.get(1), r.get(2), r.get(3), r.get(4), r.get::<_, String>(5).as_str(), r.get(6))
    }

    fn rows_after(&mut self, seq: Seq, limit: usize) -> Res<Vec<(Seq, Option<Event>)>> {
        let rows = self.client.query("SELECT seq,ts,v,actor,idem,body,cause FROM state_events WHERE ws=$1 AND seq>$2 ORDER BY seq LIMIT $3", &[&self.ws, &(seq as i64), &(limit as i64)]).map_err(e)?;
        Ok(rows.iter().map(|r| (r.get::<_, i64>(0) as Seq, Self::decode(r))).collect())
    }

    fn events_before(&mut self, before: Seq, limit: usize) -> Res<Vec<Event>> {
        let before = before.min(i64::MAX as u64) as i64;
        let rows = self.client.query("SELECT seq,ts,v,actor,idem,body,cause FROM state_events WHERE ws=$1 AND seq<$2 ORDER BY seq DESC LIMIT $3", &[&self.ws, &before, &(limit as i64)]).map_err(e)?;
        Ok(rows.iter().filter_map(Self::decode).collect())
    }

    fn missed(&mut self) -> Res<BTreeSet<Seq>> {
        let rows = self.client.query("SELECT seq FROM state_missed WHERE ws=$1", &[&self.ws]).map_err(e)?;
        Ok(rows.iter().map(|r| r.get::<_, i64>(0) as Seq).collect())
    }

    fn set_missed(&mut self, missed: &BTreeSet<Seq>) -> Res<()> {
        let seqs: Vec<i64> = missed.iter().map(|s| *s as i64).collect();
        let mut tx = self.client.transaction().map_err(e)?;
        tx.execute("DELETE FROM state_missed WHERE ws=$1", &[&self.ws]).map_err(e)?;
        tx.execute("INSERT INTO state_missed(ws,seq) SELECT $1, * FROM unnest($2::bigint[])", &[&self.ws, &seqs]).map_err(e)?;
        tx.commit().map_err(e)
    }

    fn snapshot_before(&mut self, seq: i64) -> Res<Option<(Seq, Vec<u8>)>> {
        let row = self.client.query_opt("SELECT seq,data FROM state_snapshots WHERE ws=$1 AND seq<$2 ORDER BY seq DESC LIMIT 1", &[&self.ws, &seq]).map_err(e)?;
        Ok(row.map(|r| (r.get::<_, i64>(0) as Seq, r.get(1))))
    }

    fn count(&mut self) -> i64 {
        self.client.query_one("SELECT COUNT(*) FROM state_events WHERE ws=$1", &[&self.ws]).map(|r| r.get(0)).unwrap_or(0)
    }
}
