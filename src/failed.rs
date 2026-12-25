//! What failed, as the output of a command says it: the tests by their names, the error in its own
//! words and the files it names. The exit code tells little: agents pipe their tests into `tail`, or
//! run them in a script of their own that goes on.

use crate::broken::{output, sums_up};
use crate::shell::{commands_in, reads, run, Command};
use serde_json::Value;

/// A test that failed. One of the two may be empty: cargo names no file, and `FAIL src/a.test.ts` no
/// test in it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Test {
    /// the file as the tool names it, or Go's package
    pub file: String,
    /// its name in the file: `TestCart::test_sum`, `cart::tests::sums`, `Cart › sums`
    pub name: String,
}

impl Test {
    /// Its own name: `test_sum` of `TestCart::test_sum`, `TestSum` of Go's `TestSum/empty`.
    pub fn leaf(&self) -> &str {
        let name = self.name.rsplit("::").next().unwrap_or(&self.name);
        if name.starts_with("Test") { name.split('/').next().unwrap_or(name) } else { name }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Failed {
    pub tests: Vec<Test>,
    /// the first line that says what went wrong; empty: none does
    pub error: String,
    /// the files that the output names with a line (`src/a.rs:12:5`)
    pub places: Vec<String>,
    /// the command failed, by its exit code or by what it says of itself
    pub sure: bool,
}

/// How many failed tests of one output are kept.
const TESTS: usize = 40;
const PLACES: usize = 12;
/// How many lines of one output are looked at.
const LINES: usize = 3_000;

/// Programs that show, move or look for something: what they print is no failure of theirs.
const SHOWS: &[&str] = &["cat", "sed", "grep", "egrep", "rg", "head", "tail", "less", "nl", "awk", "ls", "find", "wc", "sort", "uniq", "cut", "tr", "diff", "git", "gh", "echo", "printf", "cd", "pwd", "which", "type", "test", "[", "true", "false", "cp", "mv", "rm", "mkdir", "mktemp", "touch", "chmod", "ln", "export", "set", "source", ".", "sleep", "date", "tee", "xargs", "for", "done", "fi", "esac", "break", "continue", "exit", "wait", "kill", "jq", "tar", "file", "stat", "du", "df", "ps", "env", "uptime", "nproc", ""];

fn runs(c: &Command) -> bool {
    !SHOWS.contains(&run(&c.words).first().map(|w| crate::shell::base(w)).unwrap_or(""))
}

/// Whether a file holds what a command printed.
fn is_log(path: &str) -> bool {
    [".log", ".out", ".err"].iter().any(|e| path.ends_with(e)) || path.starts_with("/tmp/") && path.ends_with(".txt")
}

/// What a shell step says that failed. None: it ran nothing whose failure could show.
pub fn of(cmd: &str, cwd: &str, resp: &Value, root: &str) -> Option<Failed> {
    if resp["interrupted"] == true || !commands_in(cmd, cwd).iter().any(|(_, c)| runs(c)) && !reads(cmd).iter().any(|p| is_log(p)) {
        return None;
    }
    let out = output(resp);
    let exit = ["exit_code", "exitCode"].iter().find_map(|k| resp[*k].as_i64().or(resp["metadata"][*k].as_i64()));
    let mut f = read(&out, root);
    f.sure |= resp["error"].is_string() || exit.is_some_and(|n| n != 0) || resp["is_error"] == true;
    Some(f)
}

/// Where the lines begin that may say something of a failure: most of a long output says nothing of
/// the kind, and the hook waits for this. One pass, that stops at the few bytes such a word turns on.
fn telling(out: &str) -> Vec<usize> {
    const AT: [bool; 256] = {
        let mut at = [false; 256];
        let (bytes, mut i) = (b"\nFfrxkv", 0);
        while i < bytes.len() {
            at[bytes[i] as usize] = true;
            i += 1;
        }
        // (✕ ✖ × ● begin with these)
        at[0xe2] = true;
        at[0xc3] = true;
        at
    };
    let all = out.as_bytes();
    let around = |from: Option<usize>, word: &str| from.is_some_and(|f| all[f..].starts_with(word.as_bytes()));
    let begins = |at: usize| ["____", "E ", "make: ***", "npm ERR!", "ERROR", "rspec "].iter().any(|w| all[at..].starts_with(w.as_bytes()));
    let mut lines = Vec::new();
    let mut line = 0;
    if begins(0) {
        lines.push(0);
    }
    for (i, b) in all.iter().enumerate() {
        if !AT[*b as usize] {
            continue;
        }
        let tells = match b {
            b'\n' => {
                line = i + 1;
                begins(line)
            }
            b'F' => around(Some(i), "FAIL"),
            b'f' => around(Some(i), "fail") || around(i.checked_sub(4), "not found"),
            b'r' => around(Some(i), "rror"),
            b'x' => around(Some(i), "xception"),
            b'k' => around(i.checked_sub(5), "panicked") || around(i.checked_sub(5), "not ok"),
            b'v' => around(Some(i), "verflowed"),
            _ => ["✕", "✖", "×", "●"].iter().any(|m| around(Some(i), m)),
        };
        if tells && lines.last() != Some(&line) {
            lines.push(line);
            if lines.len() == LINES {
                break;
            }
        }
    }
    lines
}

/// The same from the output alone.
pub fn read(out: &str, root: &str) -> Failed {
    let mut f = Failed::default();
    // names that say less than others do: a file without its test, a test without its file
    let (mut files, mut headed, mut marked): (Vec<Test>, Vec<Test>, Vec<Test>) = Default::default();
    let (mut packages, mut summed): (usize, Option<String>) = (0, None);
    let inside = format!("{root}/");
    for at in telling(out) {
        let mut below = out[at..].lines();
        let line = below.next().unwrap_or("");
        let l = line.trim();
        if l.is_empty() || l.len() > 2_000 {
            continue;
        }
        f.sure |= sums_up(l);
        // (what a panic says stands in the next line)
        let panicked = l.ends_with(':') && (l.contains("' panicked at ") || l.starts_with("thread '") && l.contains(" panicked at "));
        if panicked && f.error.is_empty() {
            f.error = below.map(str::trim).find(|l| !l.is_empty()).filter(|l| !sums_up(l)).unwrap_or("").to_string();
        } else if let Some(said) = error(l, line).filter(|_| f.error.is_empty()) {
            f.error = said.to_string();
        }
        // `FAIL  shop/cart  0.2s` ends the tests of a Go package
        if let Some(package) = l.strip_prefix("FAIL\t").and_then(|r| r.split('\t').next()) {
            for t in &mut f.tests[packages..] {
                t.file = package.to_string();
            }
            packages = f.tests.len();
            continue;
        }
        let Some((kind, mut test)) = failing(l) else { continue };
        test.file = test.file.replace(&inside, "").trim_start_matches("./").to_string();
        test.name = crate::secrets::redact(&test.name);
        // (`AssertionError: 3 != 4`, after the name)
        if kind == Kind::Named && summed.is_none() {
            summed = l.split_once(" - ").map(|(_, e)| e.trim()).filter(|e| !e.ends_with("...") && e.contains(": ")).map(str::to_string);
        }
        let into = match kind {
            Kind::Named => &mut f.tests,
            Kind::File => &mut files,
            Kind::Head => &mut headed,
            Kind::Mark => &mut marked,
        };
        // (Go names the test before the case in it)
        if into.last().is_some_and(|t| t.file == test.file && test.name.strip_prefix(t.name.as_str()).is_some_and(|r| r.starts_with('/'))) {
            into.pop();
        }
        if into.len() < TESTS && !into.contains(&test) {
            into.push(test);
        }
    }
    if f.error.is_empty() {
        f.error = summed.unwrap_or_default();
    }
    if f.error.is_empty() && f.tests.is_empty() && files.is_empty() && headed.is_empty() && marked.is_empty() {
        return f;
    }
    for p in out.lines().filter_map(|l| place(l.trim())) {
        let p = p.replace(&inside, "");
        if !f.places.contains(&p) {
            f.places.push(p);
        }
        if f.places.len() == PLACES {
            break;
        }
    }
    if f.tests.is_empty() {
        f.tests = if marked.is_empty() { headed } else { marked };
        // (what a traceback says of the place is said of the one test above it)
        if let ([one], [place, ..]) = (&mut f.tests[..], &f.places[..]) {
            one.file = if one.file.is_empty() { place.clone() } else { std::mem::take(&mut one.file) };
        }
    }
    let known: Vec<String> = f.tests.iter().map(|t| t.file.clone()).collect();
    f.tests.extend(files.into_iter().filter(|t| !known.contains(&t.file)));
    f.sure |= !f.tests.is_empty();
    // `tests/test_cart.py:38: AssertionError`, all that is left of a test when only the errors are looked at
    if f.tests.is_empty() && f.sure {
        let of_error = out.lines().find_map(|l| Some(l.trim()).filter(|l| l.ends_with("Error") || l.ends_with("Exception")).and_then(place));
        f.tests.extend(of_error.map(|p| Test { file: p.replace(&inside, ""), name: String::new() }));
    }
    f.error = crate::reactor::clip(&crate::secrets::redact(&f.error.replace(&inside, "")), 200);
    f
}

/// How much a line says of the test it names.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Named,
    /// only the file
    File,
    /// the title above a traceback
    Head,
    /// the mark of a list that also has what passed
    Mark,
}

/// The test that a line says has failed.
fn failing(l: &str) -> Option<(Kind, Test)> {
    let named = |file: &str, name: &str| Some((Kind::Named, Test { file: file.into(), name: name.trim().into() }));
    let mark = |name: &str| Some((Kind::Mark, Test { file: String::new(), name: untimed(name).into() })).filter(|(_, t)| t.name.len() > 2);
    match l.as_bytes()[0] {
        b'F' | b'E' | b'S' => {
            // pytest, unittest, jest, vitest, and scripts that say it their way
            if let Some(rest) = ["FAIL: ", "ERROR: "].iter().find_map(|w| l.strip_prefix(w)) {
                if let Some((name, of)) = rest.strip_suffix(')').and_then(|r| r.split_once(" (")).filter(|(n, of)| one_word(n) && one_word(of) && of.contains('.')) {
                    let of = of.strip_suffix(name).map(|o| o.trim_end_matches('.')).unwrap_or(of);
                    return named("", &format!("{of}::{name}"));
                }
            }
            let word = ["SUBFAILED", "SUBFAIL", "FAILED", "FAIL", "ERROR"].iter().find(|w| l.starts_with(**w))?;
            let rest = &l[word.len()..];
            let said = rest.split(" - ").next().unwrap_or(rest);
            if let Some((file, name)) = id(said).filter(|_| rest.starts_with([' ', '(', '[', ':'])) {
                return named(file, name);
            }
            if *word == "ERROR" {
                let file = rest.strip_prefix(" collecting ").or(rest.strip_prefix(' ')).filter(|_| l.contains(".py"))?;
                return Some((Kind::File, Test { file: file.split_whitespace().next()?.into(), name: String::new() }));
            }
            if let Some(name) = rest.strip_prefix(": ").filter(|n| !n.starts_with('(')) {
                return named("", crate::reactor::clip(name, 100).trim_end_matches('…'));
            }
            let rest = rest.strip_prefix(' ')?.trim();
            let first = rest.split_whitespace().next()?;
            if let Some((_, name)) = rest.split_once(" > ").filter(|_| is_file(first)) {
                return named(first, untimed(name));
            }
            // `FAIL jq.test:39`, `FAILED tests/test_cart.py rc=1`
            match is_file(first) {
                true if first.rsplit(':').next().is_some_and(|n| n != first && n.bytes().all(|b| b.is_ascii_digit())) => named("", first),
                true => Some((Kind::File, Test { file: first.into(), name: String::new() })),
                false => None,
            }
        }
        b'-' => named("", untimed(l.strip_prefix("--- FAIL: ")?)),
        b'n' => mark(l.strip_prefix("not ok ")?.trim_start_matches(|c: char| c.is_ascii_digit() || c == ' ').strip_prefix("- ")?.split(" # ").next()?),
        b'_' => {
            let title = l.trim_matches('_').strip_prefix(' ')?.strip_suffix(' ')?;
            let name = title.split([' ', '[']).next().filter(|n| n.rsplit('.').next().is_some_and(|n| n.starts_with("test")))?;
            Some((Kind::Head, Test { file: String::new(), name: name.replace('.', "::") }))
        }
        b'[' => named("", untimed(l.strip_prefix("[  FAILED  ] ")?)).filter(|(_, t)| one_word(&t.name) && t.name.contains('.')),
        b'r' if l.starts_with("rspec ") => {
            let (at, name) = l["rspec ".len()..].split_once(" # ")?;
            named(at.rsplit_once(':').map_or(at, |x| x.0), name)
        }
        b't' if l.starts_with("test ") && l.ends_with(" FAILED") => named("", l["test ".len()..].split(" ... ").next()?.split(" - ").next()?),
        b't' if l.starts_with("thread '") && (l.contains(" panicked at ") || l.contains(" has overflowed its stack")) => {
            named("", l["thread '".len()..].split('\'').next().filter(|n| n.contains("::"))?)
        }
        // (● ✕ ✖ ×)
        0xe2 | 0xc3 => match l.strip_prefix("● ") {
            Some(title) => title.split_once(" › ").and_then(|_| named("", title)),
            None => mark(["✕ ", "✖ ", "× "].iter().find_map(|m| l.strip_prefix(m))?).filter(|(_, t)| !t.name.starts_with("failing tests")),
        },
        // `tests/a.py::test_x FAILED [ 10%]`, `CartTest > sums FAILED`
        _ => {
            let before = l.split(" FAILED").next().filter(|b| b.len() < l.len())?;
            match id(before) {
                Some((file, name)) => named(file, name),
                None => before.contains(" > ").then(|| named("", before)).flatten(),
            }
        }
    }
}

/// `tests/a.py::T::test_x[1-2]` in a text, without the values it ran with: its file and its name.
fn id(text: &str) -> Option<(&str, &str)> {
    let at = text.find("::")?;
    let from = text[..at].rfind(char::is_whitespace).map_or(0, |i| i + 1);
    let whole = text[from..].split(|c: char| c.is_whitespace() || c == '[').next()?.trim_end_matches([',', ':', '.']);
    let (file, name) = whole.split_once("::")?;
    if name.is_empty() || file.is_empty() {
        return None;
    }
    Some(if is_file(file) { (file, name) } else { ("", whole) })
}

fn one_word(w: &str) -> bool {
    !w.is_empty() && w.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.'))
}

/// Whether a word is a file's name, perhaps with a line: `src/a.ts`, `jq.test:39`.
fn is_file(w: &str) -> bool {
    let name = w.rsplit('/').next().unwrap_or(w).split(':').next().unwrap_or("");
    name.split_once('.').is_some_and(|(stem, ext)| !stem.is_empty() && ext.starts_with(|c: char| c.is_ascii_alphabetic())) && w.bytes().all(|b| b.is_ascii_graphic()) && !w.contains(['(', ')', '=', '"', '\'', ','])
}

/// A name without the time it took: `sums (5 ms)`, `sums 5ms`, `TestSum (0.00s)`.
fn untimed(name: &str) -> &str {
    let name = name.trim();
    let time = |w: &str| w.trim_matches(['(', ')']).trim_end_matches("ms").trim_end_matches('s').parse::<f64>().is_ok();
    match name.rsplit_once(' ') {
        Some((n, w)) if w == "ms)" => n.rsplit_once(" (").map_or(name, |x| x.0),
        Some((n, w)) if w.ends_with(['s', ')']) && time(w) => n.trim_end(),
        _ => name,
    }
}

/// The error that a line says. `whole`: the line with what stands before it.
fn error<'a>(l: &'a str, whole: &str) -> Option<&'a str> {
    const NOT: &[&str] = &["failed to push", "aborting due to", "could not compile", "test failed, to rerun", "process didn't exit"];
    let said = |e: &'a str| Some(e.trim()).filter(|e| !NOT.iter().any(|n| e.contains(n)));
    if let Some(e) = l.strip_prefix("E ") {
        return said(e).filter(|e| e.contains("Error") || e.contains("Exception") || e.starts_with("assert"));
    }
    if !(l.contains("rror") || l.contains("xception") || l.contains("not found") || l.contains("overflowed")) {
        return None;
    }
    if l.starts_with("error[") || l.starts_with("error: ") || l.starts_with("fatal error: ") {
        return said(l);
    }
    // `src/a.ts(3,1): error TS2304: …`, `a.c:3:5: error: …`
    if let Some(at) = l.find(": error").filter(|at| l[*at..].starts_with(": error: ") || l[*at..].starts_with(": error TS")) {
        return said(&l[at + 2..]);
    }
    if l.starts_with("thread '") && l.ends_with("has overflowed its stack") {
        return Some("has overflowed its stack");
    }
    // `bash: line 3: ruff: command not found`, `sh: 1: vitest: not found`
    if let Some(before) = l.strip_suffix(": command not found").or(l.strip_suffix(": not found").filter(|_| l.starts_with("sh: ") || l.starts_with("/bin/"))) {
        let program = before.rsplit(": ").next()?.len();
        return Some(&l[before.len() - program..]);
    }
    if let Some(e) = l.strip_prefix("npm error ").or(l.strip_prefix("npm ERR! ")) {
        return said(e).filter(|e| e.contains(": ") && !e.starts_with("A complete log"));
    }
    // `shop.errors.ParseError: …` where a line begins (the code around it is indented)
    let (name, _) = l.split_once(": ").filter(|(n, _)| !whole.starts_with([' ', '\t']) && one_word(n))?;
    (name.ends_with("Error") || name.ends_with("Exception")).then(|| said(l)).flatten()
}

/// The file that a line names with a place in it.
fn place(l: &str) -> Option<String> {
    let path = if let Some(at) = l.strip_prefix("--> ") {
        at.split(':').next()?
    } else if let Some(at) = l.strip_prefix("File \"") {
        at.split('"').next()?
    } else if l.starts_with("thread '") {
        l.split_once(" panicked at ")?.1.split(':').next()?
    } else {
        // `tests/a.py:38: AssertionError`, `src/a.ts(3,1): error`, `at sum (src/a.js:3:1)`
        let word = if l.starts_with("at ") { l.rsplit([' ', '(']).next()? } else { l.split_whitespace().next()? };
        let end = word.find([':', '('])?;
        word[end + 1..].starts_with(|c: char| c.is_ascii_digit()).then_some(&word[..end])?
    };
    Some(path.trim_start_matches("./").to_string()).filter(|p| is_file(p))
}

/// The tests that an output says have passed: file and name.
pub fn passed(out: &str) -> impl Iterator<Item = (&str, &str)> {
    out.lines().filter_map(|l| {
        let l = l.trim();
        if let Some(name) = l.strip_prefix("--- PASS: ").or(l.strip_prefix("✓ ")).or(l.strip_prefix("✔ ")) {
            return Some(("", untimed(name)));
        }
        if let Some(name) = l.strip_prefix("test ") {
            return name.strip_suffix(" ... ok").map(|n| ("", n));
        }
        // `tests/a.py::T::test_x PASSED [ 50%]`
        let (test, how) = l.split_once(' ')?;
        how.trim_start().starts_with("PASSED").then(|| id(test)).flatten()
    })
}

/// An error without what differs from run to run and from machine to machine: numbers, folders and
/// long values. The names in it stay, or every missing module would be the same failure.
pub fn masked(error: &str) -> String {
    let (mut out, mut word) = (String::new(), String::new());
    let mut rest = error.chars().peekable();
    let mut before = ' ';
    while let Some(c) = rest.next() {
        if matches!(c, '\'' | '"' | '`') && !before.is_alphanumeric() {
            let ahead: String = rest.clone().collect();
            if let Some(value) = ahead.split_once(c).map(|x| x.0) {
                push(&mut out, &mut word);
                let long = value.contains(char::is_whitespace) || value.chars().count() > 40;
                out.push(c);
                if long { out.push('…') } else { push(&mut out, &mut value.to_string()) }
                out.push(c);
                rest.by_ref().take(value.chars().count()).for_each(drop);
                before = rest.next().unwrap_or(' ');
                continue;
            }
        }
        before = c;
        if c.is_whitespace() || matches!(c, '(' | ')' | ',' | '=' | '[' | ']') {
            push(&mut out, &mut word);
            out.push(if c.is_whitespace() { ' ' } else { c });
        } else {
            word.push(c);
        }
    }
    push(&mut out, &mut word);
    crate::reactor::clip(&out, 160)
}

/// One word of an error, masked.
fn push(out: &mut String, word: &mut String) {
    let w = std::mem::take(word);
    let w = w.rsplit('/').next().filter(|n| !n.is_empty()).unwrap_or(&w);
    let mut before = ' ';
    let mut chars = w.chars().peekable();
    while let Some(c) = chars.next() {
        // (`utf8` and `E0432` are names)
        if c.is_ascii_digit() && !before.is_alphanumeric() && before != '_' {
            while chars.next_if(|n| n.is_ascii_alphanumeric() || *n == '.' || *n == ':').is_some() {}
            out.push('N');
            before = 'N';
        } else {
            out.push(c);
            before = c;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tests(out: &str) -> Vec<String> {
        read(out, "/w").tests.iter().map(|t| format!("{}|{}", t.file, t.name)).collect()
    }

    #[test]
    fn the_failed_tests_of_the_common_tools_are_read() {
        for (out, want) in [
            ("tests/test_gen.py:38: AssertionError\n=== short test summary info ===\nSUBFAILED(dialect=<D.X: ''>) tests/test_gen.py::TestGen::test_memory\n1 failed, 10 passed in 1.5s", "tests/test_gen.py|TestGen::test_memory"),
            ("FAILED tests/a.py::test_x[1 - 2-b] - AssertionError: assert 1 == 2", "tests/a.py|test_x"),
            ("SUBFAILED[tsql] tests/a.py::T::test_y", "tests/a.py|T::test_y"),
            ("tests/a.py::T::test_x FAILED       [ 10%]\ntests/a.py::T::test_z PASSED       [ 20%]", "tests/a.py|T::test_x"),
            ("ERROR tests/b.py - ModuleNotFoundError: No module named 'x'", "tests/b.py|"),
            ("____ TestGen.test_memory (dialect='') ____\n\n    def test_memory(self):\n>       self.assertLess(a, 1024)\nE       AssertionError: 1989 not less than 1024\n\n/w/tests/test_gen.py:38: AssertionError", "tests/test_gen.py|TestGen::test_memory"),
            ("E   AssertionError: 1989 not less than 1024\ntests/test_gen.py:38: AssertionError\n1 failed, 10 passed in 1.50s", "tests/test_gen.py|"),
            ("FAIL: test_sum (tests.cart.CartTest.test_sum)\nFAILED (failures=1)", "|tests.cart.CartTest::test_sum"),
            ("ERROR: test_sum (tests.cart.CartTest)", "|tests.cart.CartTest::test_sum"),
            ("test cart::tests::sums ... FAILED\ntest cart::tests::adds ... ok\nthread 'cart::tests::sums' (12) panicked at src/cart.rs:4:9:\nassertion failed", "|cart::tests::sums"),
            ("thread 'json::tests::depth' has overflowed its stack", "|json::tests::depth"),
            ("    --- FAIL: TestSum/empty (0.00s)\nFAIL\nFAIL\tshop/cart\t0.2s", "shop/cart|TestSum/empty"),
            ("--- FAIL: TestSum (0.00s)\n    --- FAIL: TestSum/empty (0.00s)\nFAIL\tshop/cart\t0.2s", "shop/cart|TestSum/empty"),
            ("FAIL src/cart.test.js\n  ● Cart › sums the total\n  ✕ sums the total (5 ms)", "|Cart › sums the total,src/cart.test.js|"),
            (" FAIL  src/cart.test.ts > Cart > sums 12ms", "src/cart.test.ts|Cart > sums"),
            ("  ✕ sums the total (5 ms)\n  ✓ adds (1 ms)", "|sums the total"),
            ("ok 1 - adds\nnot ok 2 - sums # TODO", "|sums"),
            ("rspec ./spec/cart_spec.rb:12 # Cart sums", "spec/cart_spec.rb|Cart sums"),
            ("[ RUN      ] Cart.Sums\n[  FAILED  ] Cart.Sums (0 ms)\n[  FAILED  ] 1 test, listed below:", "|Cart.Sums"),
            ("CartTest > sums() FAILED", "|CartTest > sums()"),
            ("FAIL jq.test:39\nFAIL: -e: across inputs\n79 passed, 1 failed", "|jq.test:39,|-e: across inputs"),
            ("FAILED tests/test_gen.py rc=1", "tests/test_gen.py|"),
        ] {
            assert_eq!(tests(out).join(",").replace("./", ""), want, "{out}");
        }
    }

    #[test]
    fn what_no_test_says_is_none() {
        for out in ["FAILED at a9c9dfb:", "CHECK FAILED", "FAIL", "FAILED:", "FAILED (failures=1)", "test result: ok. 5 passed; 0 failed", "  if result == TrieResult.FAILED:", "● Console", "ERROR: something is wrong", "make sums FAILED it", "Error: 3 problems"] {
            assert_eq!(tests(out), Vec::<String>::new(), "{out}");
        }
    }

    #[test]
    fn the_error_is_the_first_that_says_something() {
        for (out, want) in [
            ("    except ValueError: x\nTraceback (most recent call last):\n  File \"/w/src/a.py\", line 3, in f\nshop.errors.ParseError: no 'price' in line 3", "shop.errors.ParseError: no 'price' in line 3"),
            ("error[E0432]: unresolved import `crate::json::Flags`\n --> src/cli.rs:9:31\nerror: could not compile `jq`", "error[E0432]: unresolved import `crate::json::Flags`"),
            ("thread 'a::b' panicked at src/a.rs:4:9:\nassertion `left == right` failed\n  left: 1", "assertion `left == right` failed"),
            ("thread 'a::b' panicked at src/a.rs:4:9:\ntest result: FAILED. 3 passed; 1 failed", ""),
            ("src/a.ts(3,1): error TS2304: Cannot find name 'x'.", "error TS2304: Cannot find name 'x'."),
            ("/bin/bash: line 63: ruff: command not found", "ruff: command not found"),
            ("npm error Missing script: \"lint\"", "Missing script: \"lint\""),
            ("error: failed to push some refs to '.'", ""),
            ("FAILED t.py::a - KeyError: 'x'", "KeyError: 'x'"),
            ("FAILED t.py::a - AssertionErr...", ""),
        ] {
            assert_eq!(read(out, "/w").error, want, "{out}");
        }
    }

    #[test]
    fn what_differs_from_run_to_run_is_masked() {
        for (a, b, one) in [
            ("AssertionError: 1989 not less than 1024", "AssertionError: 1262 not less than 1024", true),
            ("FileNotFoundError: '/tmp/a1/x.json'", "FileNotFoundError: '/tmp/b2/x.json'", true),
            ("ModuleNotFoundError: No module named 'pytz'", "ModuleNotFoundError: No module named 'duckdb'", false),
            ("AssertionError: 'SELECT a FROM t' != 'SELECT b FROM t'", "AssertionError: 'SELECT c FROM t' != 'SELECT d FROM t'", true),
            ("timeout after 5.2s at 0x7f3a", "timeout after 11s at 0x9", true),
            ("error[E0432]: x", "error[E0433]: x", false),
        ] {
            assert_eq!(masked(a) == masked(b), one, "{} / {}", masked(a), masked(b));
        }
        assert_eq!(masked("AssertionError: 1989 not less than 1024"), "AssertionError: N not less than N");
        assert_eq!(masked("don't open /home/me/shop/a.py:12, it's 'a b'"), "don't open a.py:N, it's '…'");
    }

    #[test]
    fn what_only_shows_a_text_has_not_failed() {
        let said = |cmd: &str| of(cmd, "/w", &serde_json::json!({"stdout": "FAILED tests/a.py::test_x - KeyError: 'x'"}), "/w").map(|f| f.tests.len());
        for cmd in ["cat tests/out.md", "git log -3", "grep -rn FAILED docs | head", "sed -n 1,9p notes.txt"] {
            assert_eq!(said(cmd), None, "{cmd}");
        }
        for cmd in ["pytest | tail -3", "bash /tmp/check.sh", "./check", "for f in a b; do python -m pytest $f; done", "ls | xargs -I{} sh -c 'python -m pytest {}'", "tail -30 /tmp/run.log", "make test"] {
            assert_eq!(said(cmd), Some(1), "{cmd}");
        }
    }
}
