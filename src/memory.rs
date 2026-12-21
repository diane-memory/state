//! Shared memory, after Diane's core: short notes with provenance, anchored to the resources they
//! describe. Duplicates merge into confirmations instead of piling up; notes go stale when the
//! contract of an anchored resource changes, and invalid when the decision they derive from is
//! superseded. Search is BM25 over title/keywords/body with status, importance and recency priors.

use crate::model::{Memory, Ms};
use std::collections::{HashMap, HashSet};

const STOP: &[&str] = &[
    "the", "a", "an", "and", "or", "of", "to", "in", "on", "for", "is", "are", "be", "it", "this", "that", "with", "as", "by",
    "at", "from", "we", "use", "uses", "now", "и", "в", "на", "не", "что", "с", "по", "для", "это", "как", "из", "к", "а",
];

pub fn tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for ch in text.chars() {
        if ch.is_alphanumeric() {
            // split camelCase: tenantId -> tenant id
            if ch.is_uppercase() && prev_lower && !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            prev_lower = ch.is_lowercase();
            cur.extend(ch.to_lowercase());
        } else {
            prev_lower = false;
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out.into_iter().filter(|t| t.chars().count() > 1 && !STOP.contains(&t.as_str())).map(stem).collect()
}

/// Very light stemming (en/ru endings) so "sessions"/"session", "токены"/"токен" meet.
fn stem(t: String) -> String {
    let n = t.chars().count();
    if n <= 4 {
        return t;
    }
    for suf in ["ing", "ed", "es", "s", "ами", "ями", "ов", "ев", "ах", "ях", "ы", "и", "а", "я", "е", "у", "ом"] {
        if t.ends_with(suf) && n - suf.chars().count() >= 4 {
            return t[..t.len() - suf.len()].to_string();
        }
    }
    t
}

pub fn fingerprint(title: &str, body: &str) -> String {
    let mut t = tokens(&format!("{title} {body}"));
    t.sort();
    t.dedup();
    crate::index::hash_hex(t.join(" ").as_bytes())
}

fn token_set(m_title: &str, m_body: &str) -> HashSet<String> {
    tokens(&format!("{m_title} {m_body}")).into_iter().collect()
}

/// Token sets of stored notes, cached by fingerprint (notes are immutable in text once stored).
fn cached_set(m: &Memory) -> std::sync::Arc<HashSet<String>> {
    use crate::sync::Mutex;
    use std::sync::{Arc, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<String, Arc<HashSet<String>>>>> = OnceLock::new();
    let c = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(v) = c.lock().unwrap().get(&m.fingerprint) {
        return v.clone();
    }
    let v = Arc::new(token_set(&m.title, &m.body));
    let mut g = c.lock().unwrap();
    if g.len() > 50_000 {
        g.clear();
    }
    g.insert(m.fingerprint.clone(), v.clone());
    v
}

pub fn jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count() as f64;
    inter / (a.len() + b.len()) as f64 * 2.0 // Dice coefficient: friendlier to short notes
}

/// An existing active note that says the same thing, if any.
pub fn find_duplicate<'a>(memories: impl Iterator<Item = &'a Memory>, title: &str, body: &str) -> Option<(&'a Memory, f64)> {
    let fp = fingerprint(title, body);
    let mine = token_set(title, body);
    let mut best: Option<(&Memory, f64)> = None;
    for m in memories {
        if m.status == "invalid" {
            continue;
        }
        if m.fingerprint == fp {
            return Some((m, 1.0));
        }
        let theirs = cached_set(m);
        let theirs: &HashSet<String> = &theirs;
        // numbers, versions and numbered identifiers carry the fact: if they differ, so do the notes
        let salient = |set: &HashSet<String>| -> std::collections::BTreeSet<String> { set.iter().filter(|t| t.chars().any(|c| c.is_ascii_digit())).cloned().collect() };
        if salient(&mine) != salient(theirs) {
            continue;
        }
        let s = jaccard(&mine, theirs);
        let title_s = jaccard(&tokens(title).into_iter().collect(), &tokens(&m.title).into_iter().collect());
        let score = s.max(if title_s > 0.9 { s.max(0.8) } else { 0.0 });
        if score >= 0.85 && best.map(|b| score > b.1).unwrap_or(true) {
            best = Some((m, score));
        }
    }
    best
}

/// Search tokens of a note (title and keywords weighted twice), cached by content.
fn doc_tokens(m: &Memory) -> std::sync::Arc<Vec<String>> {
    use crate::sync::Mutex;
    use std::sync::{Arc, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<String, Arc<Vec<String>>>>> = OnceLock::new();
    let key = format!("{}|{}|{}", m.fingerprint, m.keywords.join(","), m.anchors.iter().map(|a| a.resource.as_str()).collect::<Vec<_>>().join(","));
    let c = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(v) = c.lock().unwrap().get(&key) {
        return v.clone();
    }
    let mut d = tokens(&m.title);
    d.extend(tokens(&m.title));
    for k in &m.keywords {
        d.extend(tokens(k));
        d.extend(tokens(k));
    }
    d.extend(tokens(&m.body));
    for a in &m.anchors {
        d.extend(tokens(&a.resource));
    }
    let v = Arc::new(d);
    let mut g = c.lock().unwrap();
    if g.len() > 50_000 {
        g.clear();
    }
    g.insert(key, v.clone());
    v
}

pub struct Hit<'a> {
    pub memory: &'a Memory,
    pub score: f64,
}

pub fn search<'a>(memories: &'a [&'a Memory], query: &str, limit: usize, now: Ms) -> Vec<Hit<'a>> {
    let q: Vec<String> = {
        let mut q = tokens(query);
        q.sort();
        q.dedup();
        q
    };
    let docs: Vec<std::sync::Arc<Vec<String>>> = memories.iter().map(|m| doc_tokens(m)).collect();
    let n = docs.len().max(1) as f64;
    let avg = docs.iter().map(|d| d.len()).sum::<usize>() as f64 / n;
    let mut df: HashMap<&str, usize> = HashMap::new();
    for d in &docs {
        let set: HashSet<&str> = d.iter().map(|s| s.as_str()).collect();
        for t in set {
            *df.entry(t).or_default() += 1;
        }
    }
    let (k1, b) = (1.2, 0.75);
    let mut hits: Vec<Hit> = memories
        .iter()
        .zip(docs.iter())
        .filter_map(|(m, d)| {
            let d: &Vec<String> = d;
            let mut tf: HashMap<&str, usize> = HashMap::new();
            for t in d {
                *tf.entry(t.as_str()).or_default() += 1;
            }
            let mut s = 0.0;
            for t in &q {
                let f = *tf.get(t.as_str()).unwrap_or(&0) as f64;
                if f == 0.0 {
                    continue;
                }
                let dfi = *df.get(t.as_str()).unwrap_or(&0) as f64;
                let idf = ((n - dfi + 0.5) / (dfi + 0.5) + 1.0).ln();
                s += idf * f * (k1 + 1.0) / (f + k1 * (1.0 - b + b * d.len() as f64 / avg.max(1.0)));
            }
            if q.is_empty() {
                s = 1.0;
            }
            if s <= 0.0 {
                return None;
            }
            Some(Hit { memory: m, score: s * prior(m, now) })
        })
        .collect();
    hits.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
    hits.truncate(limit);
    hits
}

/// Relevance prior: importance, confirmations, freshness; stale notes sink, invalid ones nearly vanish.
pub fn prior(m: &Memory, now: Ms) -> f64 {
    let status = match m.status.as_str() {
        "active" => 1.0,
        "stale" => 0.55,
        "invalid" => 0.1,
        _ => 0.03,
    };
    let imp = 0.7 + 0.15 * m.importance.min(5) as f64;
    let conf = 1.0 + (m.confirmations as f64).ln_1p() * 0.25;
    let age_days = ((now - m.updated).max(0) as f64) / 86_400_000.0;
    let fresh = 1.0 / (1.0 + age_days / 60.0);
    status * imp * conf * (0.6 + 0.4 * fresh)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem(id: &str, title: &str, body: &str) -> Memory {
        Memory {
            id: id.into(),
            title: title.into(),
            body: body.into(),
            keywords: vec![],
            kind: "fact".into(),
            anchors: vec![],
            derived_from: vec![],
            status: "active".into(),
            status_reason: None,
            provenance: vec![],
            confirmations: 0,
            importance: 3,
            created: 0,
            updated: 0,
            fingerprint: fingerprint(title, body),
        }
    }

    #[test]
    fn dedup_and_search() {
        let a = mem("m1", "Login API takes email and password", "POST /api/auth/login accepts {email, password} and returns a session cookie.");
        let b = mem("m2", "Sessions are JWT", "Sessions are JWT in an httpOnly cookie, TTL 1h.");
        let all = vec![a.clone(), b.clone()];
        let dup = find_duplicate(all.iter(), "Login API takes email and password", "POST /api/auth/login accepts {email, password}, returns a session cookie");
        assert_eq!(dup.map(|d| d.0.id.clone()), Some("m1".into()));
        assert!(find_duplicate(all.iter(), "Use Postgres", "The database is Postgres 16").is_none());
        let refs: Vec<&Memory> = all.iter().collect();
        let hits = search(&refs, "how does login work, what does the auth api accept", 5, 0);
        assert_eq!(hits[0].memory.id, "m1");
        assert_eq!(tokens("tenantId"), vec!["tenant", "id"]);
    }
}

