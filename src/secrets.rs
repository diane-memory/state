//! Secrets never enter the log. Agents paste tokens into shell commands (`curl -H "Authorization:
//! Bearer …"`, `export OPENAI_API_KEY=…`), prompts and error messages, and State records the first
//! line of each. Everything State keeps from an agent's own text passes through `redact` first, on
//! the agent's machine, so a secret is neither stored locally nor sent to a team server.

use regex::Regex;
use std::sync::OnceLock;

const MARK: &str = "[redacted]";

/// The text with credentials replaced by `[redacted]`: known token formats, authorization headers,
/// passwords in URLs, private key blocks, `NAME=value` and `--flag value` pairs whose name says
/// secret, and long random-looking strings. Ordinary text, paths, ids and git hashes pass unchanged.
pub fn redact(s: &str) -> String {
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
    random_words(&out)
}

/// Long words that look random (mixed upper and lower case and digits, 32+ characters) are
/// almost always keys; hex hashes and UUIDs are lower case and pass.
fn random_words(s: &str) -> String {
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

/// Every string in a JSON value, redacted in place.
pub fn redact_json(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::String(s) => {
            let r = redact(s);
            if r != *s {
                *s = r;
            }
        }
        serde_json::Value::Array(a) => a.iter_mut().for_each(redact_json),
        serde_json::Value::Object(o) => o.values_mut().for_each(redact_json),
        _ => {}
    }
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
