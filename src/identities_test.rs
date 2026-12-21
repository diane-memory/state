//! Identities, checked on State's own code.
//!
//! `verified/guarantees/identities` proves in Rattle that `reserved` is true exactly when an id's
//! ASCII letters and digits, read in lowercase, begin with `human`, `supervisor`, `thehuman` or
//! `thesupervisor`; that `edge_of` gives the name before a path's first ":/" exactly when it is a
//! machine's (not empty, no '/'); and that, for a machine's name `e`, a path starts with
//! `machine(e)` exactly when `edge_of` names `e`. These tests tie that proof to the code State
//! runs, and hold the new rules to the ones they replaced.

use crate::access_test::body;
use crate::identities::{edge_of, is_machine, machine, reserved};

const RATTLE: &str = include_str!("../verified/guarantees/identities/src/lib.rt");
const RUST: &str = include_str!("identities.rs");

#[test]
fn rattle_copy_of_the_identities_is_verbatim() {
    for name in ["reserved", "edge_of", "is_machine", "machine"] {
        assert_eq!(body(RUST, name, false), body(RATTLE, name, true), "`{name}` differs from State's");
    }
    // the crate has no other function, and State has no other copy of these
    assert_eq!(RATTLE.matches("pub fn ").count(), 4);
    assert_eq!(RUST.matches("pub fn ").count(), 4);
    let cloud = include_str!("cloud.rs");
    assert!(cloud.contains("use crate::identities::{edge_of, reserved};"));
    assert!(!cloud.contains("fn reserved(") && !cloud.contains("fn edge_of("));
    // every place that builds an edge's prefix uses `machine`
    let edge = include_str!("edge.rs");
    assert!(!edge.contains("format!(\"{edge}:\")") && !edge.contains("format!(\"{}:\", self.name)"));
    assert_eq!(edge.matches("crate::identities::machine(").count(), 4);
    assert_eq!(edge.matches("crate::push::describes(").count(), 2);
}

/// `reserved` as it was before the eighth round.
fn old_reserved(id: &str) -> bool {
    let id = id.trim().to_ascii_lowercase();
    id.starts_with("human") || id.starts_with("supervisor") || id.starts_with("the human") || id.starts_with("the supervisor")
}

/// The rule, written another way: the id's ASCII letters and digits, lowercased.
fn word_rule(id: &str) -> bool {
    let w: String = id.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_lowercase()).collect();
    ["human", "supervisor", "thehuman", "thesupervisor"].iter().any(|p| w.starts_with(p))
}

fn ids(pieces: &[&str], count: usize, mut seed: u64) -> Vec<String> {
    let mut out = Vec::new();
    for _ in 0..count {
        let mut id = String::new();
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        for k in 0..(seed % 7) {
            id.push_str(pieces[((seed >> (k * 5)) % pieces.len() as u64) as usize]);
        }
        out.push(id);
    }
    out
}

/// Every id that was reserved still is, and the rule is the proved one, on ids made of the pieces
/// that matter: the words, their parts, spaces of every kind, punctuation, invisible characters.
#[test]
fn what_was_reserved_still_is() {
    let mut pieces = vec!["human", "Human", "HUMAN", "hu", "man", "super", "visor", "supervisor", "the", "The ", "the ", " ", "-", "_", ".", "a", "x", "1", "é", "\u{200b}", "\u{feff}", "\u{ad}", "\u{301}", "ｈ"];
    let spaces: Vec<String> = (0..=0x10ffffu32).filter_map(char::from_u32).filter(|c| c.is_whitespace()).map(String::from).collect();
    pieces.extend(spaces.iter().map(|s| s.as_str()));
    for id in ids(&pieces, 200_000, 0x9e37_79b9_7f4a_7c15) {
        assert_eq!(reserved(&id), word_rule(&id), "{id:?}");
        if old_reserved(&id) {
            assert!(reserved(&id), "{id:?} was reserved");
        }
    }
    // every Unicode white space before the word, as `trim` took it off
    for s in &spaces {
        for w in ["human", "supervisor", "the human", "the supervisor", "HUMAN via laptop"] {
            assert!(old_reserved(&format!("{s}{w}")) && reserved(&format!("{s}{w}")), "{s:?}{w}");
        }
    }
}

/// No character that is not an ASCII letter or digit, before the word or inside it, makes an
/// operator's name pass for an agent's: on every Unicode character.
#[test]
fn no_character_hides_an_operator() {
    for c in (0..=0x10ffffu32).filter_map(char::from_u32).filter(|c| !c.is_ascii_alphanumeric()) {
        for id in [format!("{c}human"), format!("hu{c}man"), format!("{c}{c}supervisor"), format!("super{c}visor"), format!("the{c}human"), format!("t{c}he{c}supervisor")] {
            assert!(reserved(&id), "{id:?}");
        }
    }
    for id in ["claude-code-1234", "codex-abc", "humble", "superb", "the-hu", "theman", "h", ""] {
        assert!(!reserved(id), "{id:?}");
    }
}

/// `edge_of` as it was before the eighth round.
fn old_edge_of(cwd: &str) -> Option<&str> {
    cwd.split_once(":/").map(|(e, _)| e).filter(|e| !e.is_empty() && !e.contains('/'))
}

/// Every string of up to 7 of these pieces.
fn all_paths(max: usize) -> Vec<String> {
    let alphabet = [":", "/", "a", "b", "é", "日"];
    let mut all = vec![String::new()];
    let mut layer = vec![String::new()];
    for _ in 0..max {
        let mut next = Vec::new();
        for s in &layer {
            for c in alphabet {
                next.push(format!("{s}{c}"));
            }
        }
        all.extend(next.iter().cloned());
        layer = next;
    }
    all
}

/// The loop gives what `split_once` and `filter` gave, on every path of up to 7 pieces.
#[test]
fn edge_of_reads_as_before() {
    for p in all_paths(7) {
        assert_eq!(edge_of(&p), old_edge_of(&p), "{p:?}");
    }
}

/// For a machine's name, a path starts with `machine(e)` exactly when `edge_of` names `e`; and
/// the old prefix, "<e>:", let an edge speak for paths `edge_of` puts on another machine.
#[test]
fn machine_and_edge_of_agree() {
    let paths = all_paths(6);
    let names: Vec<&String> = paths.iter().filter(|e| e.len() <= 3).collect();
    let mut gap = 0;
    for e in &names {
        assert_eq!(is_machine(e), !e.is_empty() && !e.contains('/'), "{e:?}");
        if !is_machine(e) {
            continue;
        }
        assert_eq!(machine(e), format!("{e}:/"));
        for p in &paths {
            assert_eq!(crate::push::on(&machine(e), p), edge_of(p) == Some(e.as_str()), "{e:?} {p:?}");
            if p.starts_with(&format!("{e}:")) && edge_of(p) != Some(e.as_str()) && edge_of(p).is_some() {
                gap += 1;
            }
        }
    }
    assert!(gap > 0, "the old prefix should have let `a` speak for `a:b:/…`");
    assert_eq!(old_edge_of("a:b:/x"), Some("a:b"));
}

/// A token's name names a machine, so it can't be empty or hold a '/'.
#[test]
fn a_token_is_named_as_a_machine() {
    let tmp = std::env::temp_dir().join(format!("state-identities-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let c = crate::cloud::Cloud::open(tmp.clone()).unwrap();
    let (ws, _) = c.accounts.lock().unwrap().create_workspace("team").unwrap();
    for bad in ["", "my/laptop", "/"] {
        assert!(c.accounts.lock().unwrap().create_token(&ws, bad, "agent").is_err(), "{bad:?}");
    }
    for good in ["laptop", "a:b", "ci-2"] {
        assert!(c.accounts.lock().unwrap().create_token(&ws, good, "agent").is_ok(), "{good:?}");
    }
    let _ = std::fs::remove_dir_all(&tmp);
}
