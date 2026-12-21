//! Shared memory, after Diane's core: short notes with provenance, anchored to the resources they
//! describe. Duplicates merge into confirmations instead of piling up; notes go stale when the
//! contract of an anchored resource changes, and invalid when the decision they derive from is
//! superseded. Search is BM25 over title/keywords/body with status, importance and recency priors.

use crate::model::{Decision, Memory, Ms};
use std::collections::HashMap;

const STOP: &[&str] = &[
    "the", "a", "an", "and", "or", "of", "to", "in", "on", "for", "is", "are", "be", "it", "this", "that", "with", "as", "by",
    "at", "from", "i", "we", "use", "uses", "now", "и", "в", "на", "не", "что", "с", "по", "для", "это", "как", "из", "к", "а",
];

/// Inside a word: "don't" and "6.5" are one word each, not two.
fn joins(chars: &[char], i: usize) -> bool {
    let both = |f: fn(&char) -> bool| i > 0 && f(&chars[i - 1]) && chars.get(i + 1).is_some_and(f);
    match chars[i] {
        '\'' | '’' => both(|c| c.is_alphanumeric()),
        '.' => both(|c| c.is_ascii_digit()),
        _ => false,
    }
}

pub fn tokens(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out: Vec<String> = Vec::new();
    for word in (0..chars.len()).collect::<Vec<_>>().chunk_by(|a, b| [a, b].iter().all(|i| chars[**i].is_alphanumeric() || joins(&chars, **i))) {
        let word: Vec<char> = word.iter().map(|i| chars[*i]).filter(|c| c.is_alphanumeric() || *c == '.').collect();
        // split camelCase: tenantId -> tenant id; but pH, kB and iOS are words
        let hump = |a: &char, b: &char| word.len() > 3 && a.is_lowercase() && b.is_uppercase();
        out.extend(word.chunk_by(|a, b| !hump(a, b)).map(|w| w.iter().flat_map(|c| c.to_lowercase()).collect()));
    }
    out.into_iter().filter(|t| t.starts_with(char::is_alphanumeric) && !STOP.contains(&t.as_str())).map(stem).collect()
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

/// A text as the sequence of what it says: its words in their order, with every single letter,
/// digit, sign and operator, and without case, punctuation and articles. One word more or in
/// another place can turn a statement round ("A beats B", "never", "+6"), so any of it counts.
fn said(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out: Vec<String> = Vec::new();
    let mut in_word = false;
    for (i, ch) in chars.iter().enumerate() {
        let was_word = in_word;
        let next = chars.get(i + 1);
        let word_follows = next.is_some_and(|c| c.is_alphanumeric());
        // (".5" is a number too)
        in_word = ch.is_alphanumeric() || joins(&chars, i) || (*ch == '.' && !was_word && next.is_some_and(|c| c.is_ascii_digit()));
        if in_word {
            if !was_word {
                // a lone capital A is a name, not an article
                out.push(if *ch == 'A' && !word_follows { "'".into() } else { String::new() });
            }
            if *ch == '.' || ch.is_alphanumeric() {
                out.last_mut().unwrap().extend(ch.to_lowercase());
            }
        } else if matches!(ch, '-' | '−' | '!') {
            // a minus or a "not" ("-$5", "!(a)", "!="); not a hyphen, a dash or the end of a sentence
            let before_something = next.is_some_and(|c| !c.is_whitespace() && c != ch);
            if !was_word && before_something || *ch == '!' && next == Some(&'=') {
                out.push(ch.to_string());
            }
        } else if !ch.is_whitespace() && !".,;:'\"`’‘“”«»()[]{}–—…*_\\|".contains(*ch) {
            out.push(ch.to_string());
        }
    }
    out.retain(|w| !["the", "a", "an", "and", "is", "are"].contains(&w.as_str()));
    out
}

/// Do two texts say the same, word for word?
pub fn same(a: &str, b: &str) -> bool {
    said(a) == said(b)
}

pub fn fingerprint(title: &str, body: &str) -> String {
    crate::index::hash_hex(format!("{}\n{}", said(title).join(" "), said(body).join(" ")).as_bytes())
}

/// The note that already says this, if any: the same title, and a body that is the same or empty.
/// Two notes that only look alike stay two notes: a duplicate costs a line, while a merged
/// opposite is a fact lost and its author counted as agreeing with the reverse.
pub fn find_duplicate<'a>(mut memories: impl Iterator<Item = &'a Memory>, title: &str, body: &str) -> Option<&'a Memory> {
    let (t, b) = (said(title), said(body));
    memories.find(|m| said(&m.title) == t && (b.is_empty() || said(&m.body) == b))
}

/// Search tokens of a note (title and keywords weighted twice), cached by content.
fn doc_tokens(m: &Memory) -> std::sync::Arc<Vec<String>> {
    use crate::sync::Mutex;
    use std::sync::{Arc, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<String, Arc<Vec<String>>>>> = OnceLock::new();
    // (a fingerprint made by an older version may stand for two texts that differ in one letter)
    let key = format!("{}|{}|{}|{}", m.fingerprint, m.title, m.keywords.join(","), m.anchors.iter().map(|a| a.resource.as_str()).collect::<Vec<_>>().join(","));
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

/// How well each text answers the query (BM25), for those that do. A text that shares only the
/// query's common words with it, next to one that says it all, is only counted.
fn rank(docs: &[&Vec<String>], query: &str) -> (Vec<(usize, f64)>, usize) {
    let q: std::collections::BTreeSet<String> = tokens(query).into_iter().collect();
    let n = docs.len().max(1) as f64;
    let avg = docs.iter().map(|d| d.len()).sum::<usize>() as f64 / n;
    let count = |d: &Vec<String>, t: &String| d.iter().filter(|x| *x == t).count() as f64;
    let mut scores = vec![0.0; docs.len()];
    for t in &q {
        let tf: Vec<f64> = docs.iter().map(|d| count(d, t)).collect();
        let df = tf.iter().filter(|f| **f > 0.0).count() as f64;
        let idf = ((n - df + 0.5) / (df + 0.5) + 1.0).ln();
        let (k1, b) = (1.2, 0.75);
        for (i, f) in tf.into_iter().enumerate() {
            scores[i] += idf * f * (k1 + 1.0) / (f + k1 * (1.0 - b + b * docs[i].len() as f64 / avg.max(1.0)));
        }
    }
    let best = scores.iter().cloned().fold(0.0, f64::max);
    let (good, weak): (Vec<_>, Vec<_>) = scores.into_iter().enumerate().filter(|(_, s)| *s > 0.0).partition(|(_, s)| *s >= best * 0.2);
    (good, weak.len())
}

/// Everything, when that is what was asked for. (A query of words too common to look for finds
/// nothing instead.)
fn everything(query: &str) -> bool {
    matches!(query.trim(), "" | "*")
}

/// The best notes for a query, or the latest without one, and how many more there are.
pub fn search<'a>(memories: &[&'a Memory], query: &str, limit: usize, now: Ms) -> (Vec<Hit<'a>>, usize) {
    let (mut hits, weak): (Vec<Hit>, usize) = if everything(query) {
        let mut all: Vec<Hit> = memories.iter().map(|m| Hit { memory: m, score: 1.0 }).collect();
        all.sort_by_key(|h| std::cmp::Reverse(h.memory.created));
        (all, 0)
    } else {
        let docs: Vec<_> = memories.iter().map(|m| doc_tokens(m)).collect();
        let (good, weak) = rank(&docs.iter().map(|d| &**d).collect::<Vec<_>>(), query);
        let mut hits: Vec<Hit> = good.into_iter().map(|(i, s)| Hit { memory: memories[i], score: s * prior(memories[i], now) }).collect();
        hits.sort_by(|a, b| b.score.total_cmp(&a.score));
        (hits, weak)
    };
    let more = hits.len().saturating_sub(limit) + weak;
    hits.truncate(limit);
    (hits, more)
}

/// The same for decisions; of two that answer equally well, the newer first.
pub fn search_decisions<'a>(decisions: &[&'a Decision], query: &str, limit: usize) -> (Vec<&'a Decision>, usize) {
    let mut ds = decisions.to_vec();
    ds.sort_by_key(|d| std::cmp::Reverse(d.created));
    let mut weak = 0;
    if !everything(query) {
        let doc = |d: &Decision| tokens(&format!("{0} {0} {1} {2} {3} {4}", d.title, d.topic.as_deref().unwrap_or(""), d.choice.as_deref().unwrap_or(""), d.rationale, d.scope.join(" ")));
        let docs: Vec<Vec<String>> = ds.iter().map(|d| doc(d)).collect();
        let (mut hits, others) = rank(&docs.iter().collect::<Vec<_>>(), query);
        weak = others;
        hits.sort_by(|a, b| b.1.total_cmp(&a.1));
        ds = hits.into_iter().map(|(i, _)| ds[i]).collect();
    }
    let more = ds.len().saturating_sub(limit) + weak;
    ds.truncate(limit);
    (ds, more)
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
        let dup = find_duplicate(all.iter(), "The login API takes email and password", "`POST /api/auth/login` accepts {email, password}, returns a session cookie");
        assert_eq!(dup.map(|m| m.id.clone()), Some("m1".into()));
        assert_eq!(find_duplicate(all.iter(), "sessions are JWT.", "").map(|m| m.id.clone()), Some("m2".into()), "the same title and nothing to add");
        assert!(find_duplicate(all.iter(), "Use Postgres", "The database is Postgres 16").is_none());
        let refs: Vec<&Memory> = all.iter().collect();
        let (hits, _) = search(&refs, "how does login work, what does the auth api accept", 5, 0);
        assert_eq!(hits[0].memory.id, "m1");
        assert_eq!(tokens("tenantId"), vec!["tenant", "id"]);
    }

    #[test]
    fn opposite_statements_are_two_statements() {
        for (a, b) in [
            ("The best pH is 6", "The best pH is 7"),
            ("Optimum pH is 6.5", "Optimum pH is 7.5"),
            ("Solvent A beats solvent B", "Solvent B beats solvent A"),
            ("Redis is faster than Postgres here", "Postgres is faster than Redis here"),
            ("Temperature effect is +6", "Temperature effect is -6"),
            ("Payments retry 3 times", "Payments retry 5 times"),
            ("Use catalyst X", "Use catalyst Y"),
            ("Use C++", "Use C#"),
            ("Migrate from A to B", "Migrate to A from B"),
            ("Pool size > 10 is safe", "Pool size < 10 is safe"),
            ("Retry when status != done", "Retry when status = done"),
            ("Skip it when !(ready)", "Skip it when (ready)"),
            ("The threshold is .5", "The threshold is 5"),
            ("A refund is -$5", "A refund is $5"),
            ("Price is net * 100", "Price is net / 100"),
            ("Do restart the worker after a deploy of the billing service in production", "Do not restart the worker after a deploy of the billing service in production"),
            ("Restart the worker before every deploy of the billing service in production", "Restart the worker after every deploy of the billing service in production"),
            ("Кэш можно сбрасывать", "Кэш не можно сбрасывать"),
        ] {
            assert!(!same(a, b), "{a} / {b}");
            assert_ne!(fingerprint(a, ""), fingerprint(b, ""), "{a} / {b}");
            assert!(find_duplicate([mem("m1", "Finding", a)].iter(), "Finding", b).is_none(), "{a} / {b}");
        }
        assert!(same("Don't use the cache", "don’t use cache."));
        assert!(same("Follow-up: ship it!", "follow up — ship it"));
        assert!(same("**Wait** -- it works!!!", "Wait: (it works!)"));
    }

    #[test]
    fn a_query_finds_what_it_names() {
        let all = [mem("m1", "Payments retry 3 times", ""), mem("m2", "Payments retry 5 times", ""), mem("m3", "Optimum pH is 6.5", "")];
        let refs: Vec<&Memory> = all.iter().collect();
        let ids = |q: &str| search(&refs, q, 9, 0).0.iter().map(|h| h.memory.id.as_str()).collect::<Vec<_>>();
        assert_eq!(ids("pH"), ["m3"]);
        assert_eq!(ids("6.5"), ["m3"]);
        assert_eq!(ids("payments retry 5 times"), ["m2", "m1"]);
        assert!(ids("what is this").is_empty() && ids("kB").is_empty());
        assert_eq!((ids("").len(), ids("*").len()), (3, 3));
        // one that shares only a common word with the query is not shown, but it is counted
        let many: Vec<Memory> = (0..9).map(|i| mem("p", &format!("Payments topic {i}"), "")).chain([mem("z", "Zebra", "")]).collect();
        let (hits, more) = search(&many.iter().collect::<Vec<_>>(), "payments zebra", 5, 0);
        assert_eq!((hits.len(), hits[0].memory.id.as_str(), more), (1, "z", 9));
    }
}
