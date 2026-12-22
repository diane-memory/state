//! Secrets never enter the log. Agents paste tokens into shell commands (`curl -H "Authorization:
//! Bearer …"`, `export OPENAI_API_KEY=…`), prompts and error messages, and State records the first
//! line of each. Everything State keeps from an agent's own text passes through `redact` first, on
//! the agent's machine, so a secret is neither stored locally nor sent to a team server.
//!
//! `redact` scans the text's bytes, with no regular expressions, so that it can be proved: in
//! Rattle (`verified/guarantees/redaction`), `covered` marks exactly the bytes of the secrets of
//! the known formats, and `assemble` replaces each run of marked bytes with `[redacted]` and keeps
//! every other byte. What `covered` scans is the text as `reading` gives it, with Unicode spaces
//! and the two non-ASCII letters that case-fold to ASCII ones read as ASCII (tested on every
//! character, not proved). `src/secrets_test.rs` checks that the copy there is this one, character
//! for character, and compares `redact` with the regular expressions it replaced.

/// The text with credentials replaced by `[redacted]`: known token formats, authorization headers,
/// passwords in URLs, private key blocks, `NAME=value` and `--flag value` pairs whose name says
/// secret, and long random-looking strings. Ordinary text, paths, ids and git hashes pass unchanged.
pub fn redact(s: &str) -> String {
    if s.is_empty() {
        return String::new();
    }
    // a secret starts and ends next to an ASCII byte or at an end of the text, so what is kept is
    // whole characters
    String::from_utf8_lossy(&assemble(s.as_bytes(), &hidden(s))).into_owned()
}

/// A line of a file's public API, with the values written into it redacted: `key = 'sk_…'`. What
/// is outside quotes stays, since `password: string` there is a type and no password.
pub fn redact_signature(code: &str) -> String {
    let mut out = String::with_capacity(code.len());
    let mut rest = code;
    // what a route answers is values, not types: `{ password: '…' }`, `{"password": "…"}`
    let answer = code.starts_with("answer ");
    let mut last = ""; // the string before this one
    while let Some(open) = rest.find(['\'', '"', '`']) {
        let quote = &rest[open..open + 1];
        let (before, value) = (&rest[..open], &rest[open + 1..]);
        // (a quote after a backslash is part of the value)
        let mut escaped = false;
        let ends = |c: char| {
            let real = !escaped;
            escaped = real && c == '\\';
            real && quote.starts_with(c)
        };
        let Some(end) = value.find(ends) else {
            if answer {
                // cut off inside a string, which may be a key
                out.push_str(before);
                out.push_str(&redact(&rest[open..]));
                return out;
            }
            break;
        };
        // the parameter a default value is for tells as much as the value: `password = '…'`
        let name = before.trim_end().strip_suffix(|c| c == '=' || answer && c == ':').map(|b| b.rsplit([',', '(', '{', ';', '|']).next().unwrap_or(b).trim_start()).map(|b| b.split(|c: char| !c.is_alphanumeric() && c != '_').next().unwrap_or(b)).unwrap_or("");
        let name = if answer && before.trim() == ":" { last } else { name };
        let value = &value[..end];
        let hidden = redact(value) != value || !name.is_empty() && !value.is_empty() && !redact(&format!("{name}={value}")).ends_with(value);
        out.push_str(before);
        out.push_str(quote);
        out.push_str(if hidden { "[redacted]" } else { value });
        out.push_str(quote);
        last = value;
        rest = &rest[open + 2 + end..];
    }
    out.push_str(rest);
    out
}

/// The parameters of a call that name a folder, a file, a branch or another resource, or an agent,
/// which goes by its folder's name.
const NAMES: &[&str] = &["cwd", "resources", "resource", "anchors", "scope", "from", "to", "worktree", "branch", "id", "agent", "agents", "about", "assignee", "as"];

/// The parameters of a call, redacted in place. A name that only looks random stays: hooks report
/// files and folders as they are, and `migrations/20261222120000_AddTenantToTheLoginForm.sql` under
/// another name than its own was a lock on nothing.
pub fn redact_json(p: &mut serde_json::Value) {
    fn all(v: &mut serde_json::Value, name: bool) {
        match v {
            serde_json::Value::String(s) if name && !formats(&reading(s).0).contains(&true) => {}
            serde_json::Value::String(s) => *s = redact(s),
            serde_json::Value::Array(a) => a.iter_mut().for_each(|v| all(v, name)),
            serde_json::Value::Object(o) => o.values_mut().for_each(|v| all(v, name)),
            _ => {}
        }
    }
    match p {
        serde_json::Value::Object(o) => o.iter_mut().for_each(|(k, v)| all(v, NAMES.contains(&k.as_str()))),
        v => all(v, false),
    }
}

// ---------------------------------------------------------------- the scanner, as proved

/// What each secret is replaced with.
pub const MARK: &[u8] = b"[redacted]";

/// How many rules `span` knows: the 33 key formats of `token`, a JSON web token, a `Bearer` token, an
/// `Authorization` value, a password in a URL, a value named by each of the 17 words of `keyword`,
/// a `--flag` value for each of the 8 words of `flag_word`, and a private key block. Long
/// random-looking words come after them (`covered`).
pub const RULES: usize = 63;

// The classes of bytes the formats are made of, by number (`is`).
/// `[A-Za-z0-9_]`
pub const WORD: u8 = 0;
/// `[A-Za-z0-9]`
pub const ALNUM: u8 = 1;
/// `[A-Za-z0-9_-]`
pub const URLSAFE: u8 = 2;
/// `[0-9A-Z]`
pub const UPPERNUM: u8 = 3;
/// `[A-Za-z0-9-]`
pub const ALNUMDASH: u8 = 4;
/// `[A-Za-z0-9_.-]`
pub const DOTTED: u8 = 5;
/// `[A-Za-z0-9._~+/=-]`, and `ſ` and `K` (read as 254 and 253): a token, in any case
pub const BEARER: u8 = 6;
/// `[A-Za-z0-9_+/=-]`
pub const RANDOM: u8 = 7;
/// `[A-Z ]`
pub const PEM: u8 = 8;
/// ASCII white space: `[\t\n\x0B\x0C\r ]`
pub const SPACE: u8 = 9;
/// Not white space, `"`, `'`, `,` or `;`
pub const AUTHVAL: u8 = 10;
/// Not white space, `:`, `/` or `@`
pub const USER: u8 = 11;
/// Not white space, `@` or `/`
pub const PASS: u8 = 12;
/// Not white space, `"`, `'`, `,`, `;`, `&`, `|` or `)`
pub const VALUE: u8 = 13;
/// Not white space, `"` or `'`
pub const FLAGVAL: u8 = 14;
/// `[A-Za-z0-9_.-]`, and `ſ` and `K` (read as 254 and 253): a name, in any case
pub const NAME: u8 = 15;

/// Whether the byte `c` is in the class `class`.
pub fn is(class: u8, c: u8) -> bool {
    let digit = c >= b'0' && c <= b'9';
    let upper = c >= b'A' && c <= b'Z';
    let letter = upper || (c >= b'a' && c <= b'z');
    let space = c == b' ' || (c >= 9 && c <= 13);
    let quote = c == b'"' || c == b'\'';
    if class == WORD {
        digit || letter || c == b'_'
    } else if class == ALNUM {
        digit || letter
    } else if class == URLSAFE {
        digit || letter || c == b'_' || c == b'-'
    } else if class == UPPERNUM {
        digit || upper
    } else if class == ALNUMDASH {
        digit || letter || c == b'-'
    } else if class == DOTTED {
        digit || letter || c == b'_' || c == b'.' || c == b'-'
    } else if class == BEARER {
        digit || letter || c == b'.' || c == b'_' || c == b'~' || c == b'+' || c == b'/' || c == b'=' || c == b'-' || c == 253 || c == 254
    } else if class == RANDOM {
        digit || letter || c == b'_' || c == b'+' || c == b'/' || c == b'=' || c == b'-'
    } else if class == PEM {
        upper || c == b' '
    } else if class == SPACE {
        space
    } else if class == AUTHVAL {
        !space && !quote && c != b',' && c != b';'
    } else if class == USER {
        !space && c != b':' && c != b'/' && c != b'@'
    } else if class == PASS {
        !space && c != b'@' && c != b'/'
    } else if class == VALUE {
        !space && !quote && c != b',' && c != b';' && c != b'&' && c != b'|' && c != b')'
    } else if class == FLAGVAL {
        !space && !quote
    } else {
        digit || letter || c == b'_' || c == b'.' || c == b'-' || c == 253 || c == 254
    }
}

/// Whether `b` has the byte `c` at `i`.
pub fn at(b: &[u8], i: usize, c: u8) -> bool {
    i < b.len() && b[i] == c
}

/// Whether `b` has a quote at `i`.
pub fn quote_at(b: &[u8], i: usize) -> bool {
    at(b, i, b'"') || at(b, i, b'\'')
}

/// Past a quote at `i`, if there is one.
pub fn unquote(b: &[u8], i: usize) -> usize {
    if quote_at(b, i) {
        i + 1
    } else {
        i
    }
}

/// Whether a word may start at `i`: the byte before isn't in `WORD`, nor one of the bytes a letter
/// or digit beyond ASCII reads as (253 to 255, `reading`).
pub fn bound(b: &[u8], i: usize) -> bool {
    i == 0 || !(is(WORD, b[i - 1]) || b[i - 1] >= 253)
}

/// The byte `c` as text in any case matches it: a capital letter as its lower case, and `ſ` and
/// `K` (254 and 253) as `s` and `k`.
pub fn fold(c: u8) -> u8 {
    if c >= b'A' && c <= b'Z' {
        c + 32
    } else if c == 254 {
        b's'
    } else if c == 253 {
        b'k'
    } else {
        c
    }
}

/// Whether `word` is in `b` at `i`. With `any_case`, as `fold` reads `b` (`word` is in lower case).
pub fn starts(b: &[u8], i: usize, word: &[u8], any_case: bool) -> bool {
    if i > b.len() || b.len() - i < word.len() {
        return false;
    }
    let mut k = 0;
    while k < word.len() {
        let c = if any_case { fold(b[i + k]) } else { b[i + k] };
        if c != word[k] {
            return false;
        }
        k += 1;
    }
    true
}

/// Where the run of bytes of `class` that starts at `i` ends.
pub fn run(b: &[u8], i: usize, class: u8) -> usize {
    let mut k = i;
    while k < b.len() && is(class, b[k]) {
        k += 1;
    }
    k
}

/// A key of a known format at `i`: `word` at the start of a word, then at least `least` bytes of
/// `class` (with `exact`, those `least` bytes only). Its end, or `i` if there is none.
pub fn prefixed(b: &[u8], i: usize, word: &[u8], class: u8, least: usize, exact: bool) -> usize {
    if !bound(b, i) || !starts(b, i, word, false) {
        return i;
    }
    let e = run(b, i + word.len(), class);
    if e - (i + word.len()) < least {
        i
    } else if exact {
        i + word.len() + least
    } else {
        e
    }
}

/// A JSON web token at `i`: `eyJ` at the start of a word, 8 or more bytes of `URLSAFE`, `.eyJ`, 8
/// or more, `.`, and 8 or more. Its end, or `i`.
pub fn jwt(b: &[u8], i: usize) -> usize {
    if !bound(b, i) || !starts(b, i, b"eyJ", false) {
        return i;
    }
    let a = run(b, i + 3, URLSAFE);
    if a - (i + 3) < 8 || !starts(b, a, b".eyJ", false) {
        return i;
    }
    let c = run(b, a + 4, URLSAFE);
    if c - (a + 4) < 8 || !at(b, c, b'.') {
        return i;
    }
    let e = run(b, c + 1, URLSAFE);
    if e - (c + 1) >= 8 {
        e
    } else {
        i
    }
}

/// `Bearer` (any case), white space, then at least 8 bytes of `BEARER`: those.
pub fn bearer(b: &[u8], i: usize) -> (usize, usize) {
    if !bound(b, i) || !starts(b, i, b"bearer", true) {
        return (i, i);
    }
    let p = run(b, i + 6, SPACE);
    let e = run(b, p, BEARER);
    if p > i + 6 && e - p >= 8 {
        (p, e)
    } else {
        (i, i)
    }
}

/// `Authorization` (any case), `:` or `=`, maybe a quote, then the value: past a scheme (`Bearer`,
/// `Basic`, `token`, `bot`) if one is there and a value follows it.
pub fn auth(b: &[u8], i: usize) -> (usize, usize) {
    if !bound(b, i) || !starts(b, i, b"authorization", true) {
        return (i, i);
    }
    let a = run(b, i + 13, SPACE);
    if !at(b, a, b':') && !at(b, a, b'=') {
        return (i, i);
    }
    let d = run(b, unquote(b, run(b, a + 1, SPACE)), SPACE);
    let mut j = 0;
    while j < 4 {
        let w = scheme(j);
        if starts(b, d, w, true) {
            let t = run(b, d + w.len(), SPACE);
            let e = run(b, t, AUTHVAL);
            if e > t {
                return (t, e);
            }
        }
        j += 1;
    }
    (d, run(b, d, AUTHVAL))
}

/// `://`, a user name, `:`, then the password, which `@` ends: the password.
pub fn url(b: &[u8], i: usize) -> (usize, usize) {
    if !starts(b, i, b"://", false) {
        return (i, i);
    }
    let u = run(b, i + 3, USER);
    if u == i + 3 || !at(b, u, b':') {
        return (i, i);
    }
    let e = run(b, u + 1, PASS);
    if e > u + 1 && at(b, e, b'@') {
        (u + 1, e)
    } else {
        (i, i)
    }
}

/// `word` (any case) in a name (`DB_PASSWORD`, `"client_secret"`), `=` or `:`, then at least 3
/// bytes of `VALUE`, maybe quoted: those.
pub fn named(b: &[u8], i: usize, word: &[u8]) -> (usize, usize) {
    if !starts(b, i, word, true) {
        return (i, i);
    }
    let s = run(b, unquote(b, run(b, i + word.len(), NAME)), SPACE);
    if !at(b, s, b'=') && !at(b, s, b':') {
        return (i, i);
    }
    let p = unquote(b, run(b, s + 1, SPACE));
    let e = run(b, p, VALUE);
    if e - p >= 3 {
        (p, e)
    } else {
        (i, i)
    }
}

/// `--`, `word` (any case), `=` or a space, then a value, maybe quoted: the value.
pub fn flag(b: &[u8], i: usize, word: &[u8]) -> (usize, usize) {
    if !starts(b, i, b"--", false) || !starts(b, i + 2, word, true) {
        return (i, i);
    }
    let j = i + 2 + word.len();
    if !at(b, j, b'=') && !at(b, j, b' ') {
        return (i, i);
    }
    let p = unquote(b, j + 1);
    let e = run(b, p, FLAGVAL);
    if e > p {
        (p, e)
    } else {
        (i, i)
    }
}

/// `word`, a run of `PEM` that ends with `PRIVATE KEY`, then `-----`: its end, or `i`.
pub fn armor(b: &[u8], i: usize, word: &[u8]) -> usize {
    if !starts(b, i, word, false) {
        return i;
    }
    let r = run(b, i + word.len(), PEM);
    if r - (i + word.len()) >= 11 && starts(b, r - 11, b"PRIVATE KEY-----", false) {
        r + 5
    } else {
        i
    }
}

/// A private key block at `i`, from its `-----BEGIN … PRIVATE KEY-----` to the end of the first
/// `-----END … PRIVATE KEY-----` after it, or to the end of the text: its end, or `i`.
pub fn pem(b: &[u8], i: usize) -> usize {
    let h = armor(b, i, b"-----BEGIN ");
    if h == i {
        return i;
    }
    let mut f = h;
    while f < b.len() {
        let e = armor(b, f, b"-----END ");
        if e > f {
            return e;
        }
        f += 1;
    }
    b.len()
}

/// The first byte from `i` on, before `to`, that is between `lo` and `hi`: where it is, or `to`.
pub fn next(b: &[u8], i: usize, to: usize, lo: u8, hi: u8) -> usize {
    let mut k = i;
    while k < to && !(b[k] >= lo && b[k] <= hi) {
        k += 1;
    }
    k
}

/// Whether the bytes from `from` to `to` look random: an upper and a lower case letter, 3 digits,
/// and 32 bytes in a row with no `/` (so that a path of short names doesn't count).
pub fn looks_random(b: &[u8], from: usize, to: usize) -> bool {
    if next(b, from, to, b'A', b'Z') == to || next(b, from, to, b'a', b'z') == to {
        return false;
    }
    let one = next(b, from, to, b'0', b'9');
    if one == to {
        return false;
    }
    let two = next(b, one + 1, to, b'0', b'9');
    if two == to || next(b, two + 1, to, b'0', b'9') == to {
        return false;
    }
    // each part between two `/`, until one is 32 bytes long
    let mut q = from;
    while q < to {
        let e = next(b, q, to, b'/', b'/');
        if e - q >= 32 {
            return true;
        }
        q = e + 1;
    }
    false
}

/// Whether the byte at `k` is of `RANDOM` and no format took it (`taken`).
pub fn free(b: &[u8], taken: &[bool], k: usize) -> bool {
    k < b.len() && is(RANDOM, b[k]) && !taken[k]
}

/// A word of `RANDOM` that no format took, that starts at `i`, 32 bytes or more, and looks random
/// (most such words are keys; hex hashes and UUIDs are lower case): its end, or `i`.
pub fn random(b: &[u8], taken: &[bool], i: usize) -> usize {
    if i > 0 && free(b, taken, i - 1) {
        return i;
    }
    let mut e = i;
    while free(b, taken, e) {
        e += 1;
    }
    if e - i >= 32 && looks_random(b, i, e) {
        e
    } else {
        i
    }
}

/// The bytes the rule `rule` takes for a secret at `i`, from the first to the one past the last.
pub fn span(b: &[u8], i: usize, rule: usize) -> (usize, usize) {
    if rule < 33 {
        let (word, class, least, exact) = token(rule);
        (i, prefixed(b, i, word, class, least, exact))
    } else if rule == 33 {
        (i, jwt(b, i))
    } else if rule == 34 {
        bearer(b, i)
    } else if rule == 35 {
        auth(b, i)
    } else if rule == 36 {
        url(b, i)
    } else if rule < 54 {
        named(b, i, keyword(rule - 37))
    } else if rule < 62 {
        flag(b, i, flag_word(rule - 54))
    } else {
        (i, pem(b, i))
    }
}

/// Marks the bytes from `from` to `to`.
pub fn mark(m: &mut Vec<bool>, from: usize, to: usize) {
    let mut k = from;
    while k < to {
        m[k] = true;
        k += 1;
    }
}

/// Which bytes of `b` are a secret's of a known format: one mark per byte.
pub fn formats(b: &[u8]) -> Vec<bool> {
    let mut m: Vec<bool> = Vec::new();
    let mut k = 0;
    while k < b.len() {
        m.push(false);
        k += 1;
    }
    let mut rule = 0;
    while rule < RULES {
        let mut i = 0;
        while i < b.len() {
            let (from, to) = span(b, i, rule);
            mark(&mut m, from, to);
            i += 1;
        }
        rule += 1;
    }
    m
}

/// Which bytes of `b` are a secret's: those of `formats`, and the long random-looking words of the
/// rest. One mark per byte.
pub fn covered(b: &[u8]) -> Vec<bool> {
    let taken = formats(b);
    let mut m: Vec<bool> = Vec::new();
    let mut k = 0;
    while k < b.len() {
        m.push(taken[k]);
        k += 1;
    }
    let mut i = 0;
    while i < b.len() {
        let e = random(b, &taken, i);
        mark(&mut m, i, e);
        i += 1;
    }
    m
}

/// `b` with each run of marked bytes replaced by `MARK`, and every other byte kept.
pub fn assemble(b: &[u8], m: &[bool]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let mut k = 0;
    while k < b.len() {
        if !m[k] {
            out.push(b[k]);
        } else if k == 0 || !m[k - 1] {
            let mut j = 0;
            while j < MARK.len() {
                out.push(MARK[j]);
                j += 1;
            }
        }
        k += 1;
    }
    out
}

/// The `j`-th key format: its prefix, the class of what follows, how many of those at least, and
/// whether exactly that many.
pub fn token(j: usize) -> (&'static [u8], u8, usize, bool) {
    match j {
        0 => (b"sk-ant-", URLSAFE, 16, false),
        1 => (b"sk-", URLSAFE, 20, false),
        2 => (b"sk-proj-", URLSAFE, 20, false),
        3 => (b"sk-live-", URLSAFE, 20, false),
        4 => (b"sk-test-", URLSAFE, 20, false),
        5 => (b"sk_live_", ALNUM, 16, false),
        6 => (b"sk_test_", ALNUM, 16, false),
        7 => (b"rk_live_", ALNUM, 16, false),
        8 => (b"rk_test_", ALNUM, 16, false),
        9 => (b"pk_live_", ALNUM, 16, false),
        10 => (b"pk_test_", ALNUM, 16, false),
        11 => (b"ghp_", ALNUM, 20, false),
        12 => (b"gho_", ALNUM, 20, false),
        13 => (b"ghu_", ALNUM, 20, false),
        14 => (b"ghs_", ALNUM, 20, false),
        15 => (b"ghr_", ALNUM, 20, false),
        16 => (b"github_pat_", WORD, 20, false),
        17 => (b"glpat-", URLSAFE, 16, false),
        18 => (b"AKIA", UPPERNUM, 16, true),
        19 => (b"ASIA", UPPERNUM, 16, true),
        20 => (b"xoxa-", ALNUMDASH, 10, false),
        21 => (b"xoxb-", ALNUMDASH, 10, false),
        22 => (b"xoxp-", ALNUMDASH, 10, false),
        23 => (b"xoxr-", ALNUMDASH, 10, false),
        24 => (b"xoxs-", ALNUMDASH, 10, false),
        25 => (b"AIza", URLSAFE, 30, false),
        26 => (b"ya29.", URLSAFE, 20, false),
        27 => (b"npm_", ALNUM, 30, false),
        28 => (b"hf_", ALNUM, 30, false),
        29 => (b"dp.st.", DOTTED, 20, false),
        30 => (b"dp.pt.", DOTTED, 20, false),
        31 => (b"dp.ct.", DOTTED, 20, false),
        _ => (b"dp.sa.", DOTTED, 20, false),
    }
}

/// The `j`-th word that makes a name a secret's (`API_KEY=…`), in lower case.
pub fn keyword(j: usize) -> &'static [u8] {
    match j {
        0 => b"password",
        1 => b"passwd",
        2 => b"pwd",
        3 => b"secret",
        4 => b"token",
        5 => b"apikey",
        6 => b"api_key",
        7 => b"api-key",
        8 => b"accesskey",
        9 => b"access_key",
        10 => b"access-key",
        11 => b"privatekey",
        12 => b"private_key",
        13 => b"private-key",
        14 => b"credential",
        15 => b"credentials",
        _ => b"auth",
    }
}

/// The `j`-th word that makes a `--flag` a secret's (`--token=…`), in lower case.
pub fn flag_word(j: usize) -> &'static [u8] {
    match j {
        0 => b"password",
        1 => b"passwd",
        2 => b"token",
        3 => b"api-key",
        4 => b"apikey",
        5 => b"secret",
        6 => b"access-key",
        _ => b"auth",
    }
}

/// The `j`-th scheme an `Authorization` value may begin with, in lower case.
pub fn scheme(j: usize) -> &'static [u8] {
    match j {
        0 => b"bearer",
        1 => b"basic",
        2 => b"token",
        _ => b"bot",
    }
}

/// The text as the formats read it, as the regular expressions `redact` once used read it: each
/// Unicode white space character as a space; the two letters Unicode's case folding takes for
/// ASCII ones, `ſ` and the Kelvin sign `K`, as the bytes 254 and 253, which `fold` reads as `s` and
/// `k` and `bound` as a word's; every other byte as it is (253 and 254 never occur in UTF-8). Other
/// letters beyond ASCII were part of a word to the regular expressions, where Unicode's tables
/// said so; here they are not, so a word starts after one where they saw none, and only there.
/// With it, where each byte read starts in the text (and the text's length last).
pub fn reading(s: &str) -> (Vec<u8>, Vec<usize>) {
    let mut read = Vec::with_capacity(s.len());
    let mut from = Vec::with_capacity(s.len() + 1);
    for (i, c) in s.char_indices() {
        let one = match c {
            _ if c.is_ascii() => None,
            'ſ' => Some(254),
            '\u{212a}' => Some(253),
            _ if c.is_whitespace() => Some(b' '),
            _ => None,
        };
        match one {
            Some(x) => {
                read.push(x);
                from.push(i);
            }
            None => {
                for k in 0..c.len_utf8() {
                    read.push(s.as_bytes()[i + k]);
                    from.push(i + k);
                }
            }
        }
    }
    from.push(s.len());
    (read, from)
}

/// Which bytes of the text are a secret's: those of each character whose reading (`reading`)
/// `covered` marks.
pub fn hidden(s: &str) -> Vec<bool> {
    let (read, from) = reading(s);
    let marked = covered(&read);
    let mut m = vec![false; s.len()];
    let mut j = 0;
    while j < marked.len() {
        if marked[j] {
            let mut b = from[j];
            while b < from[j + 1] {
                m[b] = true;
                b += 1;
            }
        }
        j += 1;
    }
    m
}

#[cfg(test)]
mod tests {
    use super::redact;

    #[test]
    fn secrets_are_hidden_and_ordinary_text_is_not() {
        let hidden = [
            ("curl -H \"Authorization: Bearer abc123def456ghi789\" https://api.x.com", "abc123def456"),
            ("curl -H 'authorization: token ghp_aaaaaaaaaaaaaaaaaaaaaaaaaaaa' x", "ghp_aaaa"),
            ("export OPENAI_API_KEY=sk-proj-abcdefghijklmnopqrstuv", "abcdefghijklmnop"),
            ("ANTHROPIC_API_KEY=sk-ant-api03-xxxxxxxxxxxxxxxxxxxx npm test", "xxxxxxxxxxxxxxxx"),
            ("psql postgres://app:hunter2secret@db.internal:5432/x", "hunter2secret"),
            ("aws configure set aws_access_key_id AKIAABCDEFGHIJKLMNOP", "AKIAABCDEFGHIJKLMNOP"),
            ("mysql -u root --password=s3cr3tpass db", "s3cr3tpass"),
            ("{\"client_secret\": \"Zx9qWv8eRt7yUi6oPa5sDf4\"}", "Zx9qWv8eRt7yUi6oPa5sDf4"),
            ("DB_PASSWORD='correct horse' ./run", "correct"),
            ("token: eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N", "dozjgNryP4J3"),
            ("x=Q2hhbmdlTWVQbGVhc2VUaGlzSXNBTG9uZ0tleTEyMzQ1Ng z", "Q2hhbmdlTWVQbGVhc2"),
            ("-----BEGIN RSA PRIVATE KEY-----\nMIIEow\n-----END RSA PRIVATE KEY-----", "MIIEow"),
        ];
        for (text, secret) in hidden {
            let r = redact(text);
            assert!(!r.contains(secret) && r.contains("[redacted"), "{text} -> {r}");
        }
        let plain = [
            "git commit -m 'Fix token parsing in auth.ts'",
            "cargo test --release",
            "git log 3f2a9c1d4e5b6a7980f1e2d3c4b5a69788f9e0d1",
            "cat src/components/AuthTokenProvider/useAuthTokenRefresh.tsx",
            "session 0f8fad5b-d9cb-469f-a165-70867728950e",
            "npm run build -- --mode production",
        ];
        for text in plain {
            assert_eq!(redact(text), text);
        }
    }
}
