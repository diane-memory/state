//! Secrets never enter the log, for the kinds of secret State knows: `secrets::redact` is built on
//! regular expressions, which Rattle can't take, so this is a property test. Every kind of secret
//! `redact` names is generated with a random body, placed in random surrounding text (a shell
//! command, a header, JSON, a URL, an error message, several lines), and must not survive: no
//! stretch of eight characters of its random part is left. And ordinary text of the kinds agents
//! write (commands, paths, hashes, ids, prose) must pass unchanged.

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
