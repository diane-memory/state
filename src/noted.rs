//! Whether a note speaks of a failure, and whether two notes say the same of one. By what is
//! specific only: the name of a test, an identifier, the error's own words. A wrong hint sends an
//! agent astray, so what is merely alike is no match.

use crate::failed::{Failed, Test};
use crate::model::Memory;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Words by which a text says that something fails.
const FAILS: &[&str] = &["fail", "flak", "broken", "breaks", "crash", "panic", "overflow", "hang", "error", "times out", "time out", "cannot", "can't", "doesn't", "does not", "need", "must"];
/// And that something is not there.
const LACKS: &[&str] = &["not installed", "isn't installed", "missing", "not there", "not available", "unavailable", "install ", "not found", "no module", "without", "lacks"];
/// Names that stand in any error.
const COMMON: &[&str] = &["nonetype", "self", "object", "undefined", "null", "none", "string", "number", "function", "value", "values", "name", "type", "data", "key", "main", "test", "tests", "index", "default", "module", "result", "option", "error", "node_modules", "std", "core", "assert_eq"];

fn part_of_word(c: Option<char>) -> bool {
    c.is_some_and(|c| c.is_alphanumeric() || c == '_')
}

/// Where a text has `word`, not as a part of a longer one.
fn places<'a>(text: &'a str, word: &'a str) -> impl Iterator<Item = usize> + 'a {
    let ends = part_of_word(word.chars().last());
    let begins = part_of_word(word.chars().next());
    text.match_indices(word).map(|(i, _)| i).filter(move |i| !(begins && part_of_word(text[..*i].chars().last())) && !(ends && part_of_word(text[i + word.len()..].chars().next())))
}

fn has(text: &str, word: &str) -> bool {
    !word.is_empty() && places(text, word).next().is_some()
}

/// The words in a name, small, without those that every test has: `TestCart_sums` → cart, sums.
fn parts(name: &str) -> Vec<String> {
    let chars: Vec<char> = name.chars().collect();
    let words = chars.split(|c| !c.is_alphanumeric()).flat_map(|w| w.chunk_by(|a, b| !(a.is_lowercase() && b.is_uppercase())));
    let small = words.map(|w| w.iter().flat_map(|c| c.to_lowercase()).collect::<String>());
    small.filter(|w| !w.is_empty() && !["test", "tests", "spec", "it", "should"].contains(&w.as_str())).collect()
}

fn says(text: &str, words: &[&str]) -> bool {
    let small = text.to_lowercase();
    words.iter().any(|w| small.contains(w))
}

fn sentences(m: &Memory) -> impl Iterator<Item = &str> {
    std::iter::once(m.title.as_str()).chain(m.body.split('\n').flat_map(|l| l.split(". ")))
}

fn base(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn anchored(m: &Memory, file: &str) -> bool {
    !file.is_empty() && m.anchors.iter().any(|a| a.resource == file || a.resource.strip_suffix(file).is_some_and(|r| r.ends_with('/')))
}

/// Which notes have which words, so that not every note is read for every failure. Notes only come
/// (`s.memories` by id), and one that is gone is found to be so where it is looked up.
#[derive(Default)]
pub struct Words {
    /// the hash of a word -> the notes that have it, by their place in `ids`
    of: HashMap<u32, Vec<u32>>,
    ids: Vec<String>,
    /// id -> its confirmations when it was read (each may bring an anchor)
    read: HashMap<String, u32>,
    /// of the notes when they were last looked over
    seal: u64,
}

fn hashed(text: &str) -> impl Iterator<Item = u32> + '_ {
    text.split(|c: char| !(c.is_alphanumeric() || c == '_')).filter(|w| !w.is_empty()).map(|w| crate::index::fnv64(w.as_bytes()) as u32)
}

impl Words {
    /// Read the notes that are new.
    pub fn look_over(&mut self, notes: &BTreeMap<String, Memory>) {
        let seal = notes.values().fold(notes.len() as u64, |h, m| (h ^ crate::index::fnv64(m.id.as_bytes())).wrapping_mul(31).wrapping_add(m.confirmations as u64));
        if seal == std::mem::replace(&mut self.seal, seal) {
            return;
        }
        for m in notes.values().filter(|m| self.read.get(&m.id) != Some(&m.confirmations)).collect::<Vec<_>>() {
            let at = self.ids.len() as u32;
            self.ids.push(m.id.clone());
            self.read.insert(m.id.clone(), m.confirmations);
            let all = [&m.title, &m.body].into_iter().chain(&m.keywords).chain(m.anchors.iter().map(|a| &a.resource));
            let words: BTreeSet<u32> = all.flat_map(|t| hashed(t)).collect();
            words.into_iter().for_each(|w| self.of.entry(w).or_default().push(at));
        }
    }

    /// The notes that may speak of what failed: they have a test's own name, the name of its file or
    /// a name from the error.
    pub fn may_speak(&self, f: &Failed) -> BTreeSet<&String> {
        let mut out = BTreeSet::new();
        let wanted = f.tests.iter().flat_map(|t| [t.leaf().to_string(), base(&t.file).to_string()]);
        let wanted: BTreeSet<String> = wanted.chain(names(&f.error).into_iter().map(|n| n.0)).chain(lacking(&f.error).map(|g| g.split('.').next().unwrap_or(g).to_string())).collect();
        for name in &wanted {
            // (of its words the rarest leads to the fewest notes)
            let none = Vec::new();
            let lists: Vec<&Vec<u32>> = hashed(name).map(|w| self.of.get(&w).unwrap_or(&none)).collect();
            if let Some(fewest) = lists.iter().min_by_key(|l| l.len()) {
                out.extend(fewest.iter().filter(|n| lists.iter().all(|l| l.binary_search(n).is_ok())).map(|n| &self.ids[*n as usize]));
            }
        }
        out
    }
}

/// How well a note speaks of what failed: 0 not at all, 4 it is what the note is about.
pub fn speaks(m: &Memory, f: &Failed) -> u8 {
    let by_test = f.tests.iter().map(|t| if t.name.is_empty() { of_file(m, t, &f.error) } else { of_test(m, t) }).max().unwrap_or(0);
    if by_test > 0 { by_test } else { of_error(m, &f.error) }
}

fn of_test(m: &Memory, t: &Test) -> u8 {
    let (title, body) = (m.title.as_str(), m.body.as_str());
    let keyword = |w: &str| m.keywords.iter().any(|k| k == w);
    let score = |w: &str| if has(title, w) || keyword(w) { 4 } else if has(body, w) { 3 } else { 0 };
    // `jq.test:39`, `Cart › sums the total`
    let words = t.name.split_whitespace().count();
    if words > 1 || !t.name.contains("::") && t.name.contains(':') {
        return if t.name.len() >= 6 && (words == 1 || t.name.len() >= 12) { score(&t.name) } else { 0 };
    }
    let leaf = t.leaf();
    let found = score(leaf);
    if found == 0 {
        // "tests/test_cart.py's total test fails when it runs alone"
        let (file, mut rest) = (base(&t.file), parts(leaf));
        let stem = parts(file.split('.').next().unwrap_or(""));
        rest.retain(|p| !stem.contains(p));
        if file.len() < 6 || rest.is_empty() || rest.iter().any(|p| p.len() < 4) {
            return 0;
        }
        let of_it = |s: &str| has(s, file) && says(s, FAILS) && rest.iter().all(|p| has(&s.to_lowercase(), p));
        return if of_it(title) { 3 } else if sentences(m).any(of_it) { 2 } else { 0 };
    }
    // (`test_cart` of `test_cart.py`: the note may mean the file, unless it says that it fails)
    let as_file = base(&t.file).split('.').next() == Some(leaf);
    if as_file && !sentences(m).any(|s| has(s, leaf) && says(s, FAILS)) {
        return 0;
    }
    // a test of that name elsewhere: `Other::test_sum`
    let whole = format!("{}::{}", t.file, t.name);
    let mut all = [title, body].into_iter().flat_map(|text| places(text, leaf).map(move |i| &text[..i]));
    if !keyword(leaf) && all.all(|before| before.strip_suffix("::").is_some_and(|b| !whole.contains(b.rsplit(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '.'))).next().unwrap_or("")))) {
        return 0;
    }
    let around = || whole.split("::").flat_map(|q| q.split(['/', '.'])).filter(|q| *q != leaf && q.len() >= 4 && !["test", "tests", "src", "spec"].contains(q));
    let placed = as_file || anchored(m, &t.file) || around().any(|q| has(title, q) || has(body, q) || m.anchors.iter().any(|a| has(&a.resource, q)));
    let elsewhere = m.anchors.iter().any(|a| base(&a.resource).contains("test"));
    if placed || parts(leaf).len() >= 3 && !elsewhere { found } else { 0 }
}

/// Of a test file, where it is not known which test in it failed: the note says that something in it
/// fails, and with the same error, where that is known.
fn of_file(m: &Memory, t: &Test, error: &str) -> u8 {
    let file = base(&t.file);
    if file.len() < 6 || !error.is_empty() && !shares_words(m, error) {
        return 0;
    }
    let of_it = |s: &str| has(s, file) && says(s, FAILS);
    if of_it(&m.title) { 3 } else if sentences(m).any(of_it) || anchored(m, &t.file) && says(&m.title, FAILS) && !error.is_empty() { 2 } else { 0 }
}

/// Whether a note has four words of the error in a row, numbers aside.
fn shares_words(m: &Memory, error: &str) -> bool {
    let words = |t: &str| -> Vec<String> {
        let number = |w: &str| w == "N" || w.bytes().all(|b| b.is_ascii_digit() || b == b'.');
        t.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.')).filter(|w| !w.is_empty()).map(|w| if number(w) { "#".into() } else { w.trim_matches('.').to_lowercase() }).collect()
    };
    let (error, note) = (words(error), words(&format!("{} {}", m.title, m.body)));
    error.windows(4).any(|run| run.iter().any(|w| w.len() > 3) && note.windows(4).any(|n| n == run))
}

/// The names in an error, each with whether it is one that no text has by chance.
fn names(error: &str) -> Vec<(String, bool)> {
    let mut out: Vec<(String, bool)> = Vec::new();
    let mut add = |w: &str, quoted: bool| {
        let w = base(w.trim_matches(|c: char| !c.is_alphanumeric() && c != '_')).trim_end_matches("()");
        let class = w.ends_with("Error") || w.ends_with("Exception");
        let own = w.len() >= 6 && parts(w).len() >= 2 && (w.contains(['_', '.', ':']) || w.bytes().any(|b| b.is_ascii_lowercase())) && w.contains(|c: char| c.is_ascii_alphabetic());
        if !class && w.len() >= 3 && (own || quoted) && !w.contains(char::is_whitespace) && !COMMON.contains(&w.to_lowercase().as_str()) && !out.iter().any(|(o, _)| o == w) {
            out.push((w.to_string(), own));
        }
    };
    for quote in ['\'', '`', '"'] {
        error.split(quote).skip(1).step_by(2).filter(|v| v.len() <= 60).for_each(|v| add(v, true));
    }
    error.split(|c: char| c.is_whitespace() || matches!(c, '\'' | '`' | '"' | '(' | ')' | '[' | ']' | ',')).for_each(|w| add(w, false));
    out.truncate(6);
    out
}

/// Whether an error names something, so that the same words are the same error.
pub fn is_specific(error: &str) -> bool {
    !names(error).is_empty()
}

/// What an error says is not there: a program, a module, a package.
pub fn lacking(error: &str) -> Option<&str> {
    if let Some(program) = error.strip_suffix(": command not found").or(error.strip_suffix(": not found")) {
        return Some(program);
    }
    ["No module named ", "Cannot find module ", "Cannot find package "].iter().find_map(|s| error.split_once(s)).and_then(|(_, r)| r.trim_start_matches(['\'', '"']).split(['\'', '"']).next()).filter(|m| !m.is_empty())
}

fn of_error(m: &Memory, error: &str) -> u8 {
    if error.is_empty() {
        return 0;
    }
    let titled = |w: &str| has(&m.title, w) || m.keywords.iter().any(|k| k == w);
    if let Some(gone) = lacking(error) {
        let gone = gone.split('.').next().unwrap_or(gone);
        return if gone.len() >= 3 && titled(gone) && sentences(m).any(|s| has(s, gone) && says(s, LACKS)) { 2 } else { 0 };
    }
    let mut score = 0;
    for (name, own) in names(error) {
        let near = || sentences(m).any(|s| has(s, &name) && says(s, FAILS));
        score += match (titled(&name), own) {
            (true, true) => 2 + near() as u8,
            (true, false) => near() as u8,
            (false, true) if has(&m.body, &name) => 1 + near() as u8,
            _ => 0,
        };
    }
    // `TypeError`, `E0432`
    let class = error.split([':', ' ', '[', ']']).find(|w| w.ends_with("Error") || w.ends_with("Exception") || w.len() > 3 && w.bytes().skip(1).all(|b| b.is_ascii_digit())).map(base);
    score += (score > 0 && class.is_some_and(|c| has(&m.title, c) || has(&m.body, c))) as u8;
    if score >= 3 { 2 } else { 0 }
}

// ---------------------------------------------------------------- two notes on one failure

/// What a text names: identifiers, files and numbers, each as the last part of its path. Commits,
/// dates and `also` (whose words these are) say when and by whom it was seen, not what.
fn specifics(text: &str, also: &[String]) -> Vec<String> {
    let commit = |w: &str| (7..=40).contains(&w.len()) && w.bytes().all(|b| b.is_ascii_hexdigit()) && w.bytes().any(|b| b.is_ascii_digit());
    let mut out = Vec::new();
    for word in text.split(|c: char| c.is_whitespace() || matches!(c, '`' | '"' | '\'' | '’' | ',' | ';' | '(' | ')' | '[' | ']' | '=')) {
        let word = word.trim_matches(|c: char| !c.is_alphanumeric() && c != '_');
        // (2026-12-25)
        if word.len() == 10 && word.split('-').count() == 3 && word.bytes().all(|b| b.is_ascii_digit() || b == b'-') {
            continue;
        }
        for atom in word.split('/').flat_map(|w| w.split("::")).flat_map(|w| w.split('-')) {
            let atom = atom.trim_matches(|c: char| !c.is_alphanumeric() && c != '_');
            let named = atom.contains(['_', '.', ':']) || atom.contains(|c: char| c.is_ascii_digit()) || atom.chars().zip(atom.chars().skip(1)).any(|(a, b)| a.is_lowercase() && b.is_uppercase());
            if !named || commit(atom) || also.iter().any(|a| a == atom) {
                continue;
            }
            // (`test_cart` is the file `test_cart.py`)
            let name = atom.rsplit_once('.').filter(|(n, ext)| n.len() > 2 && ext.len() <= 4 && ext.starts_with(|c: char| c.is_alphabetic())).map_or(atom, |x| x.0);
            out.push(name.to_string());
        }
    }
    out
}

/// Whether one of the words before `i` says no: "not caused by", "isn't fixed", "no longer fails".
fn denied(words: &[String], i: usize) -> bool {
    words[i.saturating_sub(5)..i].iter().any(|w| matches!(w.as_str(), "not" | "no" | "never" | "nothing" | "without" | "cannot") || w.ends_with("n't") || w.ends_with("n’t"))
}

/// Which of `what` a text says, and does not deny.
fn affirms<'a>(text: &str, what: &[&'a str]) -> Vec<&'a str> {
    let words: Vec<String> = text.split(|c: char| !(c.is_alphanumeric() || matches!(c, '\'' | '’'))).filter(|w| !w.is_empty()).map(str::to_lowercase).collect();
    what.iter().filter(|w| (0..words.len()).any(|i| words[i].starts_with(**w) && !denied(&words, i))).copied().collect()
}

const IT_FAILS: &[&str] = &["fail", "flak", "broken", "crash", "panic", "overflow", "hang"];
const IT_IS_CURED: &[&str] = &["fix", "cure", "repair", "mend", "solve", "resolv", "workaround", "caus", "because", "culprit", "due"];

/// Pairs that turn a condition round: "fails with a cache", "fails without a cache".
const OPPOSITE: &[(&str, &str)] = &[("with", "without"), ("before", "after"), ("on", "off"), ("first", "last"), ("enabled", "disabled"), ("always", "sometimes"), ("old", "new"), ("more", "less"), ("inside", "outside")];
/// Words of a title that say no condition.
const PLAIN: &[&str] = &["test", "tests", "run", "runs", "running", "when", "if", "py", "pre", "existing", "exist", "runn", "known", "still", "also", "note", "failure"];

/// Whether the new title fails under the condition of the old note, as far as words tell.
fn same_condition(old: &Memory, title: &str) -> bool {
    let words = |t: &str| t.split(|c: char| !c.is_alphanumeric()).map(str::to_lowercase).collect::<Vec<_>>();
    let (was, is) = (words(&old.title), words(title));
    let turned = |a: &str, b: &str| is.iter().any(|w| w == a) && !was.iter().any(|w| w == a) && was.iter().any(|w| w == b);
    let known = crate::memory::tokens(&format!("{} {}", old.title, old.body));
    !OPPOSITE.iter().any(|(a, b)| turned(a, b) || turned(b, a)) && crate::memory::tokens(title).iter().all(|w| PLAIN.contains(&w.as_str()) || known.contains(w))
}

/// The one of these notes that already says what this title and text say.
pub fn said_before<'a>(mut notes: impl Iterator<Item = &'a Memory>, title: &str, body: &str, also: &[String]) -> Option<&'a Memory> {
    // (most notes are about no test that fails, and nobody waits for the others to be read)
    let tests: Vec<String> = specifics(title, also).into_iter().filter(|w| w.contains('_') && parts(w).len() >= 2 || w.contains(':')).collect();
    if tests.is_empty() || affirms(title, IT_FAILS).is_empty() {
        return None;
    }
    notes.find(|m| tests.iter().any(|t| m.title.contains(t.as_str())) && says_the_same(m, &tests, title, body, also))
}

/// Whether the note already says what this title and text say: both are about the same test, that it
/// fails and when, and the new one names nothing that the old one does not, no error of another kind
/// and no cause or cure. The words of its text may differ: how it was seen is not another fact.
fn says_the_same(old: &Memory, tests: &[String], title: &str, body: &str, also: &[String]) -> bool {
    let of_old = specifics(&old.title, &[]);
    if !tests.iter().any(|t| of_old.contains(t)) || affirms(&old.title, IT_FAILS).is_empty() {
        return false;
    }
    if !same_condition(old, title) {
        return false;
    }
    let (before, now) = (format!("{} {}", old.title, old.body), format!("{title} {body}"));
    let class = |w: &String| w.ends_with("Error") || w.ends_with("Exception");
    let (had, new) = (specifics(&before, &[]), specifics(&now, also));
    let nothing_new = new.iter().all(|w| had.contains(w) || class(w) && !had.iter().any(class));
    let cures = affirms(&before, IT_IS_CURED);
    nothing_new && affirms(&now, IT_IS_CURED).iter().all(|w| cures.contains(w))
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn note(title: &str, body: &str, anchors: &[&str]) -> Memory {
        serde_json::from_value(serde_json::json!({"id": "m1", "title": title, "body": body, "status": "active", "provenance": ["claude-1"], "confirmations": 0, "importance": 3, "created": 0, "updated": 0, "fingerprint": "",
            "anchors": anchors.iter().map(|a| serde_json::json!({"resource": format!("file:shop/{a}")})).collect::<Vec<_>>()})).unwrap()
    }

    fn says_the_same(old: &Memory, title: &str, body: &str, also: &[String]) -> bool {
        said_before(std::iter::once(old), title, body, also).is_some()
    }

    fn failed(out: &str) -> Failed {
        crate::failed::read(out, "/w")
    }

    const MEMORY: &str = "E   AssertionError: 1989 not less than 1024\ntests/test_gen.py:38: AssertionError\nFAILED tests/test_gen.py::TestGen::test_gen_memory";

    #[test]
    fn a_note_speaks_of_the_test_it_names() {
        let gen = &["tests/test_gen.py"][..];
        for (title, body, anchors, out, want) in [
            ("test_gen_memory fails when tests/test_gen.py runs alone", "", gen, MEMORY, 4),
            ("Run the check in parallel", "One process per file; tests/test_gen.py's memory test fails when run alone. So run it first.", &[], MEMORY, 2),
            ("Memory of the shop", "TestGen::test_gen_memory needs 2 GB.", &[], MEMORY, 3),
            // the same name in another file
            ("test_gen_memory fails on arm", "", &["tests/test_other.py"], MEMORY, 0),
            ("Other::test_gen_memory fails on arm", "", &[], MEMORY, 0),
            ("test_gen_memory_large fails", "", gen, MEMORY, 0),
            ("test_gen.py covers the generator", "It takes a minute.", gen, MEMORY, 0),
            ("Totals are cents now", "So test_cart reads 100 for 1.00.", &[], "FAILED tests/test_cart.py::TestCart::test_cart", 0),
            ("test_cart fails without prices", "", &[], "FAILED tests/test_cart.py::TestCart::test_cart", 4),
            // one with a plain name needs its file or its module
            ("sums fails without a network", "", &[], "test cart::tests::sums ... FAILED", 0),
            ("cart::tests::sums fails without a network", "", &[], "test cart::tests::sums ... FAILED", 4),
            ("sums fails without a network", "", &["src/cart.rs"], "test cart::tests::sums ... FAILED", 4),
            ("man.test:694 and :698 need PAGER=less, not a fix", "", &[], "FAIL man.test:694", 4),
            ("man.test:694 and :698 need PAGER=less, not a fix", "", &[], "FAIL man.test:69", 0),
            ("The Cart › sums the total test is slow", "", &[], "● Cart › sums the total", 4),
            // only the file is known, or the file and the error
            ("test_gen_memory fails when tests/test_gen.py runs alone", "", gen, "FAIL tests/test_gen.py rc=1", 3),
            ("test_gen_memory fails when tests/test_gen.py runs alone", "\"1989 not less than 1024\", also at f2848cc", gen, "tests/test_gen.py:38: AssertionError\nE  AssertionError: 1262 not less than 1024\n1 failed", 3),
            ("test_gen_memory fails when tests/test_gen.py runs alone", "\"1989 not less than 1024\"", gen, "tests/test_gen.py:70: KeyError\nE  KeyError: 'price'\n1 failed", 0),
            ("tests/test_gen.py is split by dialect", "", gen, "FAIL tests/test_gen.py rc=1", 0),
        ] {
            assert_eq!(speaks(&note(title, body, anchors), &failed(out)), want, "{title} / {out}");
        }
    }

    #[test]
    fn a_note_speaks_of_an_error_by_its_names() {
        for (title, body, out, want) in [
            ("Signup needs SIGNUP_SALT in the environment", "Without it the server stops at once.", "KeyError: 'SIGNUP_SALT'", 2),
            ("parse_total now takes a currency", "Pass `currency`, or it fails.", "TypeError: parse_total() got an unexpected keyword argument 'currency'", 2),
            ("pytz is not installed here", "So tests/test_dates.py cannot run.", "ModuleNotFoundError: No module named 'pytz'", 2),
            ("Dates use pytz", "", "ModuleNotFoundError: No module named 'pytz'", 0),
            ("The check, in parallel", "No xdist here.", "ModuleNotFoundError: No module named 'xdist'", 0),
            ("The name of a user is required", "It fails without a name.", "KeyError: 'name'", 0),
            ("The price is in cents", "price must be an integer.", "KeyError: 'price'", 0),
            ("parse_total rounds half up", "", "AttributeError: 'Cart' object has no attribute 'parse_total'", 0),
            ("Restart the worker after a deploy", "It fails otherwise.", "AssertionError: 3 not less than 2", 0),
            ("Restart the worker after a deploy", "It fails otherwise.", "error[E0502]: cannot borrow `ts` as immutable because it is also borrowed as mutable", 0),
        ] {
            assert_eq!(speaks(&note(title, body, &[]), &failed(out)), want, "{title} / {out}");
        }
    }

    /// Whatever a program prints: a hook that breaks says nothing at all.
    #[test]
    fn any_output_can_be_read() {
        const BITS: &[&str] = &["FAILED ", "FAIL", "::", "é", "›", "● ", "✕ ", "test ", " ... FAILED", "thread '", "' panicked at ", ":", "\n", "\n", "E   ", "Error", ": ", "'", "\"", "`", "[", "]", "(", ")", " - ", "a.py", "/", "_____ ", "日本", "12", "--- FAIL: ", "\t", "not ok 1 - ", "error[E1]", "error: ", " > ", "PASSED", "npm ERR! ", "é0432", ".", "-", "File \"", "--> ", "rspec ", " # ", "command not found", "No module named '"];
        let mut n: u64 = 7;
        for _ in 0..20_000 {
            let mut out = String::new();
            for _ in 0..14 {
                n = n.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                out.push_str(BITS[(n >> 33) as usize % BITS.len()]);
            }
            let f = failed(&out);
            let m = note(&out, &out, &[&out]);
            speaks(&m, &f);
            says_the_same(&m, &out, &out, &[]);
            crate::failed::masked(&out);
            crate::failed::passed(&out).count();
            let mut words = Words::default();
            words.look_over(&[(m.id.clone(), m)].into());
            words.may_speak(&f);
        }
    }

    #[test]
    fn a_second_note_on_one_failure_is_the_first_again() {
        let old = note("test_gen_memory fails when tests/test_gen.py runs alone (pre-existing)", "\"1989 not less than 1024\" for the base case also happens on the commit f2848cc, so no branch caused it; it passed in the full-suite runs.", &[]);
        let also = ["t14".to_string()];
        for (title, body) in [
            ("test_gen_memory fails when tests/test_gen.py runs alone (pre-existing)", "`AssertionError: 1989 not less than 1024` also happens on base commit f2848cc when the file runs in its own process, so it isn't a regression from anyone's change."),
            ("test_gen_memory fails for the base case when run alone (\"not less than 1024\")", "`pytest tests/test_gen.py` alone fails, also on 3067a5e (seen by t14, 2026-12-25). It isn't caused by recent commits. Not fixed."),
        ] {
            assert!(says_the_same(&old, title, body, &also), "{title}");
        }
        for (title, body) in [
            ("test_gen_memory fails when tests/test_gen.py runs alone", "It passes with `pytest tests/test_dialect.py tests/test_gen.py`."),
            ("test_gen_memory fails when tests/test_gen.py runs alone", "The cause: the generator keeps a cache."),
            ("test_gen_memory fails when tests/test_gen.py runs alone", "Fixed on main."),
            ("test_gen_memory fails when tests/test_gen.py runs alone", "512 not less than 256 on arm."),
            ("test_gen_memory fails when tests/test_gen.py runs on a mac", ""),
            ("test_gen_memory fails when tests/test_gen.py runs without the network", ""),
            ("test_gen_memory no longer fails when tests/test_gen.py runs alone", ""),
            ("test_gen_memory passes when tests/test_gen.py runs alone", ""),
            ("test_gen_speed fails when tests/test_gen.py runs alone", ""),
            ("tests/test_gen.py fails", ""),
            ("How the memory of the generator is tested", "See test_gen_memory."),
        ] {
            assert!(!says_the_same(&old, title, body, &also), "{title} / {body}");
        }
        let caused = note("test_gen_memory fails when run alone", "The generator caused it.", &[]);
        assert!(!says_the_same(&caused, "test_gen_memory fails when run alone", "Fixed on main.", &[]));
        let cache = note("test_gen_memory fails without a cache", "", &[]);
        assert!(!says_the_same(&cache, "test_gen_memory fails with a cache", "", &[]));
        let kind = note("test_sum_total fails on arm", "With a KeyError.", &[]);
        assert!(!says_the_same(&kind, "test_sum_total fails on arm", "With a ValueError.", &[]));
        assert!(says_the_same(&kind, "test_sum_total fails on arm", "Seen again.", &[]));
        // (word for word is `memory::same`)
        assert!(!says_the_same(&note("Restart the worker before a deploy", "", &[]), "Restart the worker after a deploy", "", &[]));
    }
}
