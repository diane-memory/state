//! Write-behind for remote logs (Postgres). The engine decides everything in memory under its
//! writer lock and hands each step to this thread; nothing waits on the network while holding the
//! lock. The thread drains whatever has queued up and writes it as one multi-row INSERT in one
//! transaction (group commit), then advances `durable`. Callers that must not acknowledge before
//! the log has it (claims, tasks, decisions, interventions) wait for `durable >= their seq`.
//!
//! Fencing: every flush checks the workspace's epoch inside the transaction. When another server
//! opened the workspace since (a deploy overlap, a misrouted request), this writer is fenced and
//! stops: the engine refuses further writes instead of forking the log.

use crate::model::{Event, Seq};
use crate::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{mpsc, Arc, Condvar};
use std::time::Duration;

enum Job {
    Batch(Vec<Event>),
    /// the state as JSON, and its version
    Snapshot(Seq, Vec<u8>),
}

pub struct Persister {
    tx: Mutex<mpsc::Sender<Job>>,
    durable: Mutex<Seq>,
    cv: Condvar,
    pub fenced: AtomicBool,
    pub queued: AtomicU64,
    pub flushes: AtomicU64,
    pub flushed_events: AtomicU64,
    pub errors: AtomicU64,
    pub last_error: Mutex<String>,
}

const MAX_GROUP: usize = 5_000;

impl Persister {
    pub fn start(url: &str, ws: &str, epoch: i64, durable: Seq) -> Result<Arc<Persister>, String> {
        let client = crate::store::pg_connect(url)?;
        let (tx, rx) = mpsc::channel::<Job>();
        let p = Arc::new(Persister {
            tx: Mutex::new(tx),
            durable: Mutex::new(durable),
            cv: Condvar::new(),
            fenced: AtomicBool::new(false),
            queued: AtomicU64::new(0),
            flushes: AtomicU64::new(0),
            flushed_events: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            last_error: Mutex::new(String::new()),
        });
        let me = p.clone();
        let db = Db { client, url: url.to_string(), ws: ws.to_string(), epoch };
        std::thread::Builder::new().name(format!("persist-{ws}")).spawn(move || me.run(db, rx)).map_err(|e| e.to_string())?;
        Ok(p)
    }

    pub fn submit(&self, events: Vec<Event>) {
        if events.is_empty() {
            return;
        }
        self.queued.fetch_add(events.len() as u64, Relaxed);
        let _ = self.tx.lock().unwrap().send(Job::Batch(events));
    }

    pub fn snapshot(&self, version: Seq, data: Vec<u8>) {
        let _ = self.tx.lock().unwrap().send(Job::Snapshot(version, data));
    }

    pub fn durable(&self) -> Seq {
        *self.durable.lock().unwrap()
    }

    /// Block until the log holds `seq` (or the timeout passes, or the writer is fenced).
    pub fn wait(&self, seq: Seq, timeout: Duration) -> bool {
        let g = self.durable.lock().unwrap();
        let (g, _) = self.cv.wait_timeout_while(g, timeout, |d| *d < seq && !self.fenced.load(Relaxed)).unwrap();
        *g >= seq
    }

    fn run(&self, mut db: Db, jobs: mpsc::Receiver<Job>) {
        let mut snapshot: Option<(Seq, Vec<u8>)> = None;
        while let Ok(first) = jobs.recv() {
            // whatever has queued up goes with it
            let mut group: Vec<Event> = Vec::new();
            let mut next = Some(first);
            while let Some(job) = next {
                match job {
                    Job::Batch(events) => group.extend(events),
                    Job::Snapshot(version, data) => snapshot = Some((version, data)),
                }
                next = if group.len() < MAX_GROUP { jobs.try_recv().ok() } else { None };
            }
            if !group.is_empty() {
                self.write(&mut db, &group);
            }
            // a snapshot waits until the log has everything it covers
            if let Some((version, data)) = snapshot.take_if(|(version, _)| self.durable() >= *version && !self.fenced.load(Relaxed)) {
                let _ = crate::store::pg_put_snapshot(&mut db.client, &db.ws, version, &data);
            }
        }
    }

    /// Write a group, however long it takes; only another server that took the workspace ends it.
    fn write(&self, db: &mut Db, group: &[Event]) {
        let mut backoff = 100u64;
        while !self.fenced.load(Relaxed) {
            match db.append(group) {
                Ok(true) => {
                    let (n, top) = (group.len() as u64, group.last().map(|e| e.seq).unwrap_or(0));
                    self.flushes.fetch_add(1, Relaxed);
                    self.flushed_events.fetch_add(n, Relaxed);
                    self.queued.fetch_sub(n, Relaxed);
                    let mut durable = self.durable.lock().unwrap();
                    *durable = (*durable).max(top);
                    self.cv.notify_all();
                    return;
                }
                Ok(false) => {
                    eprintln!("state: workspace {} was opened by another server; this writer stops", db.ws);
                    self.fenced.store(true, Relaxed);
                    self.cv.notify_all();
                }
                Err(e) => {
                    self.errors.fetch_add(1, Relaxed);
                    eprintln!("state: writing {} event(s) of {} failed, retrying: {e}", group.len(), db.ws);
                    *self.last_error.lock().unwrap() = e;
                    std::thread::sleep(Duration::from_millis(backoff));
                    backoff = (backoff * 2).min(5_000);
                    db.reconnect_if_closed();
                }
            }
        }
    }
}

/// The writer's own connection, and what it writes for.
struct Db {
    client: postgres::Client,
    url: String,
    ws: String,
    epoch: i64,
}

impl Db {
    fn reconnect_if_closed(&mut self) {
        if self.client.is_closed() {
            if let Ok(client) = crate::store::pg_connect(&self.url) {
                self.client = client;
            }
        }
    }

    /// One transaction: check the epoch, insert the whole group with a single statement.
    /// Ok(false) means this writer is fenced.
    fn append(&mut self, group: &[Event]) -> Result<bool, String> {
        let text = |e: postgres::Error| e.to_string();
        let ws = &self.ws;
        let mut tx = self.client.transaction().map_err(text)?;
        let current: i64 = tx.query_opt("SELECT epoch FROM state_ws WHERE ws=$1 FOR UPDATE", &[ws]).map_err(text)?.map(|r| r.get(0)).unwrap_or(self.epoch);
        if current != self.epoch {
            return Ok(false);
        }
        let seqs: Vec<i64> = group.iter().map(|e| e.seq as i64).collect();
        let tss: Vec<i64> = group.iter().map(|e| e.ts).collect();
        let vs: Vec<i32> = group.iter().map(|e| e.v as i32).collect();
        // Postgres text cannot hold NUL: one such byte would fail every retry of the whole group
        let clean = |s: &str| s.replace('\0', "");
        let actors: Vec<String> = group.iter().map(|e| clean(&e.actor)).collect();
        let kinds: Vec<&str> = group.iter().map(|e| e.body.kind()).collect();
        let idems: Vec<Option<String>> = group.iter().map(|e| e.idem.as_deref().map(clean)).collect();
        let causes: Vec<Option<i64>> = group.iter().map(|e| e.cause.map(|c| c as i64)).collect();
        let bodies: Vec<String> = group.iter().map(crate::store::body_json).collect();
        tx.execute(
            "INSERT INTO state_events(ws,seq,ts,v,actor,kind,idem,cause,body)
             SELECT $1, * FROM unnest($2::bigint[], $3::bigint[], $4::int[], $5::text[], $6::text[], $7::text[], $8::bigint[], $9::text[])
             ON CONFLICT DO NOTHING",
            &[ws, &seqs, &tss, &vs, &actors, &kinds, &idems, &causes, &bodies],
        )
        .map_err(text)?;
        tx.commit().map_err(text)?;
        Ok(true)
    }
}

/// Claim the workspace for this process: bump and return its epoch.
pub fn acquire_epoch(url: &str, ws: &str) -> Result<i64, String> {
    let mut c = crate::store::pg_connect(url)?;
    crate::store::pg_create(&mut c, "CREATE TABLE IF NOT EXISTS state_ws(ws TEXT PRIMARY KEY, epoch BIGINT NOT NULL)")?;
    let row = c
        .query_one("INSERT INTO state_ws(ws, epoch) VALUES($1, 1) ON CONFLICT (ws) DO UPDATE SET epoch = state_ws.epoch + 1 RETURNING epoch", &[&ws])
        .map_err(|e| e.to_string())?;
    Ok(row.get(0))
}
