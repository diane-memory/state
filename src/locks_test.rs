//! The lock overlap theorems, checked on State's own code.
//!
//! `verified/locks` proves in Rattle that, for all strings,
//!
//! 1. `patterns_overlap(a, b) ⟺ ∃ r. claim_covers(a, r) ∧ claim_covers(b, r)`
//! 2. `patterns_overlap(a, b) = patterns_overlap(b, a)`
//!
//! These tests tie that proof to the code State runs: the Rattle copy has the same bodies as
//! `model.rs`, both theorems hold on every pair of strings up to length 4 over `a`, `b`, `/`, `*`
//! (and on random longer ones), and the Rattle executable answers as the Rust code does.

use crate::model::{claim_covers, patterns_overlap};

const ALPHABET: [char; 4] = ['a', 'b', '/', '*'];

/// Every string over `ALPHABET` up to `max` characters, the empty one first.
fn all_strings(max: usize) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut layer = vec![String::new()];
    for _ in 0..max {
        let mut next = Vec::with_capacity(layer.len() * ALPHABET.len());
        for s in &layer {
            for c in ALPHABET {
                let mut t = s.clone();
                t.push(c);
                next.push(t);
            }
        }
        out.extend(next.iter().cloned());
        layer = next;
    }
    out
}

/// xorshift64*, so the test needs no new dependency and is the same on every run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    /// Up to `max` characters over `ALPHABET` and `é`, which takes two bytes in UTF-8.
    fn string(&mut self, max: usize) -> String {
        let len = (self.next() % (max as u64 + 1)) as usize;
        (0..len)
            .map(|_| match self.next() % 9 {
                0 | 1 => 'a',
                2 | 3 => 'b',
                4 | 5 => '/',
                6 | 7 => '*',
                _ => 'é',
            })
            .collect()
    }
}

/// Theorem 1 over a finite set of resources: is there one in `resources` that both claims cover?
fn some_shared(a: &str, b: &str, resources: &[String]) -> bool {
    resources.iter().any(|r| claim_covers(a, r) && claim_covers(b, r))
}

#[test]
fn edge_cases() {
    // `*` has the empty prefix, so it covers every resource and overlaps every pattern.
    assert!(claim_covers("*", ""));
    assert!(claim_covers("*", "a/b"));
    assert!(patterns_overlap("*", ""));
    assert!(patterns_overlap("*", "*"));
    assert!(patterns_overlap("a/b", "*"));
    // The empty pattern covers only the empty resource.
    assert!(claim_covers("", ""));
    assert!(!claim_covers("", "a"));
    assert!(patterns_overlap("", ""));
    assert!(!patterns_overlap("", "a"));
    // A resource that ends in `*` is just a name: only the same string or a wider pattern covers it.
    assert!(claim_covers("a*", "a*"));
    assert!(claim_covers("a**", "a*"));
    assert!(!claim_covers("a", "a*"));
    assert!(!claim_covers("a*", ""));
    // `a*` covers `a` itself, since `a` starts with `a`.
    assert!(patterns_overlap("a*", "a"));
    assert!(!patterns_overlap("a/*", "a"));
    assert!(patterns_overlap("a/*", "a/"));
    assert!(patterns_overlap("a/*", "a/b/*"));
    assert!(!patterns_overlap("a/*", "b/*"));
}

/// Both theorems on every pair of strings up to length 4. A witness, when there is one, is the
/// longer prefix or the exact string, so it is no longer than the patterns and searching the same
/// set of resources decides `∃ r` exactly.
#[test]
fn theorems_hold_exhaustively() {
    let all = all_strings(4);
    // covers[i] holds the indexes of the resources that pattern i covers, as a bitset.
    let words = all.len().div_ceil(64);
    let covers: Vec<Vec<u64>> = all
        .iter()
        .map(|p| {
            let mut bits = vec![0u64; words];
            for (j, r) in all.iter().enumerate() {
                if claim_covers(p, r) {
                    bits[j / 64] |= 1 << (j % 64);
                }
            }
            bits
        })
        .collect();
    let mut pairs = 0u64;
    for (i, a) in all.iter().enumerate() {
        for (j, b) in all.iter().enumerate() {
            let overlap = patterns_overlap(a, b);
            let shared = covers[i].iter().zip(&covers[j]).any(|(x, y)| x & y != 0);
            assert_eq!(overlap, shared, "theorem 1 fails for {a:?} and {b:?}");
            assert_eq!(overlap, patterns_overlap(b, a), "theorem 2 fails for {a:?} and {b:?}");
            pairs += 1;
        }
    }
    assert_eq!(pairs, 341 * 341);
}

/// Longer random strings, with `é` in them. `⇒` is checked with the witness from the proof, and
/// `⇐` against the witnesses' neighbours and random resources.
#[test]
fn theorems_hold_on_random_strings() {
    let mut rng = Rng(0x5eed_1234_abcd_0001);
    for _ in 0..20_000 {
        let a = rng.string(12);
        let b = rng.string(12);
        let overlap = patterns_overlap(&a, &b);
        assert_eq!(overlap, patterns_overlap(&b, &a), "theorem 2 fails for {a:?} and {b:?}");
        let pa = a.strip_suffix('*').unwrap_or(&a).to_owned();
        let pb = b.strip_suffix('*').unwrap_or(&b).to_owned();
        let mut resources = vec![a.clone(), b.clone(), pa.clone(), pb.clone()];
        for tail in ["", "x", "/", "*", "é"] {
            resources.push(format!("{pa}{tail}"));
            resources.push(format!("{pb}{tail}"));
        }
        for _ in 0..8 {
            resources.push(rng.string(14));
        }
        let shared = some_shared(&a, &b, &resources);
        if overlap {
            assert!(shared, "theorem 1 (⇒) finds no witness for {a:?} and {b:?}");
        } else {
            assert!(!shared, "theorem 1 (⇐) fails for {a:?} and {b:?}");
        }
    }
}

/// The function bodies in `verified/locks/src/lib.rt` are those of `model.rs`, character for
/// character: the proof is about the code that State runs, not a rewrite of it.
#[test]
fn rattle_copy_is_verbatim() {
    let rust = include_str!("model.rs");
    let rattle = include_str!("../verified/locks/src/lib.rt");
    for (signature, rust_open) in [
        ("pub fn claim_covers(pattern: &str, resource: &str) -> bool", " {\n"),
        ("pub fn patterns_overlap(a: &str, b: &str) -> bool", " {\n"),
    ] {
        let body = |text: &str, open: &str| -> String {
            let start = text.find(signature).unwrap_or_else(|| panic!("no `{signature}`"));
            let rest = &text[start + signature.len()..];
            let open_at = rest.find(open).unwrap_or_else(|| panic!("no body for `{signature}`"));
            let body = &rest[open_at + open.len()..];
            body[..body.find("\n}\n").expect("an end to the body")].to_owned()
        };
        // In Rattle the contract sits between the signature and the body, which opens on its own line.
        assert_eq!(body(rust, rust_open), body(rattle, "\n{\n"), "`{signature}` differs");
    }
}

/// Every pair up to length 3, then random longer ones, as `a<TAB>b` lines.
fn comparison_inputs() -> Vec<(String, String)> {
    let small = all_strings(3);
    let mut inputs: Vec<(String, String)> =
        small.iter().flat_map(|a| small.iter().map(move |b| (a.clone(), b.clone()))).collect();
    let mut rng = Rng(0x0dd_ba11_c0ff_ee00);
    for _ in 0..10_000 {
        inputs.push((rng.string(12), rng.string(12)));
    }
    inputs
}

/// Runs the Rattle executable (`bazel run //:compare` in `verified/locks` builds it) on the same
/// inputs and compares its answers with the Rust code's. Give its path in `STATE_RATTLE_LOCKS`:
///
/// `STATE_RATTLE_LOCKS=verified/locks/bazel-bin/compare cargo test rattle_agrees -- --ignored`
#[test]
#[ignore = "needs the Rattle executable; see verified/locks/README.md"]
fn rattle_agrees_with_rust() {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let program = std::env::var("STATE_RATTLE_LOCKS").expect("STATE_RATTLE_LOCKS names the Rattle executable");
    let inputs = comparison_inputs();
    let mut text = String::new();
    for (a, b) in &inputs {
        text.push_str(a);
        text.push('\t');
        text.push_str(b);
        text.push('\n');
    }
    let mut child = Command::new(&program)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("cannot run {program}: {e}"));
    let mut stdin = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || stdin.write_all(text.as_bytes()));
    let output = child.wait_with_output().unwrap();
    writer.join().unwrap().unwrap();
    assert!(output.status.success(), "{program} failed: {:?}", output.status);
    let answers = String::from_utf8(output.stdout).unwrap();
    let answers: Vec<&str> = answers.lines().collect();
    assert_eq!(answers.len(), inputs.len(), "one answer per input");
    let mut mismatches = 0;
    for ((a, b), line) in inputs.iter().zip(&answers) {
        let bit = |x: bool| if x { '1' } else { '0' };
        let rust = format!("{}{}", bit(claim_covers(a, b)), bit(patterns_overlap(a, b)));
        if rust != *line {
            mismatches += 1;
            eprintln!("{a:?} {b:?}: Rust {rust}, Rattle {line}");
        }
    }
    assert_eq!(mismatches, 0, "Rust and Rattle disagree");
    eprintln!("Rust and Rattle agree on {} inputs", inputs.len());
}

/// One number is one migration, whatever the file is called; everything else goes by its name.
/// What overlaps by name overlaps by key too, so nothing a lock kept out before gets in.
#[test]
fn a_migration_is_locked_by_its_number() {
    use crate::model::lock_key;
    let key = |r: &str| lock_key(&format!("file:shop/{r}")).trim_start_matches("file:shop/").to_string();
    for r in ["db/migrations/0004", "db/migrations/0004_cents.sql", "db/migrations/0004-b.js", "db/migrations/0004.down.sql", "db/migrations/0004_init/migration.sql", "db/migrations/0004_c*"] {
        assert_eq!(key(r), "db/migrations/0004", "{r}");
    }
    assert_eq!(key("app/migrations/versions/12_x.py"), "app/migrations/versions/12");
    assert_eq!(key("migrations/2024/0004_x.sql"), "migrations/2024/0004", "a folder per year is no migration");
    assert_eq!(key("migrations/2024-01-02-030405_posts/up.sql"), "migrations/2024-01-02-030405");
    assert_eq!(key("migrations/2024_01_02_030405_posts.php"), "migrations/2024_01_02_030405");
    // a day may have several migrations, and these are no migrations or cover many
    for r in ["migrations/2024-01-02_posts.sql", "migrations/20240102_posts.sql", "migrations/*", "migrations/00*", "migrations/0004*", "migrations/env.py", "migrations/0004x.sql", "src/0004_x.js", "migrations"] {
        assert_eq!(key(r), r);
    }
    let all = ["m/migrations/0004", "m/migrations/0004_a.sql", "m/migrations/0004_a*", "m/migrations/0004*", "m/migrations/00*", "m/migrations/*", "m/*", "m/migrations/0005_a.sql", "m/migrations/2024-01-02_a.sql", "m/x.js"];
    for a in all {
        for b in all {
            assert!(!patterns_overlap(a, b) || patterns_overlap(lock_key(a), lock_key(b)), "{a} and {b}");
        }
    }
}

/// Claimed by its number before the file has a name, a migration is released by the file's name.
#[test]
fn a_migration_is_released_by_its_number() {
    let f = crate::e2e_test::fixture("migrelease");
    let (claude, codex) = (crate::sessions::agent_id("claude", "s-claude"), crate::sessions::agent_id("codex", "s-codex"));
    let call = |method: &str, who: &str, r: &str| crate::rpc::call(&f.engine, method, &serde_json::json!({"agent": who, "resources": [r]})).unwrap();
    call("claim.acquire", &claude, "migrations/0004");
    assert_eq!(call("claim.release", &claude, "migrations/0004_cents.sql")["released"], 1);
    assert_eq!(call("claim.acquire", &codex, "migrations/0004_dates.sql")["granted"], true);
}

/// `others` lets an agent give back another agent's lock, with a reason, when its human asks for that.
/// A freeze, and any lock of the human or a supervisor, only they lift: the agent hears whom to ask.
#[test]
fn an_agent_lifts_no_lock_of_the_human() {
    let f = crate::e2e_test::fixture("liftfreeze");
    let (claude, codex) = (crate::sessions::agent_id("claude", "s-claude"), crate::sessions::agent_id("codex", "s-codex"));
    let call = |method: &str, p: serde_json::Value| crate::rpc::call(&f.engine, method, &p);
    let others = |who: &str, r: &str| call("claim.release", serde_json::json!({"agent": who, "resources": [r], "others": true, "reason": "it is in my way"}));
    call("claim.acquire", serde_json::json!({"agent": claude, "resources": ["db:orders", "db:prod"]})).unwrap();
    call("lock.freeze", serde_json::json!({"kind": "human", "resources": ["db:prod"], "reason": "release day"})).unwrap();
    call("claim.acquire", serde_json::json!({"kind": "supervisor", "resources": ["db:staging"]})).unwrap();
    let held = |r: &str| f.engine.read(|s| s.claims.values().filter(|c| c.resource == r).count());
    for (r, n) in [("db:prod", 2), ("db:staging", 1)] {
        let said = others(&codex, r);
        assert!(said.is_err() && held(r) == n, "{r}: {said:?}, held {}", held(r));
        let said = said.unwrap_err();
        assert!(said.contains("state_tell") && said.contains("human") && said.contains("wait_s"), "{said}");
    }
    // without `others` it gives back its own beside the freeze, and another agent's with a reason
    assert_eq!(call("claim.release", serde_json::json!({"agent": claude, "resources": ["db:prod"]})).unwrap()["released"], 1);
    assert_eq!(others(&codex, "db:orders").unwrap()["released"], 1);
    // whoever has the key lifts it: as the human, as a supervisor, from the dashboard
    assert_eq!(others("human", "db:prod").unwrap()["released"], 1);
    assert_eq!(call("claim.release", serde_json::json!({"by": "human", "resources": ["db:staging"]})).unwrap()["released"], 1);
    // who asks without `others` hears whose it is
    call("claim.acquire", serde_json::json!({"agent": claude, "resources": ["db:orders"]})).unwrap();
    let r = call("claim.release", serde_json::json!({"agent": codex, "resources": ["db:orders"]})).unwrap();
    assert!(r["released"] == 0 && r["held_by"].as_array().is_some_and(|h| h.len() == 1), "{r}");
}
