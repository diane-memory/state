//! The edge against a cloud that answers slowly, wrongly or not at all: a stub server on a local
//! port, or State's own cloud (`cloud::router`) in this process.

use crate::edge::Follower;
use crate::engine::Engine;
use crate::model::Body;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("state-edge-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A server that answers each POST with what `answer` makes of its path and body.
fn stub(answer: impl Fn(&str, Value) -> (u16, String) + Send + Sync + 'static) -> String {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let answer = Arc::new(answer);
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            let answer = answer.clone();
            std::thread::spawn(move || {
                let (mut r, mut c) = (BufReader::new(c.try_clone().unwrap()), c);
                let (mut first, mut len) = (String::new(), 0);
                r.read_line(&mut first).unwrap();
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                    if let Some(n) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = n.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; len];
                r.read_exact(&mut body).unwrap();
                let (code, text) = answer(first.split(' ').nth(1).unwrap_or(""), serde_json::from_slice(&body).unwrap_or_default());
                let _ = write!(c, "HTTP/1.1 {code} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}", text.len());
            });
        }
    });
    url
}

fn until(what: &str, ok: impl Fn() -> bool) {
    let t = Instant::now();
    while !ok() {
        assert!(t.elapsed() < Duration::from_secs(20), "waited too long for: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn step(n: usize) -> Vec<Body> {
    vec![Body::AgentState { agent: format!("a{n}"), status: "idle".into() }]
}

/// The seqs of a push.
fn seqs(push: &Value) -> Vec<u64> {
    push["batches"].as_array().unwrap().iter().map(|b| b["seq"].as_u64().unwrap()).collect()
}

#[test]
fn unsent_work_waits_when_the_cloud_says_retry() {
    // what servers answered before 503 did (400), and what they answer now
    let answers = Mutex::new(vec![
        (503, json!({"ok": false, "error": "storage did not confirm in time; retry", "code": "unavailable"})),
        (400, json!({"ok": false, "error": "storage did not confirm in time; retry", "code": "unavailable"})),
        (400, json!({"ok": false, "error": "database is locked", "code": "bad_param"})),
        (400, json!({"ok": false, "error": "this workspace is now served by another server", "code": "unavailable"})),
    ]);
    let got = Arc::new(Mutex::new(Vec::new()));
    let g2 = got.clone();
    let url = stub(move |_, body| match answers.lock().unwrap().pop() {
        Some((code, v)) => (code, v.to_string()),
        None => {
            g2.lock().unwrap().extend(seqs(&body));
            (200, json!({"ok": true, "result": {}}).to_string())
        }
    });
    let f = Follower::new(&url, "t", "laptop");
    (0..100).for_each(|n| f.enqueue("a", None, step(n)));
    let (f2, e) = (f.clone(), Engine::open_edge(&tmp("retry"), "laptop").unwrap());
    std::thread::spawn(move || f2.uplink(e));
    until("the queue to empty", || f.queued() == 0);
    assert_eq!(got.lock().unwrap().len(), 100);
    assert_eq!(f.dropped.load(std::sync::atomic::Ordering::Relaxed), 0);
}

#[test]
fn a_step_the_cloud_cannot_read_goes_alone() {
    let got = Arc::new(Mutex::new(Vec::new()));
    let g2 = got.clone();
    let url = stub(move |_, body| {
        if body.to_string().contains("\"a42\"") {
            return (400, json!({"ok": false, "error": "bad batches: unknown variant", "code": "bad_param"}).to_string());
        }
        g2.lock().unwrap().extend(seqs(&body));
        (200, json!({"ok": true, "result": {}}).to_string())
    });
    let f = Follower::new(&url, "t", "laptop");
    (0..100).for_each(|n| f.enqueue("a", None, step(n)));
    let (f2, e) = (f.clone(), Engine::open_edge(&tmp("alone"), "laptop").unwrap());
    std::thread::spawn(move || f2.uplink(e));
    until("the queue to empty", || f.queued() == 0);
    let got = got.lock().unwrap();
    assert_eq!((got.len(), f.dropped.load(std::sync::atomic::Ordering::Relaxed)), (99, 1));
    assert!(got.windows(2).all(|w| w[0] < w[1]), "in order");
}
