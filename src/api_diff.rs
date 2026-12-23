//! The change of a file's public API as agents and people read it: lines about the same thing are
//! paired, and of a type only the fields that changed are shown.

use crate::reactor::{clip, code};
use crate::words::name;
use std::collections::BTreeSet;

/// `GET /api/orders`: the method as it is, the path as a name.
fn route_name(route: &str) -> String {
    route.split_once(' ').map(|(method, path)| format!("{} {}", name(method, 20), name(path, 200))).unwrap_or_else(|| name(route, 200))
}

/// Compact human/agent-readable diff of two export surfaces: lines about the same thing are paired,
/// and of a type only the fields that changed are shown.
pub fn summarize_diff(removed: &[String], added: &[String]) -> String {
    let parts = diff_lines(removed, added);
    if parts.is_empty() { "export surface changed".into() } else { parts.join("; ") }
}

/// How many lines of a change its news names.
const MAX_LINES: usize = 6;

/// The change for whoever is asked `asks` by it: of many lines those come first, and of the rest it
/// says how many there are and what went away or changed, by name.
pub fn diff_for(removed: &[String], added: &[String], asks: &[crate::contracts::Ask]) -> String {
    let mut parts = diff_lines(removed, added);
    if parts.len() <= MAX_LINES {
        return first_lines(parts);
    }
    let names: Vec<&str> = asks.iter().flat_map(|a| &a.users).map(|u| u.trim_start_matches("impl ").trim_end_matches(['(', '{'])).collect();
    let word = |c: char| c.is_alphanumeric() || c == '_';
    parts.sort_by_key(|p| !names.iter().any(|n| if n.starts_with('/') { p.contains(n) } else { p.split(|c| !word(c)).any(|w| w == *n) }));
    let subject = crate::changes::subject;
    let unsaid = removed.iter().map(|l| subject(l)).filter(|s| !parts[..MAX_LINES].iter().any(|p| p.contains(s)));
    let unsaid: Vec<String> = unsaid.take(MAX_LINES).map(|s| code(s, 60)).collect();
    let among = if unsaid.is_empty() { String::new() } else { format!(", {} among them", unsaid.join(", ")) };
    first_lines(parts) + &among
}

pub fn first_lines(mut parts: Vec<String>) -> String {
    let more = parts.len().saturating_sub(MAX_LINES);
    if more > 0 {
        parts.truncate(MAX_LINES);
        parts.push(format!("and {more} more"));
    }
    parts.join("; ")
}

fn diff_lines(removed: &[String], added: &[String]) -> Vec<String> {
    use crate::contracts::{same_thing, shape};
    let mut parts = Vec::new();
    let mut used = BTreeSet::new();
    for r in removed {
        let Some((i, a)) = added.iter().enumerate().find(|(i, a)| !used.contains(i) && same_thing(a, r)) else {
            parts.push(format!("removed {}", code(r, 90)));
            continue;
        };
        used.insert(i);
        let fields = match (shape(r), shape(a)) {
            (Some((of, before, b)), Some((_, after, a))) if before == after => {
                let lost = b.iter().filter(|x| !a.contains(x)).map(|x| format!("lost {}", code(x, 90)));
                let gained = a.iter().filter(|x| !b.contains(x)).map(|x| format!("gained {}", code(x, 90)));
                Some((of, lost.chain(gained).collect::<Vec<_>>().join(", "))).filter(|(_, f)| !f.is_empty())
            }
            _ => None,
        };
        // `answer GET /api/orders: orders`
        if let Some(((route, was), (_, is))) = r.strip_prefix("answer ").and_then(|r| r.split_once(": ")).zip(a.split_once(": ")) {
            parts.push(format!("{} answers {} now, not {}", route_name(route), code(is, 90), code(was, 90)));
            continue;
        }
        parts.push(match fields {
            Some((of, f)) => format!("{} {}", name(of, 90), clip(&f, 100)),
            None => format!("{} is now {}", code(r, 90), code(a, 90)),
        });
    }
    parts.extend(added.iter().enumerate().filter(|(i, _)| !used.contains(i)).map(|(_, a)| match a.strip_prefix("answer ").and_then(|a| a.split_once(": ")) {
        Some((route, is)) => format!("{} answers {} now", route_name(route), code(is, 90)),
        None => format!("added {}", code(a, 90)),
    }));
    parts
}
