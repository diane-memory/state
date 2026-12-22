//! Secrets never enter the log, for the kinds of secret State knows. `secrets::redact` is a scanner
//! that Rattle proves (`verified/guarantees/redaction`); these tests check that the proved copy is
//! this one, that `reading` reads every Unicode character as the regular expressions `redact` once
//! used did, and that `redact` hides at least what they hid, byte by byte, on generated, real-looking
//! and jumbled text. From before the proof: every kind of secret `redact` names, generated with a
//! random body in random surroundings, must not survive (no stretch of eight characters of its
//! random part is left), and ordinary text of the kinds agents write must pass unchanged.

use crate::secrets::{redact, redact_json};

struct Rand(u64);

impl Rand {
    fn n(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
    fn pick<'a>(&mut self, xs: &[&'a str]) -> &'a str {
        xs[self.n(xs.len())]
    }
    /// `len` characters from `alphabet`.
    fn word(&mut self, alphabet: &str, len: usize) -> String {
        let a: Vec<char> = alphabet.chars().collect();
        (0..len).map(|_| a[self.n(a.len())]).collect()
    }
    /// A word that looks random: upper and lower case and at least three digits.
    fn mixed(&mut self, alphabet: &str, len: usize) -> String {
        loop {
            let w = self.word(alphabet, len);
            if w.chars().any(|c| c.is_ascii_uppercase()) && w.chars().any(|c| c.is_ascii_lowercase()) && w.chars().filter(|c| c.is_ascii_digit()).count() >= 3 {
                return w;
            }
        }
    }
}

const ALNUM: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
const URLSAFE: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_-";
const UPPER_DIGITS: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";

/// A secret of one of the kinds `redact` knows: the text as an agent would write it, and its random
/// part, which must not survive.
fn secret(r: &mut Rand, kind: usize) -> (String, String) {
    // the random part's length: at least the format's minimum, up to 40 more
    let l = |r: &mut Rand, min: usize| min + r.n(40);
    match kind {
        0 => {
            let n = l(r, 24);
            let s = r.mixed(URLSAFE, n);
            (format!("sk-ant-api03-{s}"), s)
        }
        1 => {
            let pre = r.pick(&["sk-", "sk-proj-", "sk-live-", "sk-test-"]);
            let n = l(r, 24);
            let s = r.mixed(URLSAFE, n);
            (format!("{pre}{s}"), s)
        }
        2 => {
            let pre = r.pick(&["sk_live_", "sk_test_", "rk_live_", "pk_test_"]);
            let n = l(r, 20);
            let s = r.mixed(ALNUM, n);
            (format!("{pre}{s}"), s)
        }
        3 => {
            let pre = r.pick(&["ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_", "glpat-", "npm_", "hf_"]);
            let n = l(r, 32);
            let s = r.mixed(ALNUM, n);
            (format!("{pre}{s}"), s)
        }
        4 => {
            let pre = r.pick(&["AKIA", "ASIA"]);
            let t = format!("{pre}{}", r.word(UPPER_DIGITS, 16));
            (t.clone(), t)
        }
        5 => {
            let which = r.pick(&["a", "b", "p", "r", "s"]);
            let n = l(r, 16);
            let s = r.mixed("ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-", n);
            (format!("xox{which}-{s}"), s)
        }
        6 => {
            let n = l(r, 32);
            let s = r.mixed(URLSAFE, n);
            (format!("AIza{s}"), s)
        }
        7 => {
            let n = l(r, 24);
            let s = r.mixed(URLSAFE, n);
            (format!("ya29.{s}"), s)
        }
        8 => {
            let which = r.pick(&["st", "pt", "ct", "sa"]);
            let n = l(r, 24);
            let s = r.mixed(ALNUM, n);
            (format!("dp.{which}.{s}"), s)
        }
        9 => {
            let (na, nb, nc) = (l(r, 10), l(r, 10), l(r, 12));
            let (a, b, c) = (r.word(URLSAFE, na), r.word(URLSAFE, nb), r.mixed(URLSAFE, nc));
            (format!("eyJ{a}.eyJ{b}.{c}"), c)
        }
        10 => {
            // a bearer token, in a header or on its own (an error message, a curl flag's value)
            let n = l(r, 12);
            let s = r.word("ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789._~+/=-", n);
            let how = r.pick(&["Authorization: Bearer ", "Bearer ", "bearer ", "got Bearer "]);
            (format!("{how}{s}"), s)
        }
        11 => {
            // an authorization header with another scheme, or none
            let name = r.pick(&["authorization", "Authorization", "AUTHORIZATION"]);
            let scheme = r.pick(&["", "Basic ", "basic ", "token ", "Bot "]);
            let n = l(r, 10);
            let s = r.word("ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/=", n);
            (format!("{name}: {scheme}{s}"), s)
        }
        12 => {
            let scheme = r.pick(&["postgres", "https", "redis", "mongodb+srv"]);
            let n = l(r, 10);
            let s = r.word(ALNUM, n);
            (format!("{scheme}://app:{s}@db.internal:5432/x"), s)
        }
        13 => {
            let name = r.pick(&["API_KEY", "OPENAI_API_KEY", "DB_PASSWORD", "client_secret", "GITHUB_TOKEN", "aws_access_key", "PRIVATE_KEY", "auth", "STRIPE_SECRET", "pwd"]);
            let sep = r.pick(&["=", ": ", "=\"", "='", "\": \""]);
            let n = l(r, 10);
            let s = r.word(ALNUM, n);
            (format!("{name}{sep}{s}"), s)
        }
        14 => {
            let flag = r.pick(&["--password", "--token", "--api-key", "--apikey", "--secret", "--access-key", "--auth"]);
            let sep = r.pick(&["=", " "]);
            let n = l(r, 10);
            let s = r.word(ALNUM, n);
            (format!("{flag}{sep}{s}"), s)
        }
        15 => {
            let kind = r.pick(&["RSA ", "EC ", "OPENSSH ", ""]);
            let s = r.word("ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/", 64);
            (format!("-----BEGIN {kind}PRIVATE KEY-----\n{s}\n{s}\n-----END {kind}PRIVATE KEY-----"), s)
        }
        _ => {
            // a key with no format State knows: long and random-looking
            let n = l(r, 32);
            let s = r.mixed(ALNUM, n);
            (s.clone(), s)
        }
    }
}

const KINDS: usize = 17;

/// The secret in surrounding text an agent might produce, as its own word.
fn context(r: &mut Rand, secret: &str) -> String {
    let before = r.pick(&["", "curl -s ", "echo ", "export ", "run with ", "Error: invalid key ", "  ", "x\n", "(", "\"", "'", "key=", "[", "token "]);
    let after = r.pick(&["", " ", " | jq .", "\n", ")", "\"", "'", ",", ";", " && npm test", "\nnext line", "]"]);
    format!("{before}{secret}{after}")
}

/// Whether any stretch of eight characters of `part` is in `text`.
fn survives(text: &str, part: &str) -> bool {
    let c: Vec<char> = part.chars().collect();
    c.windows(8.min(c.len())).any(|w| text.contains(&w.iter().collect::<String>()))
}

#[test]
fn generated_secrets_never_survive() {
    let mut r = Rand(0x5ec2_e75e_c2e7);
    let mut by_kind = [0usize; KINDS];
    for i in 0..20_000 {
        let kind = i % KINDS;
        let (s, part) = secret(&mut r, kind);
        let text = context(&mut r, &s);
        let out = redact(&text);
        assert!(!survives(&out, &part), "kind {kind}: {text:?} -> {out:?}");
        // and inside JSON, as `rpc` redacts a call's parameters
        let mut v = serde_json::json!({"text": text, "nested": [{"cmd": s}]});
        redact_json(&mut v);
        assert!(!survives(&v.to_string(), &part), "kind {kind} in JSON: {v}");
        by_kind[kind] += 1;
    }
    assert!(by_kind.iter().all(|&n| n > 1_000), "{by_kind:?}");
}

#[test]
fn ordinary_text_passes_unchanged() {
    let mut r = Rand(0x0dd_7e47);
    for _ in 0..5_000 {
        let hash = r.word("0123456789abcdef", 40);
        let uuid = format!("{}-{}-{}-{}-{}", r.word("0123456789abcdef", 8), r.word("0123456789abcdef", 4), r.word("0123456789abcdef", 4), r.word("0123456789abcdef", 4), r.word("0123456789abcdef", 12));
        let file = format!("src/{}/{}.ts", r.pick(&["auth", "components/AuthTokenProvider", "server/routes", "lib"]), r.pick(&["useAuthTokenRefresh", "index", "passwordReset", "secretsPanel"]));
        let text = match r.n(8) {
            0 => format!("git log {hash}"),
            1 => format!("session {uuid}"),
            2 => format!("cat {file}"),
            3 => format!("git commit -m 'Fix token parsing in {file}'"),
            4 => format!("cargo test --release {}", r.pick(&["routing", "locks", "-- --ignored"])),
            5 => format!("npm run build -- --mode {}", r.pick(&["production", "development"])),
            6 => format!("Rename the password field in {file} and update the tests"),
            _ => format!("git checkout -b fix/{} && git push origin HEAD", r.pick(&["token-expiry", "auth-flow", "secret-rotation"])),
        };
        assert_eq!(redact(&text), text);
    }
}

// ---------------------------------------------------------------- against the regular expressions

/// `redact` as it was, on regular expressions (State 0.1.0): the differential tests below compare.
mod old {
    use regex::Regex;
    use std::sync::OnceLock;

    const MARK: &str = "[redacted]";

    pub fn old_redact(s: &str) -> String {
        if s.is_empty() {
            return String::new();
        }
        static RULES: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
        let rules = RULES.get_or_init(|| {
            let r = |p: &str| Regex::new(p).unwrap();
            vec![
                // PEM blocks, whole
                (r(r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?(-----END [A-Z ]*PRIVATE KEY-----|$)"), "[redacted private key]"),
                // Authorization: Bearer xyz / Basic xyz / token xyz, in headers and curl flags
                (r(r#"(?i)\b(authorization\s*[:=]\s*["']?\s*(?:bearer|basic|token|bot)?\s*)[^\s"',;]+"#), "${1}[redacted]"),
                (r(r#"(?i)\b(bearer\s+)[A-Za-z0-9._~+/=-]{8,}"#), "${1}[redacted]"),
                // user:password@host in URLs
                (r(r"(?i)\b([a-z][a-z0-9+.-]*://[^\s:/@]+:)[^\s@/]+@"), "${1}[redacted]@"),
                // known token formats
                (r(r"\b(sk-ant-[A-Za-z0-9_-]{16,}|sk-(?:proj-|live-|test-)?[A-Za-z0-9_-]{20,}|(?:sk|rk|pk)_(?:live|test)_[A-Za-z0-9]{16,}|gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|glpat-[A-Za-z0-9_-]{16,}|(?:AKIA|ASIA)[0-9A-Z]{16}|xox[abprs]-[A-Za-z0-9-]{10,}|AIza[0-9A-Za-z_-]{30,}|ya29\.[0-9A-Za-z_-]{20,}|npm_[A-Za-z0-9]{30,}|hf_[A-Za-z0-9]{30,}|dp\.(?:st|pt|ct|sa)\.[A-Za-z0-9_.-]{20,}|eyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,})"), MARK),
                // NAME=value and "name": "value" where the name says secret (API_KEY=…, password: …)
                (r(r#"(?i)\b([A-Za-z0-9_.-]*(?:password|passwd|pwd|secret|token|api[_-]?key|apikey|access[_-]?key|private[_-]?key|credentials?|auth)[A-Za-z0-9_.-]*["']?\s*[=:]\s*["']?)[^\s"',;&|)]{3,}"#), "${1}[redacted]"),
                // --password xyz, --token=xyz, -p'xyz' is too ambiguous to touch
                (r(r#"(?i)(--(?:password|passwd|token|api-key|apikey|secret|access-key|auth)[= ]["']?)[^\s"']+"#), "${1}[redacted]"),
            ]
        });
        let mut out = s.to_string();
        for (rx, with) in rules.iter() {
            if rx.is_match(&out) {
                out = rx.replace_all(&out, *with).into_owned();
            }
        }
        old_random_words(&out)
    }
    
    /// Long words that look random (mixed upper and lower case and digits, 32+ characters) are
    /// almost always keys; hex hashes and UUIDs are lower case and pass.
    fn old_random_words(s: &str) -> String {
        static RX: OnceLock<Regex> = OnceLock::new();
        let rx = RX.get_or_init(|| Regex::new(r"[A-Za-z0-9_+/=-]{32,}").unwrap());
        rx.replace_all(s, |c: &regex::Captures| {
            let w = &c[0];
            let upper = w.chars().any(|c| c.is_ascii_uppercase());
            let lower = w.chars().any(|c| c.is_ascii_lowercase());
            let digit = w.chars().filter(|c| c.is_ascii_digit()).count() >= 3;
            let pathish = w.contains('/') && w.split('/').all(|p| p.len() < 32);
            if upper && lower && digit && !pathish {
                MARK.to_string()
            } else {
                w.to_string()
            }
        })
        .into_owned()
    }
}

/// Which bytes of `s` the regular expressions hid: their rules, in their order, each on the text
/// the ones before had changed, keeping where each byte came from (a mark's bytes come from none).
/// The text they end with must be `old_redact`'s.
fn old_hidden(s: &str) -> Vec<bool> {
    use regex::Regex;
    // (rule, what replaces a match, whether group 1 is kept before it, whether the match's last
    // byte is kept after it)
    static RULES: std::sync::OnceLock<Vec<(Regex, &'static str, bool, bool)>> = std::sync::OnceLock::new();
    let rules = RULES.get_or_init(|| vec![
        (Regex::new(r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?(-----END [A-Z ]*PRIVATE KEY-----|$)").unwrap(), "[redacted private key]", false, false),
        (Regex::new(r#"(?i)\b(authorization\s*[:=]\s*["']?\s*(?:bearer|basic|token|bot)?\s*)[^\s"',;]+"#).unwrap(), "[redacted]", true, false),
        (Regex::new(r#"(?i)\b(bearer\s+)[A-Za-z0-9._~+/=-]{8,}"#).unwrap(), "[redacted]", true, false),
        (Regex::new(r"(?i)\b([a-z][a-z0-9+.-]*://[^\s:/@]+:)[^\s@/]+@").unwrap(), "[redacted]", true, true),
        (Regex::new(r"\b(sk-ant-[A-Za-z0-9_-]{16,}|sk-(?:proj-|live-|test-)?[A-Za-z0-9_-]{20,}|(?:sk|rk|pk)_(?:live|test)_[A-Za-z0-9]{16,}|gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|glpat-[A-Za-z0-9_-]{16,}|(?:AKIA|ASIA)[0-9A-Z]{16}|xox[abprs]-[A-Za-z0-9-]{10,}|AIza[0-9A-Za-z_-]{30,}|ya29\.[0-9A-Za-z_-]{20,}|npm_[A-Za-z0-9]{30,}|hf_[A-Za-z0-9]{30,}|dp\.(?:st|pt|ct|sa)\.[A-Za-z0-9_.-]{20,}|eyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,})").unwrap(), "[redacted]", false, false),
        (Regex::new(r#"(?i)\b([A-Za-z0-9_.-]*(?:password|passwd|pwd|secret|token|api[_-]?key|apikey|access[_-]?key|private[_-]?key|credentials?|auth)[A-Za-z0-9_.-]*["']?\s*[=:]\s*["']?)[^\s"',;&|)]{3,}"#).unwrap(), "[redacted]", true, false),
        (Regex::new(r#"(?i)(--(?:password|passwd|token|api-key|apikey|secret|access-key|auth)[= ]["']?)[^\s"']+"#).unwrap(), "[redacted]", true, false),
        (Regex::new(r"[A-Za-z0-9_+/=-]{32,}").unwrap(), "", false, false),
    ]);
    let mut cur: Vec<(u8, Option<usize>)> = s.bytes().enumerate().map(|(i, b)| (b, Some(i))).collect();
    let mut hidden = vec![false; s.len()];
    for (rx, with, group, at) in rules.iter() {
        let text = String::from_utf8(cur.iter().map(|x| x.0).collect()).unwrap();
        let mut next = Vec::new();
        let mut last = 0;
        for c in rx.captures_iter(&text) {
            let m = c.get(0).unwrap();
            if with.is_empty() {
                // random words: replaced only if they look random
                let w = m.as_str();
                let upper = w.chars().any(|c| c.is_ascii_uppercase());
                let lower = w.chars().any(|c| c.is_ascii_lowercase());
                let digit = w.chars().filter(|c| c.is_ascii_digit()).count() >= 3;
                let pathish = w.contains('/') && w.split('/').all(|p| p.len() < 32);
                if !(upper && lower && digit && !pathish) {
                    continue;
                }
            }
            let start = if *group { c.get(1).unwrap().end() } else { m.start() };
            let end = if *at { m.end() - 1 } else { m.end() };
            next.extend_from_slice(&cur[last..start]);
            for x in &cur[start..end] {
                if let Some(p) = x.1 {
                    hidden[p] = true;
                }
            }
            let mark = if with.is_empty() { "[redacted]" } else { with };
            next.extend(mark.bytes().map(|b| (b, None)));
            last = end;
        }
        next.extend_from_slice(&cur[last..]);
        cur = next;
    }
    let text = String::from_utf8(cur.iter().map(|x| x.0).collect()).unwrap();
    assert_eq!(text, old::old_redact(s), "the copy of the old rules differs from them on {s:?}");
    hidden
}

/// Fragments for text that is neither ordinary nor a well-formed secret: pieces of every format,
/// separators, quotes, white space of every kind (also the Unicode spaces the old `\s` took), the
/// two letters Unicode folds into ASCII (`ſ` and the Kelvin sign), and words of every class.
const FRAGMENTS: &[&str] = &[
    "Authorization", "authorization", "AUTHORIZATION", ":", "=", " ", "  ", "\t", "\n", "\u{a0}", "\u{2003}", "\u{3000}", "\"", "'",
    "Bearer", "bearer", "Basic", "token", "bot", "botany", "://", "@", "/", "user", "app", "--", "-", "password", "PASSWORD", "passwd",
    "pwd", "secret", "api_key", "API-KEY", "apikey", "access_key", "private_key", "credentials", "auth", "aſ", "\u{212a}ey", "pasſword",
    "sk-", "sk-ant-", "sk_live_", "ghp_", "github_pat_", "glpat-", "AKIA", "xoxb-", "AIza", "ya29.", "npm_", "hf_", "dp.st.", "eyJ", ".",
    "-----BEGIN RSA PRIVATE KEY-----", "-----END RSA PRIVATE KEY-----", "-----BEGIN PRIVATE KEY-----", "PRIVATE KEY", ",", ";", "&", "|",
    ")", "(", "é", "日本", "x", "_", "+", "~", "export ", "curl -H ", "postgres://",
];

/// A word of `n` bytes from one of the classes the formats use.
fn class_word(r: &mut Rand, n: usize) -> String {
    let alphabet = r.pick(&[ALNUM, URLSAFE, UPPER_DIGITS, "abcdef0123456789", "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/=_-", "abc/def/0123/XYZ"]);
    r.mixed_or_not(alphabet, n)
}

impl Rand {
    fn mixed_or_not(&mut self, alphabet: &str, len: usize) -> String {
        if len >= 8 && self.n(2) == 0 && alphabet.contains('a') && alphabet.contains('A') && alphabet.contains('0') {
            self.mixed(alphabet, len)
        } else {
            self.word(alphabet, len)
        }
    }
}

/// Text made of random fragments and words.
fn jumble(r: &mut Rand) -> String {
    let mut t = String::new();
    for _ in 0..1 + r.n(14) {
        if r.n(3) == 0 {
            let n = 1 + r.n(45);
            t.push_str(&class_word(r, n));
        } else {
            t.push_str(r.pick(FRAGMENTS));
        }
    }
    t
}

/// Lines as agents write them, with secrets in them.
fn real_looking(r: &mut Rand) -> String {
    let key = r.mixed(ALNUM, 40);
    let tok = r.mixed(URLSAFE, 36);
    let pw = r.word(ALNUM, 12);
    match r.n(14) {
        0 => format!("curl -sS -H 'Authorization: Bearer {tok}' -H 'Content-Type: application/json' https://api.example.com/v1/items | jq ."),
        1 => format!("export OPENAI_API_KEY=sk-proj-{tok} && python3 run.py --model gpt"),
        2 => format!("docker run -e DATABASE_URL=postgres://app:{pw}@db:5432/app -e SECRET_KEY='{key}' app:latest"),
        3 => format!("git remote set-url origin https://x-access-token:ghp_{key}@github.com/acme/app.git"),
        4 => format!("{{\"client_id\": \"web\", \"client_secret\": \"{key}\", \"redirect\": \"https://app/cb\"}}"),
        5 => format!("kubectl create secret generic db --from-literal=password={pw} --from-literal=user=app"),
        6 => format!("mysql -h db -u root --password={pw} app < dump.sql"),
        7 => format!("Here is the key:\n-----BEGIN OPENSSH PRIVATE KEY-----\n{key}\n{key}\n-----END OPENSSH PRIVATE KEY-----\nthen run ssh-add"),
        8 => format!("aws configure set aws_access_key_id AKIA{} && aws configure set aws_secret_access_key {key}", r.word(UPPER_DIGITS, 16)),
        9 => format!("Error: 401 Unauthorized (token eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOi{}.{tok}) at fetch", r.word(URLSAFE, 20)),
        10 => format!("npm config set //registry.npmjs.org/:_authToken=npm_{key}"),
        11 => format!("SLACK_TOKEN=xoxb-{}-{} node bot.js", r.word("0123456789", 12), r.word(ALNUM, 24)),
        12 => format!("psql \"host=db user=app password={pw} dbname=app\" -c 'select 1'"),
        _ => format!("STRIPE_SECRET_KEY=sk_live_{key} HF_TOKEN=hf_{key} ./deploy.sh --token {pw}"),
    }
}

/// Where the two disagree, `redact` hides more than the regular expressions did, never less: on
/// the 17 kinds of secret in context, ordinary text and lines as agents write them, every byte they
/// hid. On jumbles of fragments of several formats run together (`jumble`), they ran their rules
/// one after another, each on the text the ones before had changed, and so sometimes took a few
/// bytes next to a secret that the scanner, which reads the text once, leaves (a `=` between two
/// secrets, the start of a word whose rest a key took): those must be next to a secret `redact`
/// hides. Both kinds of difference are listed in `verified/GUARANTEES.md` (guarantee 6).
#[test]
fn redact_hides_at_least_what_the_regular_expressions_hid() {
    let mut r = Rand(0xd1ff_5ec2);
    // (all of them take 15 s in a debug build; CI tests a release build)
    let all = if cfg!(debug_assertions) { 10_000 } else { 60_000 };
    let n: usize = std::env::var("STATE_DIFF_N").ok().and_then(|v| v.parse().ok()).unwrap_or(all);
    // per generator: inputs, inputs that differ, inputs where the scanner keeps a byte they hid
    let mut seen = std::collections::BTreeMap::<&str, (usize, usize, usize)>::new();
    let show = std::env::var("STATE_SHOW_DIFF").is_ok();
    for i in 0..n {
        let (what, text) = match i % 4 {
            0 => ("kinds", {
                let (s, _) = secret(&mut r, (i / 4) % KINDS);
                context(&mut r, &s)
            }),
            1 => ("real", real_looking(&mut r)),
            2 => ("jumble", jumble(&mut r)),
            _ => ("jumble", jumble(&mut r) + " " + &jumble(&mut r)),
        };
        let (new, was) = (crate::secrets::hidden(&text), old_hidden(&text));
        let e = seen.entry(what).or_default();
        e.0 += 1;
        if new == was {
            // the same text too, but on jumbles, where their later rules can rewrite an earlier
            // one's mark (`[redacted] private key]`)
            if what != "jumble" {
                assert_eq!(redact(&text), as_one_mark(&old::old_redact(&text)), "{text:?}");
            }
        } else {
            e.1 += 1;
            if show {
                eprintln!("{what} {text:?}\n  new {:?}\n  old {:?}", redact(&text), old::old_redact(&text));
            }
        }
        let kept: Vec<usize> = (0..text.len()).filter(|&k| was[k] && !new[k]).collect();
        if kept.is_empty() {
            continue;
        }
        assert_eq!(what, "jumble", "redact keeps bytes {kept:?} the regular expressions hid: {text:?}\n new {:?}\n old {:?}", redact(&text), old::old_redact(&text));
        e.2 += 1;
        // each stretch of such bytes runs into a secret the scanner hides: a name, an `=` or other
        // bytes of a random word, which they hid with the secret's first bytes as one random word;
        // or follows one, where they hid the rest of a value after a secret they had replaced
        let t = text.as_bytes();
        let mut k = 0;
        while k < t.len() {
            if !(was[k] && !new[k]) {
                k += 1;
                continue;
            }
            let a = k;
            while k < t.len() && was[k] && !new[k] {
                k += 1;
            }
            let word = t[a..k].iter().all(|&c| c.is_ascii_alphanumeric() || b"_+/=-".contains(&c));
            assert!((k < t.len() && new[k] && word) || (a > 0 && new[a - 1]), "redact keeps {:?}, which the regular expressions hid, away from a secret it hides: {text:?}\n new {:?}\n old {:?}", &text[a..k], redact(&text), old::old_redact(&text));
        }
    }
    eprintln!("{seen:?}");
    let (j, k) = (seen["jumble"], seen["kinds"]);
    // on the kinds and real-looking lines they agree; on jumbles, rarely
    assert!(k.1 == 0 && seen["real"].1 == 0 && j.1 > 0 && j.2 * 500 < j.0, "{seen:?}");
}


// ---------------------------------------------------------------- the proved copy, and the reading

const RATTLE: &str = include_str!("../verified/guarantees/redaction/src/lib.rt");
const RUST: &str = include_str!("secrets.rs");

/// Every function and constant of the scanner in `secrets.rs` is in the Rattle crate, character for
/// character, and the crate has no other.
#[test]
fn rattle_copy_is_verbatim() {
    use crate::access_test::{body, item};
    let scanner = &RUST[RUST.find("/// What each secret is replaced with.").unwrap()..RUST.find("#[cfg(test)]").unwrap()];
    let names = |text: &str, head: &str| -> Vec<String> {
        text.lines().filter_map(|l| l.strip_prefix(head)).map(|l| l.split(|c: char| !c.is_alphanumeric() && c != '_').next().unwrap().to_string()).collect()
    };
    let (fns, consts) = (names(scanner, "pub fn "), names(scanner, "pub const "));
    assert_eq!(fns.len(), 32, "{fns:?}");
    assert_eq!(consts.len(), 18, "{consts:?}");
    assert_eq!(names(RATTLE, "pub fn "), fns);
    assert_eq!(names(RATTLE, "pub const "), consts);
    for name in &fns {
        assert_eq!(body(scanner, name, false), body(RATTLE, name, true), "`{name}` differs");
    }
    for name in &consts {
        let head = format!("pub const {name}:");
        assert_eq!(item(scanner, &head), item(RATTLE, &head), "`{name}` differs");
    }
}

/// What `reading` gives for one character, as its documentation says.
fn read_as(c: char) -> Vec<u8> {
    if c.is_ascii() {
        vec![c as u8]
    } else if c == 'ſ' {
        vec![254]
    } else if c == '\u{212a}' {
        vec![253]
    } else if c.is_whitespace() {
        vec![b' ']
    } else {
        c.to_string().into_bytes()
    }
}

/// Every Unicode character: `reading` reads it as documented; what it reads as a space is exactly
/// what the regular expressions' `\s` took; what it reads as a word byte their `\w` took too; and
/// no character but `ſ` and `K` matches an ASCII letter when case is ignored. Then, for each kind
/// of character (how `reading` reads it, and whether `\w` and `\s` take it: all the scanner and the
/// regular expressions tell characters apart by), in each place a format looks at the characters
/// around it, `redact` hides every byte the regular expressions hid.
#[test]
fn every_character_is_read_as_the_regular_expressions_read_it() {
    use crate::secrets::reading;
    let (word, space, letter) = (regex::Regex::new(r"^\w$").unwrap(), regex::Regex::new(r"^\s$").unwrap(), regex::Regex::new(r"(?i)^[a-z]$").unwrap());
    let mut kinds = std::collections::BTreeMap::<(Vec<u8>, bool, bool, usize), Vec<char>>::new();
    for c in (0..=0x10ffff).filter_map(char::from_u32) {
        let s = c.to_string();
        let (read, from) = reading(&s);
        let want = read_as(c);
        assert_eq!(read, want, "{c:?}");
        let starts: Vec<usize> = if want.len() == 1 { vec![0, s.len()] } else { (0..=s.len()).collect() };
        assert_eq!(from, starts, "{c:?}");
        let (w, sp) = (word.is_match(&s), space.is_match(&s));
        assert_eq!(sp, read == [b' '] || (c.is_ascii_whitespace() || c == '\u{b}'), "{c:?}");
        if read.len() == 1 && read[0] >= 253 {
            assert!(w, "{c:?}");
        }
        assert_eq!(letter.is_match(&s), c.is_ascii_alphabetic() || c == 'ſ' || c == '\u{212a}', "{c:?}");
        let kind = if c.is_ascii() { vec![c as u8] } else if read.len() == 1 { read.clone() } else { vec![128] };
        let reps = kinds.entry((kind, w, sp, s.len())).or_default();
        if reps.len() < 3 {
            reps.push(c);
        }
    }
    let places = [
        "x {c}ghp_abcdefghijklmnopqrstuvwxyz y", "ghp_abcdefghijklmnopqrstuvw{c}xyz", "{c}sk-abcdefghijklmnopqrstuvwxyz",
        "{c}bearer abcdefghijkl", "bearer{c}abcdefghijkl", "Bearer abcdefgh{c}ijkl", "{c}Authorization: basic abc{c}def",
        "authorization{c}={c}token{c}abcdef", "https://us{c}er:pa{c}ss@host", "https://user{c}:pass@host", "x{c}://user:pass@h",
        "{c}api_key{c}={c}abc{c}def", "my{c}password: hunter22", "pa{c}ssword=hunter22", "--token{c}abc{c}def", "--tok{c}en=abcdef",
        "--password {c}abc", "-----BEGIN RSA PRIVATE KEY-----\nab{c}cd\n-----END RSA PRIVATE KEY-----", "-----BEGIN {c} PRIVATE KEY-----\nabcd",
        "Ab1Cd2Ef3Gh4Ij5Kl6Mn7Op8Qr9St0Uv1Wx{c}yz", "{c}Ab1Cd2Ef3Gh4Ij5Kl6Mn7Op8Qr9St0Uv1Wxyz{c}", "AKIA{c}ABCDEFGHIJKLMNOP",
    ];
    let mut differ = 0;
    for reps in kinds.values() {
        for c in reps {
            for p in places {
                let text = p.replace("{c}", &c.to_string());
                let (new, was) = (crate::secrets::hidden(&text), old_hidden(&text));
                let kept: Vec<usize> = (0..text.len()).filter(|&k| was[k] && !new[k]).collect();
                assert!(kept.is_empty(), "redact keeps bytes {kept:?} the regular expressions hid: {text:?}\n new {:?}\n old {:?}", redact(&text), old::old_redact(&text));
                differ += (new != was) as usize;
            }
        }
    }
    eprintln!("{} kinds of character, {differ} texts where redact hides more", kinds.len());
}

/// Texts next to a format that the regular expressions kept, and three with a secret: `redact`
/// hides the same bytes and writes the same text (one `[redacted]` for each run, as `as_one_mark`).
#[test]
fn near_misses_come_out_as_before() {
    let path = "see Users/Ada/Projects/App2024/Sources/Main3x/";
    let short = "Ab1Cd2Ef3GhIjKlMnOpQrStUvWxYzAb"; // 31 bytes
    let two = "AbCdEfGhIjKlMnOpQrStUvWxYz1AbCdEfGhIjK2L"; // two digits
    assert_eq!(short.len(), 31);
    assert_eq!(two.chars().filter(|c| c.is_ascii_digit()).count(), 2);
    for text in [
        path,
        short,
        two,
        "eyJabcdefgh.eyJabcdefgh/abcdefghij",
        "git clone https://:secretpw@host/x",
        "-----BEGIN RSA PRIVATE KEY-----END RSA PRIVATE KEY----- and the rest",
        "export OPENAI_API_KEY=sk-proj-abcdefghijklmnopqrstuvwxyz && run",
        "curl -H 'Authorization: Bearer abcdefghijklmnop' -d x=1",
    ] {
        assert_eq!(crate::secrets::hidden(text), old_hidden(text), "{text:?}");
        assert_eq!(redact(text), as_one_mark(&old::old_redact(text)), "{text:?}");
    }
}

/// The regular expressions' text, written as `redact` writes it: a key block's mark as any other,
/// and marks side by side as one.
fn as_one_mark(old: &str) -> String {
    let mut t = old.replace("[redacted private key]", "[redacted]");
    while t.contains("[redacted][redacted]") {
        t = t.replace("[redacted][redacted]", "[redacted]");
    }
    t
}

/// Finding 21: the regular expressions kept a key right after a letter beyond ASCII, which to
/// `\b` was inside a word; `redact` hides it.
#[test]
fn keys_after_letters_beyond_ascii_are_hidden() {
    for (text, key) in [
        ("日本AKIAIOSFODNN7EXAMPLE", "AKIAIOSFODNN7EXAMPLE"),
        ("éghp_abcdefghijklmnopqrstuvwxyz0123", "ghp_abcdefghijklmnopqrstuvwxyz0123"),
        ("ключsk_live_abcdefghijklmnop", "sk_live_abcdefghijklmnop"),
    ] {
        assert!(old::old_redact(text).contains(key), "{text:?}");
        assert!(!redact(text).contains(key), "{text:?}");
    }
}
/// A signature keeps its types, also of fields called password; only a value written into it goes.
#[test]
fn a_key_in_a_signature_is_redacted_and_its_types_are_not() {
    let same = ["export interface LoginRequest { email: string; password: string; token?: string; apiKey: ApiKey }", "pub fn login(password: &str, token: Option<String>) -> Result<Session>", "export type Mode = 'dark' | 'light'", "def f(sep=', ', mode=\"it's\")", "fn f<'a>(x: &'a str)"];
    for s in same {
        assert_eq!(crate::secrets::redact_signature(s), s);
    }
    let key = format!("sk_live_{}", "a1B2c3D4".repeat(4));
    let gone = [
        (format!("export function charge(n: number, key = '{key}')"), "export function charge(n: number, key = '[redacted]')"),
        (format!("export type T = '{key}' | 'x'"), "export type T = '[redacted]' | 'x'"),
        ("def f(a, password='hunter2-hunter2', b=1)".into(), "def f(a, password='[redacted]', b=1)"),
        ("function f(q = 'it\\'s', password = 'hunter2-hunter2')".into(), "function f(q = 'it\\'s', password = '[redacted]')"),
        ("def f(secret: str = \"abcdefgh1\")".into(), "def f(secret: str = \"[redacted]\")"),
        ("answer GET /me: { id: 'u1', password: 'hunter2-hunter2' }".into(), "answer GET /me: { id: 'u1', password: '[redacted]' }"),
        ("answer GET /me: {\"api_key\": \"hunter2-hunter2\", \"kind\": \"hunter2-hunter2\"}".into(), "answer GET /me: {\"api_key\": \"[redacted]\", \"kind\": \"hunter2-hunter2\"}"),
    ];
    for (s, want) in gone {
        assert_eq!(crate::secrets::redact_signature(&s), want);
    }
    // a long answer is cut, maybe inside a key
    let cut = crate::secrets::redact_signature(&format!("answer GET /me: {{ id: '1', key: '{}… #12ab", &key[..30]));
    assert_eq!(cut, "answer GET /me: { id: '1', key: '[redacted]… #12ab");
}
