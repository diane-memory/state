//! Folders and ports for tests. A test's folders go when it ends, also when it fails: a run leaves nothing in /tmp.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

/// Removed when its thread ends: every test runs in a thread of its own, and what it holds (an
/// engine, a server's process) is dropped before that.
#[derive(Default)]
struct Made(Vec<PathBuf>);

impl Drop for Made {
    fn drop(&mut self) {
        for d in &self.0 {
            // (a server or git still at work in a thread may put a file into a folder being emptied)
            for _ in 0..20 {
                if std::fs::remove_dir_all(d).is_ok() || !d.exists() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }
}

/// A new empty folder of the calling test, another one with each call.
pub fn dir(name: &str) -> PathBuf {
    thread_local!(static MADE: std::cell::RefCell<Made> = Default::default());
    static N: AtomicUsize = AtomicUsize::new(0);
    let d = std::env::temp_dir().join(format!("state-{name}-{}-{}", std::process::id(), N.fetch_add(1, Relaxed)));
    std::fs::create_dir_all(&d).unwrap();
    MADE.with(|m| m.borrow_mut().0.push(d.clone()));
    d
}

/// A port for a server that is a program of its own (one in this process binds port 0 and keeps it).
/// Below those the system hands out, so that nothing else gets it before the server starts or while
/// it starts again.
#[allow(dead_code)] // (only the tests of the built binary start one)
pub fn port() -> u16 {
    static N: AtomicUsize = AtomicUsize::new(0);
    loop {
        let port = 20_000 + ((std::process::id() as usize * 20 + N.fetch_add(1, Relaxed)) % 12_000) as u16;
        // (not by binding it: a program another test starts at that moment would hold it a little longer)
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            return port;
        }
    }
}
