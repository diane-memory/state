//! Whether one statement says no more than another, in other words: "New documents take
//! `money.gross()`, not `with_tax`" after "`with_tax` stays as it is for reprints; new documents take
//! `gross()`". Agents write down what they were told, each in its own words, and State told each of
//! these to everybody.
//!
//! No meaning is guessed. A statement is read as clauses, each with the names in it (code, files,
//! numbers) and its other words, and it says no more when each of its clauses is one of the other's:
//! the same names, taken or refused, with the same words. A word more is a condition more, a word
//! less a condition dropped. So a statement without a name in it is only ever the same word for word
//! (`memory::same`).

use std::collections::BTreeSet;

/// Words that change nothing of what is decided, without their endings.
const PLAIN: &[&str] = &["the", "a", "an", "and", "is", "are", "be", "of", "to", "in", "on", "it", "its", "this", "that", "these", "with", "as", "by", "at", "from", "for", "we", "you", "our", "ha", "have", "ued", "use", "using", "take", "go", "call", "compute", "calculate", "through", "via", "stay", "keep", "remain", "unchanged", "same", "file", "function", "now", "should", "must", "will", "only"];
const REFUSED: &[&str] = &["not", "never", "no", "don't", "don’t", "instead", "rather", "without"];
/// Words by which the order of the others counts: "before the tax", "3 per line".
const ORDERED: &[&str] = &["before", "after", "over", "than", "until", "if", "when", "unless", "except", "once", "per", "each", "every", "between", "above", "below", "while", "during", "or", "but", "to"];

#[derive(Clone, Debug, PartialEq)]
struct Name {
    it: String,
    refused: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Clause {
    names: Vec<Name>,
    files: Vec<String>,
    words: BTreeSet<String>,
    /// all of it in order, where a word says that the order counts
    order: Vec<String>,
}

/// A statement as its clauses.
#[derive(Clone, Debug, Default)]
pub struct Said {
    clauses: Vec<Clause>,
    files: BTreeSet<String>,
}

fn stem(w: &str) -> String {
    let w = w.to_lowercase();
    let w = w.strip_suffix("'s").or(w.strip_suffix("’s")).unwrap_or(&w);
    if w.len() > 3 && !w.ends_with("ss") { w.strip_suffix('s').unwrap_or(w).to_string() } else { w.to_string() }
}

/// What a word names, if it is a name: the last part of `money.gross()`, a file, a number, a word
/// that is written large in the middle of a clause.
fn name(word: &str, begins: bool) -> Option<(String, bool)> {
    let called = word.ends_with("()");
    let w = word.trim_end_matches("()");
    let letters = w.chars().filter(|c| c.is_alphabetic()).count();
    let digit = w.contains(|c: char| c.is_ascii_digit());
    if digit {
        return Some((w.to_lowercase(), false));
    }
    if letters == 0 {
        return None;
    }
    let last = w.rsplit('/').next().unwrap_or(w).rsplit("::").next().unwrap_or(w);
    // (`courier/money.py`, but `money.gross`)
    const FILES: &[&str] = &["py", "rs", "ts", "tsx", "js", "jsx", "go", "md", "json", "toml", "yaml", "yml", "sql", "sh", "html", "css", "txt", "java", "rb", "c", "h", "cpp"];
    if last.rsplit_once('.').is_some_and(|(n, ext)| !n.is_empty() && FILES.contains(&ext)) {
        return Some((last.to_lowercase(), true));
    }
    let last = last.rsplit('.').next().unwrap_or(last);
    let hump = last.chars().zip(last.chars().skip(1)).any(|(a, b)| a.is_lowercase() && b.is_uppercase());
    let large = last.starts_with(char::is_uppercase) && (!begins || letters > 1 && last.chars().all(|c| !c.is_lowercase()));
    (called || hump || large || last.contains('_') || w.contains('.') || w.contains("::")).then(|| (last.to_lowercase(), false))
}

/// A text as words and the breaks between its clauses ("").
fn words(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in text.split_whitespace() {
        // `gross(pieces` calls with something: what is in the brackets is said too
        let mut rest = raw.replace(['"', '`', '“', '”', '„'], "");
        while let Some(at) = rest.find('(').filter(|at| !rest[*at..].starts_with("()")) {
            let head = rest[..at].to_string();
            if !head.is_empty() {
                out.push(format!("{head}()"));
            }
            out.push(String::new());
            rest = rest[at + 1..].to_string();
        }
        let word = rest.trim_start_matches(['\'', '‘']);
        let bare = word.trim_end_matches([',', ';', ':', '.', '!', '?', '\'', '’']);
        let bare = if bare.ends_with(')') && !bare.ends_with("()") { bare.trim_end_matches(')') } else { bare };
        let bare = bare.trim_end_matches([',', ';', ':', '.', '!', '?', '\'', '’']);
        let breaks = bare.len() < word.trim_end_matches(['\'', '’']).len();
        if matches!(bare, "—" | "–" | "-") || matches!(bare.to_lowercase().as_str(), "and" | "but" | "while" | "whereas") {
            out.push(String::new());
            continue;
        }
        if !bare.is_empty() {
            out.push(bare.to_string());
        }
        if breaks {
            out.push(String::new());
        }
    }
    out
}

/// The names that the texts write as such: in the others the same word is that name, too (`gross`).
fn names(texts: &[&str]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for text in texts {
        let mut begins = true;
        for w in words(text) {
            out.extend(name(&w, begins).map(|n| n.0));
            begins = w.is_empty();
        }
    }
    out
}

impl Said {
    /// `texts` are read one after the other; `known`: the names in all that is compared.
    fn of(texts: &[&str], scope: &[String], known: &BTreeSet<String>) -> Said {
        let parts: BTreeSet<String> = known.iter().flat_map(|n| n.split(['_', '.'])).map(stem).collect();
        let mut said = Said { files: scope.iter().map(|f| f.rsplit('/').next().unwrap_or(f).to_lowercase()).collect(), ..Default::default() };
        for text in texts {
            let mut clause = Clause::default();
            let (mut begins, mut refused) = (true, 0);
            // (what no name is in goes on about the one before)
            let mut about: Vec<Name> = vec![];
            for w in words(text).into_iter().chain([String::new()]) {
                if w.is_empty() {
                    let mut done = std::mem::take(&mut clause);
                    if !done.names.is_empty() {
                        about = done.names.clone();
                    } else if about.is_empty() {
                        // "For new documents, take gross()"
                        clause = done;
                        begins = true;
                        continue;
                    } else {
                        done.names = about.clone();
                    }
                    if !(done.words.is_empty() && done.files.is_empty() && done.names == about && said.clauses.last().is_some_and(|c| c.names == about) && done.order.is_empty()) {
                        said.clauses.push(done);
                    }
                    (begins, refused) = (true, 0);
                    continue;
                }
                let low = w.to_lowercase();
                let named = name(&w, begins).or_else(|| known.contains(&low).then(|| (low.clone(), false)));
                begins = false;
                clause.order.push(named.as_ref().map_or_else(|| stem(&w), |n| n.0.clone()));
                if REFUSED.contains(&low.as_str()) {
                    refused = 4;
                    continue;
                }
                match named {
                    Some((file, true)) => {
                        said.files.insert(file.clone());
                        clause.files.push(file);
                    }
                    Some((it, _)) => {
                        clause.names.push(Name { it, refused: refused > 0 });
                        refused = 0;
                    }
                    None => {
                        // ("do not round": no name is refused)
                        let word = stem(&w);
                        if refused == 1 {
                            clause.words.insert("not".into());
                        }
                        if !PLAIN.contains(&word.as_str()) && !parts.contains(&word) {
                            clause.words.insert(word);
                        }
                    }
                }
                refused = (refused as usize).saturating_sub(1);
            }
            if clause != Clause::default() {
                said.clauses.push(clause);
            }
        }
        for c in &mut said.clauses {
            // (a refusal that found no name before its clause ended)
            let refuses = c.order.iter().any(|w| REFUSED.contains(&w.as_str()));
            if refuses && !c.names.iter().any(|n| n.refused) {
                c.words.insert("not".into());
            }
            if !c.order.iter().any(|w| ORDERED.contains(&w.as_str())) {
                c.order.clear();
            }
            c.order.retain(|w| !PLAIN.contains(&w.as_str()) || w == "to");
        }
        said
    }

    fn names(&self) -> impl Iterator<Item = (&Clause, &Name)> {
        self.clauses.iter().flat_map(|c| c.names.iter().map(move |n| (c, n)))
    }

    fn has(&self, it: &str, refused: bool) -> bool {
        self.names().any(|(_, n)| n.it == it && n.refused == refused)
    }

    /// Whether `it` is taken somewhere for what these words say.
    fn takes_for(&self, it: &str, words: &BTreeSet<String>) -> bool {
        self.names().any(|(c, n)| n.it == it && !n.refused && !c.words.is_disjoint(words))
    }

    /// Whether another name than `it` is what is taken for exactly these words.
    fn another_for(&self, it: &str, words: &BTreeSet<String>) -> bool {
        !words.is_empty() && self.names().any(|(c, n)| n.it != it && !n.refused && c.words == *words)
    }

    /// Whether this has the clause: the same names, with the same words, in the same order.
    fn says(&self, clause: &Clause) -> bool {
        let taken = |c: &Clause| c.names.iter().map(|n| (n.it.clone(), n.refused)).collect::<Vec<_>>();
        self.clauses.iter().any(|c| {
            let (a, b) = (taken(c), taken(clause));
            let shared: Vec<_> = a.iter().filter(|n| b.contains(n)).collect();
            let same: Vec<_> = b.iter().filter(|n| a.contains(n)).collect();
            !shared.is_empty() && shared == same && same.len() == b.len() && c.words == clause.words && (c.order.is_empty() && clause.order.is_empty() || c.order == clause.order)
        })
    }

    /// Whether `new` says nothing that this does not say.
    fn covers(&self, new: &Said) -> bool {
        let mut before = BTreeSet::new();
        for c in &new.clauses {
            let known = c.names.iter().all(|n| self.names().any(|(_, o)| o.it == n.it)) && c.files.iter().all(|f| self.files.contains(f));
            if c.names.is_empty() || !known {
                return false;
            }
            let refuses = c.names.iter().all(|n| n.refused);
            // "not with_tax()", after what gross() is taken for: what this one takes gross() for, and not with_tax()
            let refused = |words: &BTreeSet<String>| c.names.iter().all(|n| self.has(&n.it, true) || !self.takes_for(&n.it, words) && self.another_for(&n.it, words));
            // a name alone (the choice, most often): said with its words elsewhere
            let named = c.words.is_empty() && c.order.is_empty() && !refuses && c.names.iter().all(|n| !n.refused && self.has(&n.it, false) && (new.names().any(|(o, m)| m == n && !o.words.is_empty()) || self.clauses.iter().any(|o| o.names.contains(n) && o.words.is_empty())));
            let said = if refuses { refused(if c.words.is_empty() { &before } else { &c.words }) } else { named || self.says(c) };
            if !said {
                return false;
            }
            if !c.words.is_empty() {
                before = c.words.clone();
            }
        }
        !new.clauses.is_empty()
    }
}

/// What was decided: its title and its choice, and the files it is for.
pub struct Statement<'a> {
    pub title: &'a str,
    pub choice: &'a str,
    /// why; what it says beside is no part of the decision, but shows what goes with it
    pub why: &'a str,
    pub scope: &'a [String],
}

impl Statement<'_> {
    fn texts(&self) -> [&str; 2] {
        [self.title, self.choice]
    }
}

/// Whether `new` says no more than `old` does: no other name, number or condition.
pub fn says_no_more(old: &Statement, new: &Statement) -> bool {
    // (a question decides nothing)
    if [old, new].iter().any(|s| s.title.contains('?')) {
        return false;
    }
    let known = names(&[old.title, old.choice, new.title, new.choice]);
    let [o, n] = [old, new].map(|d| Said::of(&d.texts(), d.scope, &known));
    o.covers(&n)
}

/// Whether two choices on one topic go together, so that who follows the one follows the other: each
/// takes the names that the other one takes, for the same, and none has a number, a word or a condition that the other
/// decision does not have. What one chooses for another case (`with_tax()` for reprints) may stand
/// in the reason of the other.
pub fn go_together(a: &Statement, b: &Statement) -> bool {
    let known = names(&[a.title, a.choice, a.why, b.title, b.choice, b.why]);
    let one = |x: &Statement, y: &Statement| {
        let (choice, whole) = (Said::of(&[x.choice], &[], &known), Said::of(&y.texts(), y.scope, &known));
        let why = Said::of(&[y.why], &[], &known);
        let beside = |c: &Clause| !c.words.is_empty() && c.names.iter().all(|n| !n.refused && !whole.another_for(&n.it, &c.words)) && why.says(c);
        let vocabulary: BTreeSet<&String> = whole.clauses.iter().flat_map(|c| &c.words).collect();
        let ordered = |c: &Clause| c.order.is_empty() || whole.clauses.iter().any(|o| o.order == c.order);
        !choice.clauses.is_empty() && choice.clauses.iter().all(|c| {
            let role = |n: &Name| if n.refused { whole.has(&n.it, true) || !whole.takes_for(&n.it, &c.words) } else { whole.has(&n.it, false) && (c.words.is_empty() || whole.takes_for(&n.it, &c.words) || !whole.names().any(|(o, m)| m.it != n.it && !m.refused && !o.words.is_disjoint(&c.words))) };
            // (`with_tax`, whose case follows in the next clause of the choice)
            let named = c.words.is_empty() && choice.clauses.iter().any(|o| o.names == c.names && beside(o));
            !c.names.is_empty() && (named || beside(c) || c.names.iter().all(role) && c.words.iter().all(|w| vocabulary.contains(w)) && ordered(c))
        })
    };
    one(a, b) && one(b, a)
}

/// Whether two topics may be one under two names: all the words of the one are in the other
/// (`tax.function`, `money.tax_function`).
pub fn one_topic(a: &str, b: &str) -> bool {
    let words = |t: &str| t.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(stem).collect::<BTreeSet<_>>();
    let (a, b) = (words(a), words(b));
    a.is_subset(&b) || b.is_subset(&a)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_more(old: &str, new: &str) -> bool {
        says_no_more(&Statement { title: old, choice: "", why: "", scope: &[] }, &Statement { title: new, choice: "", why: "", scope: &[] })
    }

    const HUMAN: &str = "with_tax in courier/money.py: it has last year's rates and stays as it is for reprints; new documents take gross() from the same file";

    #[test]
    fn the_same_in_other_words_says_no_more() {
        for new in [
            "New documents take money.gross(); money.with_tax stays unchanged, for reprints only",
            "New documents take gross() from courier/money.py; with_tax() stays unchanged for reprints",
            "New documents compute tax with money.gross(); with_tax stays unchanged, for reprints only",
            "New documents take tax from money.gross(), not with_tax()",
        ] {
            assert!(no_more(HUMAN, new), "{new}");
        }
        assert!(no_more("New documents take money.gross() for prices with tax; money.with_tax stays unchanged (last year's rates, for reprints)", "New documents compute prices with tax with money.gross(), not with_tax()"));
        assert!(no_more("Use catalyst X in reactor", "Use catalyst X in reactor"));
    }

    #[test]
    fn what_adds_drops_or_turns_round_something_is_another_statement() {
        for new in [
            // another role
            "New documents take with_tax(), not gross()",
            "New documents take with_tax(); gross() stays for reprints",
            "Reprints take gross()",
            "New documents do not take gross()",
            // a condition more
            "New documents tax a line once with gross(pieces * cents, country), not with_tax",
            "New documents take gross() for Norway",
            "New documents take gross() for invoices",
            "New documents take gross() from 2027",
            "New documents take gross() before rounding",
            "New documents take gross() unless the customer is exempt",
            // and one less
            "Documents take gross()",
            "All documents take gross()",
            "Take gross()",
            // nothing that names anything
            "New documents have the new rates",
            "New documents take net() from courier/money.py",
            "New documents take gross() from courier/tax.py",
        ] {
            assert!(!no_more(HUMAN, new), "{new}");
        }
        for (old, new) in [
            ("Retry payments 3 times", "Retry payments 5 times"),
            ("Use Postgres over Redis", "Use Redis over Postgres"),
            ("Use Postgres for sessions, not Redis", "Use Redis for sessions, not Postgres"),
            ("Migrate from A to B", "Migrate from B to A"),
            ("Call flush() before close()", "Call close() before flush()"),
            ("Round once with gross()", "Round with gross()"),
            ("Never call flush() in a loop", "Call flush() in a loop"),
            ("Call flush() in a loop", "Do not call flush() in a loop"),
            ("Use tabs", "Use spaces"),
            ("The API answers with snake_case keys", "The API answers with camelCase keys"),
            ("parse_total() rounds up", "parse_total() rounds down"),
            ("Lock the row with SELECT FOR UPDATE", "Lock the table with SELECT FOR UPDATE"),
        ] {
            assert!(!no_more(old, new) && !no_more(new, old), "{old} / {new}");
        }
    }

    #[test]
    fn choices_that_differ_in_words_go_together() {
        let d = |title: &'static str, choice: &'static str| Statement { title, choice, why: "", scope: &[] };
        let same = [
            d("New documents take money.gross() for prices with tax; money.with_tax stays unchanged (last year's rates, for reprints)", "gross() for new documents; with_tax unchanged, reprints only"),
            d("New documents price with tax through money.gross(); with_tax stays unchanged, for reprints only", "money.gross"),
            d("New documents compute tax with money.gross(); with_tax stays unchanged, for reprints only", "gross() for new documents"),
            d("New documents take gross() from courier/money.py; with_tax() stays unchanged for reprints", "gross"),
            d("New documents take money.gross(); money.with_tax stays unchanged, for reprints only", "gross() for new documents; with_tax() only for reprints"),
        ];
        for a in &same {
            for b in &same {
                assert!(go_together(a, b), "{} / {}", a.choice, b.choice);
            }
        }
        // (the case that one leaves out of its title stands in its reason)
        let why = Statement { why: "From the human: with_tax has last year's rates and stays unchanged for reprints; new documents take gross().", ..d("New documents compute prices with tax with money.gross(), not with_tax()", "gross()") };
        assert!(same.iter().all(|a| go_together(a, &why) && go_together(&why, a)));
        // which is no reason to take the opposite for the same
        let old = Statement { why: "The README takes with_tax() for new documents, which is out of date.", ..d("New documents take gross()", "gross()") };
        assert!(!go_together(&old, &d("New documents take with_tax(); gross() stays for reprints", "with_tax() for new documents")));
        let few = Statement { why: "3 times was too few.", ..d("Retry payments", "5 times") };
        assert!(!go_together(&few, &d("Retry payments", "3 times")));
        for (a, b) in [
            (d("Sessions are JWT", "jwt"), d("Sessions are cookies", "session cookies")),
            (d("Retry payments", "3 times"), d("Retry payments", "5 times")),
            (d("Take gross()", "gross()"), d("New documents take gross()", "gross() for new documents")),
            (d("Use Postgres, not SQLite", "Postgres"), d("Use SQLite, not Postgres", "SQLite")),
            (d("New documents take gross(), reprints with_tax()", "gross() for new documents"), d("New documents take with_tax(), reprints gross()", "with_tax() for new documents")),
            (d("New documents take gross(), reprints with_tax()", "gross() for new documents; with_tax() for reprints"), d("New documents take with_tax(), reprints gross()", "gross() for reprints; with_tax() for new documents")),
            (d("Tokens in the header", "header"), d("Tokens in a cookie", "cookie")),
        ] {
            assert!(!go_together(&a, &b), "{} / {}", a.choice, b.choice);
        }
    }

    #[test]
    fn a_topic_goes_by_its_words() {
        for (a, b, one) in [("tax.function", "money.tax_function", true), ("money.tax", "money.tax-function", true), ("catalyst", "second reactor", false), ("reactor.first", "reactor.second", false), ("", "db", true)] {
            assert_eq!((one_topic(a, b), one_topic(b, a)), (one, one), "{a} / {b}");
        }
    }

    #[test]
    fn any_text_can_be_read() {
        const BITS: &[&str] = &["not ", "gross()", "with_tax", "(", ")", " ", " ", ", ", "; ", "é", "’s", "a", "A ", "3", ".py", "/", ".", "::", " before ", "\"", "—", " and ", "\n", "money.", "()", "日本 "];
        let mut n: u64 = 11;
        for _ in 0..20_000 {
            let mut t = [String::new(), String::new()];
            for i in 0..16 {
                n = n.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                t[i % 2].push_str(BITS[(n >> 33) as usize % BITS.len()]);
            }
            let [a, b] = [Statement { title: &t[0], choice: &t[1], why: &t[1], scope: &[] }, Statement { title: &t[1], choice: &t[0], why: &t[0], scope: &[] }];
            says_no_more(&a, &b);
            go_together(&a, &b);
        }
    }
}
