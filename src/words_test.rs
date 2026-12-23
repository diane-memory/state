//! Another's words cannot pass for State's or the human's. `words::line`, `quote_to` and `name` are
//! proved in Rattle (`verified/guarantees/words`); these tests check that the proved copy is this
//! one, the promise itself on random and mark-like text, and that the plain loops give what the
//! same rules written with iterators and `replace` give.

use crate::access_test::{body, item};
use crate::words::{line, name, quote_to};

const RATTLE: &str = include_str!("../verified/guarantees/words/src/lib.rt");
const RUST: &str = include_str!("words.rs");

/// Every function and constant of `words.rs` is in the Rattle crate, character for character, and
/// the crate has no other.
#[test]
fn rattle_copy_is_verbatim() {
    let rust = &RUST[..RUST.find("#[cfg(test)]").unwrap()];
    let heads = |text: &'static str| -> Vec<&'static str> { text.lines().filter(|l| l.starts_with("pub ")).map(|l| l.trim_end_matches(" {")).collect() };
    let all = heads(rust);
    assert_eq!(all.len(), 16, "{all:?}");
    assert_eq!(heads(RATTLE), all);
    for f in all.iter().filter_map(|h| h.strip_prefix("pub fn ")) {
        let name = f.split('(').next().unwrap();
        assert_eq!(body(rust, name, false), body(RATTLE, name, true), "`{name}` differs");
    }
    assert_eq!(rust.matches("\nfn ").count() + RATTLE.matches("\nfn ").count(), 0);
    for c in ["pub const SHORT", "pub const MESSAGE"] {
        assert_eq!(item(rust, c), item(RATTLE, c));
    }
}

struct Rand(u64);

impl Rand {
    fn n(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

/// Pieces that marks, paths, quotations and hiding places are made of.
const PIECES: [&str; 64] = [
    "[", "[", "[", "]", "]", "]", "act", "ACT", "a", "ct", "check", "Check", "fyi", "state", "State", "[act]", "[state]", "[ fyi ]", "[act", "act]", "/", "/", "/", ".", "-", "_",
    " ", " ", "app/", "app/[state]/page.tsx", ".tsx", "x", "7", ":", ",", "\"", "'", "“", "”", "„", "«", "»", "＂", "\n", "\r", "\t", "\u{85}", "\u{2028}", "\u{2029}", "\u{b}", "\0",
    "\u{200b}", "\u{200d}", "\u{202e}", "\u{2066}", "\u{feff}", "\u{e0041}", "\u{a0}", "\u{3000}", "\u{ad}", "é", "日本", "👩‍💻", "(",
];

fn text(r: &mut Rand) -> String {
    let mut s = String::new();
    // one text in eight is of any characters at all
    let any = r.n(8) == 0;
    for _ in 0..r.n(14) {
        if any || r.n(12) == 0 {
            let top = [0x80, 0x3000, 0x110000][r.n(3)];
            s.extend(char::from_u32(r.n(top) as u32));
        } else {
            s.push_str(PIECES[r.n(PIECES.len())]);
        }
    }
    s
}

/// What the characters between two brackets say: ASCII ones but the space, in small letters.
fn says(inside: &[char]) -> String {
    inside.iter().filter(|c| c.is_ascii() && **c != ' ').map(|c| c.to_ascii_lowercase()).collect()
}

/// The marks in `cs`: where each opens and closes.
fn marks(cs: &[char]) -> Vec<(usize, usize)> {
    let mut out = vec![];
    for (i, _) in cs.iter().enumerate().filter(|(_, c)| **c == '[') {
        for (j, _) in cs.iter().enumerate().skip(i + 1).filter(|(_, c)| **c == ']') {
            if ["act", "check", "fyi", "state"].contains(&says(&cs[i + 1..j]).as_str()) {
                out.push((i, j));
            }
        }
    }
    out
}

fn in_path(cs: &[char], (i, j): (usize, usize)) -> bool {
    let word = cs[..i].iter().rposition(|c| !c.is_ascii_graphic()).map(|k| k + 1).unwrap_or(0);
    let on = match &cs[j + 1..] {
        [] => true,
        [c] => "/.-_".contains(*c),
        [c, d, ..] => "/.-_".contains(*c) && d.is_ascii_graphic(),
    };
    cs[word..i].contains(&'/') && on
}

/// The promise of `line`, and with `quoted` of what stands between the quotes of `quote_to`.
fn promised(shown: &str, max: usize, quoted: bool) {
    let cs: Vec<char> = shown.chars().collect();
    assert!(cs.len() <= max + 1, "{shown:?}");
    for c in &cs {
        assert!(!c.is_control() && !matches!(c, '\u{2028}' | '\u{2029}' | '\u{200b}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}'), "{shown:?}");
        assert!(!quoted || !matches!(c, '"' | '“' | '”' | '„' | '«' | '»' | '＂'), "{shown:?}");
    }
    for m in marks(&cs) {
        assert!(in_path(&cs, m), "a mark: {shown:?}");
        assert!(m.0 > 0 && cs[m.0 - 1] != ' ' && cs.get(m.1 + 1) != Some(&' '), "a mark by itself: {shown:?}");
    }
}

/// The same rules written with iterators, `replace` and `format!`, as `words.rs` had them before
/// they were proved.
fn reference(text: &str, max: usize, quoted: bool) -> String {
    let hidden = |c: &char| matches!(c, '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}');
    let all: String = text.trim().chars().filter(|c| !hidden(c)).map(|c| if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') { ' ' } else { c }).collect();
    let mut some: String = all.chars().take(max).collect();
    if all.chars().count() > max {
        some.push('…');
    }
    if quoted {
        some = some.replace(['"', '“', '”', '„', '«', '»', '＂'], "'");
    }
    let cs: Vec<char> = some.chars().collect();
    let mut out = cs.clone();
    for (i, j) in marks(&cs).into_iter().filter(|m| !in_path(&cs, *m)) {
        (out[i], out[j]) = ('(', ')');
    }
    let out: String = out.into_iter().collect();
    if quoted { format!("\"{out}\"") } else { out }
}

#[test]
fn anothers_words_cannot_pass_for_states() {
    let mut r = Rand(0x9e37_79b9_7f4a_7c15);
    let (mut kept, mut taken, mut bare) = (0, 0, 0);
    for _ in 0..300_000 {
        let t = text(&mut r);
        let max = [0, 1, 5, 20, 300][r.n(5)];
        let (l, q) = (line(&t, max), quote_to(&t, max));
        promised(&l, max, false);
        promised(q.strip_prefix('"').and_then(|q| q.strip_suffix('"')).unwrap_or_else(|| panic!("no quotes: {q:?}")), max, true);
        assert_eq!(l, reference(&t, max, false), "{t:?} {max}");
        assert_eq!(q, reference(&t, max, true), "{t:?} {max}");
        // a name is one word, or a quotation
        let word = l.chars().all(|c| c.is_ascii_graphic() && c != '"');
        assert_eq!(name(&t, max), if word { l.clone() } else { q.clone() }, "{t:?} {max}");
        bare += (word && !l.is_empty()) as usize;
        kept += marks(&l.chars().collect::<Vec<_>>()).len();
        taken += marks(&t.chars().collect::<Vec<_>>()).len();
    }
    assert!(kept > 1_000 && taken > 2 * kept, "the texts have marks of both kinds: {kept} kept of {taken}");
    assert!(bare > 10_000 && bare < 250_000, "the texts are names of both kinds: {bare}");
}
