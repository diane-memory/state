//! A project that got another id. A repository is named after what other machines can see of it: its
//! remote, else its first commit, else the folder it is in (`project.rs`). A young one goes from the
//! last to the first within its first hour, with sessions at work in it, and everything State knows
//! is kept by that id. When a place is found to go by another one, its row in the log says so
//! (`Worktree::was`), and the state moves over whole: locks, tasks, decisions, who works where.

use crate::model::*;
use serde_json::{Map, Value};

impl State {
    /// From here on the project `was` is the project `now`. What State knew of `now` already stays;
    /// a lock that meets one there joins only if the lock table takes it (`LockTable::acquire`).
    pub(crate) fn rename_project(&mut self, was: &str, now: &str, ts: Ms) {
        let known = self.agents.values().any(|a| a.repo.as_deref() == Some(was)) || self.worktrees.values().any(|w| w.repo == was);
        if was == now || now.is_empty() || !known {
            return;
        }
        let claims = std::mem::take(&mut self.claims);
        // the way a snapshot takes, without the locks
        let json = serde_json::to_value(&*self).map(|v| renamed(v, was, now));
        let Some(moved) = json.and_then(serde_json::from_value::<State>).ok().and_then(|s| s.loaded(ts)) else {
            self.claims = claims;
            return;
        };
        *self = State { released: std::mem::take(&mut self.released), ..moved };
        let mut held: Vec<Claim> = claims.values().cloned().collect();
        held.sort_by_key(|c| (id_seq(&c.id), c.id.clone()));
        for mut c in held {
            c.resource = in_text(&c.resource, was, now);
            self.claims.acquire(c, ts, |a| family_key(&self.agents, a));
        }
        self.renamed.values_mut().filter(|r| *r == was).for_each(|r| *r = now.to_string());
        self.renamed.remove(now);
        self.renamed.insert(was.to_string(), now.to_string());
    }
}

/// The id where it stands in a text, but not at the end of a longer one ("my-shop~3fa2c1").
fn in_text(text: &str, was: &str, now: &str) -> String {
    let part = |c: char| c.is_alphanumeric() || "-_.~".contains(c);
    let (mut out, mut from) = (String::new(), 0);
    for (at, _) in text.match_indices(was) {
        let alone = !text[..at].ends_with(part) && !text[at + was.len()..].starts_with(|c: char| c.is_alphanumeric());
        out += &text[from..at];
        out += if alone { now } else { was };
        from = at + was.len();
    }
    out + &text[from..]
}

fn renamed(v: Value, was: &str, now: &str) -> Value {
    match v {
        Value::String(t) => in_text(&t, was, now).into(),
        Value::Array(l) => l.into_iter().map(|v| renamed(v, was, now)).collect(),
        Value::Object(m) => {
            let (moved, mut out): (Map<_, _>, Map<_, _>) = m.into_iter().map(|(k, v)| (k, renamed(v, was, now))).partition(|(k, _)| k.contains(was));
            for (k, v) in moved {
                let k = in_text(&k, was, now);
                match (out.get_mut(&k), v) {
                    (None, v) => drop(out.insert(k, v)),
                    (Some(Value::Array(there)), Value::Array(more)) => there.extend(more),
                    // who touched it, or its version in each worktree: those of both
                    (Some(Value::Object(there)), Value::Object(more)) if more.values().all(Value::is_object) => {
                        for (k, v) in more {
                            there.entry(k).or_insert(v);
                        }
                    }
                    _ => {}
                }
            }
            Value::Object(out)
        }
        v => v,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_id_is_found_where_it_stands_alone() {
        let to = |t: &str| in_text(t, "shop~3fa2c1", "web~aa11bb");
        assert_eq!(to("file:shop~3fa2c1/a.ts"), "file:web~aa11bb/a.ts");
        assert_eq!(to("k:file:shop~3fa2c1/a|shop~3fa2c1"), "k:file:web~aa11bb/a|web~aa11bb");
        assert_eq!(to("file:my-shop~3fa2c1/a.ts shop~3fa2c12"), "file:my-shop~3fa2c1/a.ts shop~3fa2c12");
    }

    /// What both had stays, and a lock that another one there keeps out does not join.
    #[test]
    fn two_projects_become_one() {
        let seen = |id: &str, repo: &str| json!({"type": "agent_seen", "agent": id, "kind": "claude", "name": id, "session": id, "cwd": format!("/{id}"), "repo": repo, "worktree": format!("/{id}"), "branch": "main"});
        let touch = |id: &str, res: &str| json!({"type": "touched", "agent": id, "resource": res, "action": "write", "worktree": format!("/{id}"), "file": {"hash": id}, "via": "hook"});
        let claim = |id: &str, by: &str, res: &str| json!({"type": "claim_acquired", "claim": {"id": id, "agent": by, "resource": res, "mode": "exclusive", "reason": "", "created": 1, "expires": 9_000_000}});
        let mut s = State::default();
        let bodies = [
            seen("a", "s~1"), seen("b", "g~2"),
            touch("a", "file:s~1/x.ts"), touch("b", "file:g~2/x.ts"),
            claim("cl-1", "b", "file:g~2/migrations/0002.sql"), claim("cl-2", "a", "file:s~1/migrations/0002_b.sql"), claim("cl-3", "a", "file:s~1/migrations/0003.sql"),
            json!({"type": "worktree_state", "wt": {"path": "/a", "repo": "g~2", "was": "s~1", "name": "a", "branch": "main", "head": "", "subject": "", "dirty": [], "updated": 5}}),
        ];
        for (i, b) in bodies.iter().enumerate() {
            s.apply(&Event { seq: i as Seq + 1, ts: 5, v: SCHEMA_VERSION, actor: "a".into(), idem: None, cause: None, body: serde_json::from_value(b.clone()).unwrap() });
        }
        assert_eq!(s.touches["file:g~2/x.ts"].len(), 2);
        assert!(s.agents.values().all(|a| a.repo.as_deref() == Some("g~2")) && s.worktrees["/a"].was.is_empty());
        let held: Vec<(&str, &str)> = s.claims.values().map(|c| (c.id.as_str(), c.resource.as_str())).collect();
        assert_eq!(held, [("cl-1", "file:g~2/migrations/0002.sql"), ("cl-3", "file:g~2/migrations/0003.sql")]);
        assert_eq!(s.renamed.iter().collect::<Vec<_>>(), [(&"s~1".to_string(), &"g~2".to_string())]);
        // (what is left of the old id is where it went)
        s.renamed.clear();
        assert!(!serde_json::to_string(&s).unwrap().contains("s~1"));
    }
}
