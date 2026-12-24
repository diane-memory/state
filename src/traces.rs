//! Raw telemetry: every hook call as a row of `traces.db`, a file of its own, so that high-volume
//! activity never competes with the log. Written by one thread; what it cannot keep up with is lost.

use crate::engine::Metrics;
use crate::model::{now_ms, Ms};
use rusqlite::{params, Connection, Transaction};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc;

#[derive(Clone, Debug, serde::Serialize)]
pub struct TraceRow {
    pub ts: Ms,
    pub agent: String,
    pub hook: String,
    pub tool: String,
    pub target: String,
    pub status: String,
    pub detail: String,
    pub raw_bytes: usize,
}

/// The same call again within this long adds to its row's count.
const MERGE_WITHIN: Ms = 30_000;
const KEEP_ROWS: i64 = 200_000;
const PRUNE_EVERY: Ms = 60_000;

pub struct TraceDb {
    conn: Connection,
    /// agent -> its last call (what makes two the same), the row it is in, and when it was
    last: HashMap<String, (String, i64, Ms)>,
}

impl TraceDb {
    /// The file in `dir`. Nothing needs what is in it, so it never keeps State from starting: a
    /// damaged one is set aside for a new one, and without any the calls are kept in memory.
    pub fn open(dir: &Path, problems: &mut Vec<String>) -> rusqlite::Result<TraceDb> {
        let file = || Self::on(Connection::open(dir.join("traces.db"))?);
        let why = match file() {
            Err(err) => err.to_string(),
            db => return db,
        };
        if crate::store::damaged(&why) {
            if let (Ok(aside), Ok(db)) = (crate::store::set_aside(dir, "traces.db"), file()) {
                problems.push(format!("traces.db, the history of tool calls, was damaged ({why}) and begins anew; locks, tasks and decisions are not in it. The damaged file is kept beside it as {aside}"));
                return Ok(db);
            }
        }
        problems.push(format!("traces.db, the history of tool calls, cannot be opened ({why}), so it is not kept on disk; locks, tasks and decisions are not in it"));
        Self::on(Connection::open_in_memory()?)
    }

    fn on(conn: Connection) -> rusqlite::Result<TraceDb> {
        crate::store::tune(&conn)?;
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
        Ok(TraceDb { conn, last: HashMap::new() })
    }

    /// Write what comes until every sender is gone.
    pub fn write(mut self, metrics: &Metrics, rows: mpsc::Receiver<TraceRow>) {
        let mut pruned_at = now_ms();
        while let Ok(first) = rows.recv() {
            let batch: Vec<TraceRow> = std::iter::once(first).chain(rows.try_iter().take(999)).collect();
            let Ok(tx) = self.conn.unchecked_transaction() else { continue };
            for row in &batch {
                put(&tx, &mut self.last, metrics, row);
            }
            let _ = tx.commit();
            if now_ms() - pruned_at > PRUNE_EVERY {
                pruned_at = now_ms();
                let _ = self.conn.execute("DELETE FROM traces WHERE id < (SELECT MAX(id) FROM traces) - ?1", [KEEP_ROWS]);
            }
        }
    }
}

fn put(tx: &Transaction, last: &mut HashMap<String, (String, i64, Ms)>, metrics: &Metrics, r: &TraceRow) {
    let call = format!("{}\u{1}{}\u{1}{}\u{1}{}", r.hook, r.tool, r.target, r.status);
    if let Some((_, id, ts)) = last.get_mut(&r.agent).filter(|(c, _, ts)| *c == call && r.ts - *ts < MERGE_WITHIN) {
        let _ = tx.execute("UPDATE traces SET count=count+1, last_ts=?1 WHERE id=?2", params![r.ts, *id]);
        metrics.traces_merged.fetch_add(1, Relaxed);
        *ts = r.ts;
        return;
    }
    let added = tx.execute(
        "INSERT INTO traces(ts,last_ts,agent,hook,tool,target,status,detail,raw_bytes) VALUES(?1,?1,?2,?3,?4,?5,?6,?7,?8)",
        params![r.ts, r.agent, r.hook, r.tool, r.target, r.status, r.detail, r.raw_bytes as i64],
    );
    if added.is_ok() {
        metrics.traces_written.fetch_add(1, Relaxed);
        metrics.trace_bytes.fetch_add((r.target.len() + r.detail.len() + r.tool.len() + 48) as u64, Relaxed);
        last.insert(r.agent.clone(), (call, tx.last_insert_rowid(), r.ts));
    }
}
