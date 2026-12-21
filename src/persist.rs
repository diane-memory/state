//! Write-behind for remote logs (Postgres). The engine decides everything in memory under its
//! writer lock and hands each step to this thread; nothing waits on the network while holding the
//! lock. The thread drains whatever has queued up and writes it as one multi-row INSERT in one
//! transaction (group commit), then advances `durable`. Callers that must not acknowledge before
//! the log has it (claims, tasks, decisions, interventions) wait for `durable >= their seq`.
//!
//! Fencing: every flush checks the workspace's epoch inside the transaction. When another server
//! opened the workspace since (a deploy overlap, a misrouted request), this writer is fenced and
//! stops: the engine refuses further writes instead of forking the log.

use crate::model::{Event, Seq, State};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use crate::sync::Mutex;
use std::sync::{mpsc, Arc, Condvar};
use std::time::Duration;

enum Job {
    Batch(Vec<Event>),
    Snapshot(Box<State>),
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
        let mut client = crate::store::pg_connect(url)?;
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
        let ws = ws.to_string();
        std::thread::Builder::new()
            .name(format!("persist-{ws}"))
            .spawn(move || me.run(&mut client, &ws, epoch, rx))
            .map_err(|e| e.to_string())?;
        Ok(p)
    }

    pub fn submit(&self, events: Vec<Event>) {
        if events.is_empty() {
            return;
        }
        self.queued.fetch_add(events.len() as u64, Relaxed);
        let _ = self.tx.lock().unwrap().send(Job::Batch(events));
    }

    pub fn snapshot(&self, state: State) {
        let _ = self.tx.lock().unwrap().send(Job::Snapshot(Box::new(state)));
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

    fn run(&self, client: &mut postgres::Client, ws: &str, epoch: i64, rx: mpsc::Receiver<Job>) {
        let mut pending_snapshot: Option<Box<State>> = None;
        while let Ok(first) = rx.recv() {
            let mut batch: Vec<Event> = Vec::new();
            let mut take = |job: Job, batch: &mut Vec<Event>, snap: &mut Option<Box<State>>| match job {
                Job::Batch(evs) => batch.extend(evs),
                Job::Snapshot(s) => *snap = Some(s),
            };
            take(first, &mut batch, &mut pending_snapshot);
            while batch.len() < MAX_GROUP {
                match rx.try_recv() {
                    Ok(j) => take(j, &mut batch, &mut pending_snapshot),
                    Err(_) => break,
                }
            }
            if !batch.is_empty() {
                let mut backoff = 100u64;
                loop {
                    if self.fenced.load(Relaxed) {
                        break;
                    }
                    match flush(client, ws, epoch, &batch) {
                        Ok(true) => {
                            let top = batch.last().map(|e| e.seq).unwrap_or(0);
                            self.flushes.fetch_add(1, Relaxed);
                            self.flushed_events.fetch_add(batch.len() as u64, Relaxed);
                            self.queued.fetch_sub(batch.len() as u64, Relaxed);
                            let mut d = self.durable.lock().unwrap();
                            *d = (*d).max(top);
                            self.cv.notify_all();
                            break;
                        }
                        Ok(false) => {
                            eprintln!("state: workspace {ws} was opened by another server; this writer stops");
                            self.fenced.store(true, Relaxed);
                            self.cv.notify_all();
                            break;
                        }
                        Err(e) => {
                            self.errors.fetch_add(1, Relaxed);
                            *self.last_error.lock().unwrap() = e.clone();
                            eprintln!("state: writing {} event(s) of {ws} failed, retrying: {e}", batch.len());
                            std::thread::sleep(Duration::from_millis(backoff));
                            backoff = (backoff * 2).min(5_000);
                            // the connection may be dead: reconnect lazily
                            if client.is_closed() {
                                if let Ok(url) = std::env::var("DATABASE_URL") {
                                    if let Ok(c) = crate::store::pg_connect(&url) {
                                        *client = c;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            // snapshots are written off the writer lock, once the log has everything they cover
            if let Some(s) = pending_snapshot.take() {
                if self.durable() >= s.version && !self.fenced.load(Relaxed) {
                    if let Ok(data) = serde_json::to_vec(&*s) {
                        let (v, ts) = (s.version as i64, crate::model::now_ms());
                        let _ = client.execute(
                            "INSERT INTO state_snapshots(ws,seq,ts,data) VALUES($1,$2,$3,$4) ON CONFLICT (ws, seq) DO UPDATE SET data=EXCLUDED.data",
                            &[&ws, &v, &ts, &data],
                        );
                        let _ = client.execute("DELETE FROM state_snapshots WHERE ws=$1 AND seq NOT IN (SELECT seq FROM state_snapshots WHERE ws=$1 ORDER BY seq DESC LIMIT 3)", &[&ws]);
                    }
                } else {
                    pending_snapshot = Some(s);
                }
            }
        }
    }
}

/// One transaction: check the epoch, insert the whole group with a single statement.
/// Ok(false) means this writer is fenced.
fn flush(client: &mut postgres::Client, ws: &str, epoch: i64, batch: &[Event]) -> Result<bool, String> {
    let mut tx = client.transaction().map_err(|e| e.to_string())?;
    let current: i64 = tx.query_opt("SELECT epoch FROM state_ws WHERE ws=$1 FOR UPDATE", &[&ws]).map_err(|e| e.to_string())?.map(|r| r.get(0)).unwrap_or(epoch);
    if current != epoch {
        return Ok(false);
    }
    let seqs: Vec<i64> = batch.iter().map(|e| e.seq as i64).collect();
    let tss: Vec<i64> = batch.iter().map(|e| e.ts).collect();
    let vs: Vec<i32> = batch.iter().map(|e| e.v as i32).collect();
    // Postgres text cannot hold NUL: one such byte would fail every retry of the whole group
    let clean = |s: &str| if s.contains('\0') { s.replace('\0', "") } else { s.to_string() };
    let actors: Vec<String> = batch.iter().map(|e| clean(&e.actor)).collect();
    let kinds: Vec<&str> = batch.iter().map(|e| e.body.kind()).collect();
    let idems: Vec<Option<String>> = batch.iter().map(|e| e.idem.as_deref().map(clean)).collect();
    let causes: Vec<Option<i64>> = batch.iter().map(|e| e.cause.map(|c| c as i64)).collect();
    let bodies: Vec<String> = batch.iter().map(|e| serde_json::to_string(&e.body).unwrap_or_default()).collect();
    tx.execute(
        "INSERT INTO state_events(ws,seq,ts,v,actor,kind,idem,cause,body)
         SELECT $1, * FROM unnest($2::bigint[], $3::bigint[], $4::int[], $5::text[], $6::text[], $7::text[], $8::bigint[], $9::text[])
         ON CONFLICT DO NOTHING",
        &[&ws, &seqs, &tss, &vs, &actors, &kinds, &idems, &causes, &bodies],
    )
    .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(true)
}

/// Claim the workspace for this process: bump and return its epoch.
pub fn acquire_epoch(url: &str, ws: &str) -> Result<i64, String> {
    let mut c = crate::store::pg_connect(url)?;
    c.batch_execute("CREATE TABLE IF NOT EXISTS state_ws(ws TEXT PRIMARY KEY, epoch BIGINT NOT NULL)").map_err(|e| e.to_string())?;
    let row = c
        .query_one("INSERT INTO state_ws(ws, epoch) VALUES($1, 1) ON CONFLICT (ws) DO UPDATE SET epoch = state_ws.epoch + 1 RETURNING epoch", &[&ws])
        .map_err(|e| e.to_string())?;
    Ok(row.get(0))
}
