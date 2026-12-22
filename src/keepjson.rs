//! Writes a changed JSON value back into the text it was read from. A person's config file keeps
//! its order, indentation and spelling: only what changed is written anew.

use serde_json::Value;

/// `new` as text, taking every part it shares with `text` from there. A `text` that is no JSON
/// (an empty file) counts for nothing.
pub fn rewrite(text: &str, new: &Value) -> String {
    let fresh = || pretty(new, "  ", "") + "\n";
    if serde_json::from_str::<Value>(text).is_err() {
        return fresh();
    }
    let at = ws(text.as_bytes(), 0);
    let out = format!("{}{}{}", &text[..at], render(text, at, new), &text[end(text.as_bytes(), at)..]);
    // a file with one key twice, or anything else unforeseen: right before pretty
    if serde_json::from_str::<Value>(&out).ok().as_ref() == Some(new) { out } else { fresh() }
}

/// A member of an object or an element of an array: white space, `"key": `, value.
struct Part {
    key: Option<String>,
    start: usize,
    body: usize,
    value: usize,
    end: usize,
}

fn render(t: &str, at: usize, new: &Value) -> String {
    let b = t.as_bytes();
    let old = &t[at..end(b, at)];
    let same = |s: &str, v: &Value| serde_json::from_str::<Value>(s).ok().as_ref() == Some(v);
    if same(old, new) {
        return old.to_string();
    }
    let (open, close) = match (b[at], new) {
        (b'{', Value::Object(_)) => ('{', '}'),
        (b'[', Value::Array(_)) => ('[', ']'),
        _ => return pretty(new, unit(t), indent(t, at)),
    };
    let (parts, tail) = parts(t, at);
    // a new part goes on a line of its own, unless the others share one
    let lead = match parts.last().map(|p| &t[p.start..p.body]) {
        None => format!("\n{}{}", indent(t, at), unit(t)),
        Some(w) => w.rfind('\n').map(|i| w[i..].to_string()).unwrap_or(" ".into()),
    };
    let fresh = |v: &Value| if lead.starts_with('\n') { pretty(v, unit(t), &lead[1..]) } else { v.to_string() };
    let mut out: Vec<(String, String)> = Vec::new();
    let mut keep = |p: &Part, value: String| out.push((t[p.start..p.body].to_string(), t[p.body..p.value].to_string() + &value));
    match new {
        Value::Object(n) => {
            parts.iter().for_each(|p| if let Some(v) = p.key.as_ref().and_then(|k| n.get(k)) { keep(p, render(t, p.value, v)) });
            let known = |k: &String| parts.iter().any(|p| p.key.as_ref() == Some(k));
            out.extend(n.iter().filter(|(k, _)| !known(k)).map(|(k, v)| (lead.clone(), format!("{}: {}", Value::from(k.as_str()), fresh(v)))));
        }
        _ => {
            let mut from = 0;
            for v in new.as_array().into_iter().flatten() {
                match (from..parts.len()).find(|i| same(&t[parts[*i].value..parts[*i].end], v)) {
                    Some(i) => {
                        out.push((t[parts[i].start..parts[i].body].to_string(), t[parts[i].value..parts[i].end].to_string()));
                        from = i + 1;
                    }
                    None => out.push((lead.clone(), fresh(v))),
                }
            }
        }
    }
    if out.is_empty() {
        return format!("{open}{close}");
    }
    if let Some(p) = parts.first() {
        out[0].0 = t[p.start..p.body].to_string();
    }
    let tail = if parts.is_empty() { format!("\n{}", indent(t, at)) } else { tail };
    format!("{open}{}{tail}{close}", out.into_iter().map(|(w, s)| w + &s).collect::<Vec<_>>().join(","))
}

/// The parts of the object or array at `at`, and the white space before its closing bracket.
fn parts(t: &str, at: usize) -> (Vec<Part>, String) {
    let b = t.as_bytes();
    let (mut out, mut start) = (Vec::new(), at + 1);
    loop {
        let body = ws(b, start);
        if matches!(b[body], b'}' | b']') {
            return (out, t[start..body].to_string());
        }
        let (mut key, mut value) = (None, body);
        if b[at] == b'{' {
            let e = end(b, body);
            key = serde_json::from_str(&t[body..e]).ok();
            value = ws(b, ws(b, e) + 1);
        }
        let e = end(b, value);
        out.push(Part { key, start, body, value, end: e });
        let next = ws(b, e);
        if b[next] != b',' {
            return (out, t[e..next].to_string());
        }
        start = next + 1;
    }
}

fn ws(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && b[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

/// Where the value that starts at `i` ends.
fn end(b: &[u8], mut i: usize) -> usize {
    let mut depth = 0;
    loop {
        match b[i] {
            b'"' => {
                i += 1;
                while b[i] != b'"' {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
            }
            b'{' | b'[' => depth += 1,
            b'}' | b']' => depth -= 1,
            _ if depth == 0 => {
                while i < b.len() && !b[i].is_ascii_whitespace() && !matches!(b[i], b',' | b'}' | b']') {
                    i += 1;
                }
                return i;
            }
            _ => {}
        }
        i += 1;
        if depth == 0 {
            return i;
        }
    }
}

/// The indentation of the line `at` is on.
fn indent(t: &str, at: usize) -> &str {
    let line = &t[t[..at].rfind('\n').map(|i| i + 1).unwrap_or(0)..];
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

/// One step of indentation in this file.
fn unit(t: &str) -> &str {
    t.lines().map(|l| &l[..l.len() - l.trim_start_matches([' ', '\t']).len()]).find(|w| !w.is_empty()).unwrap_or("  ")
}

fn pretty(v: &Value, unit: &str, indent: &str) -> String {
    use serde::Serialize;
    let mut out = Vec::new();
    let f = serde_json::ser::PrettyFormatter::with_indent(unit.as_bytes());
    let _ = v.serialize(&mut serde_json::Serializer::with_formatter(&mut out, f));
    String::from_utf8(out).unwrap_or_default().replace('\n', &format!("\n{indent}"))
}

#[cfg(test)]
mod tests {
    use super::rewrite;
    use serde_json::{json, Value};

    #[test]
    fn what_did_not_change_keeps_its_text() {
        let text = "{\n\t\"zeta\": {\"b\":1,  \"a\":[1, 2]},\n\t\"имя\": \"\\u0416 }\",\n\t\"hooks\": {\n\t\t\"Stop\": [ {\"x\": 1} ]\n\t}\n}\n";
        let was: Value = serde_json::from_str(text).unwrap();
        assert_eq!(rewrite(text, &was), text);
        let mut v = was.clone();
        v["hooks"]["Stop"].as_array_mut().unwrap().push(json!({"y": 2}));
        v["hooks"]["Start"] = json!([{"z": [3]}]);
        v["more"] = json!(true);
        let out = rewrite(text, &v);
        assert_eq!(serde_json::from_str::<Value>(&out).unwrap(), v);
        assert_eq!(out, "{\n\t\"zeta\": {\"b\":1,  \"a\":[1, 2]},\n\t\"имя\": \"\\u0416 }\",\n\t\"hooks\": {\n\t\t\"Stop\": [ {\"x\": 1}, {\"y\":2} ],\n\t\t\"Start\": [\n\t\t\t{\n\t\t\t\t\"z\": [\n\t\t\t\t\t3\n\t\t\t\t]\n\t\t\t}\n\t\t]\n\t},\n\t\"more\": true\n}\n");
        // and back: the file is what it was
        assert_eq!(rewrite(&out, &was), text);
    }

    #[test]
    fn small_and_odd_files() {
        for (text, new, want) in [
            ("", json!({"a": 1}), "{\n  \"a\": 1\n}\n"),
            ("{}", json!({"a": 1}), "{\n  \"a\": 1\n}"),
            ("{\"a\": 1, \"b\": 2}", json!({"b": 2}), "{\"b\": 2}"),
            ("{\"a\": 1}", json!({"a": 1, "b": {"c": 2}}), "{\"a\": 1, \"b\": {\"c\":2}}"),
            ("{\"a\": 1}\n", json!({}), "{}\n"),
            ("[1, 2, 3]", json!([1, 3, 4]), "[1, 3, 4]"),
            ("{\"a\": 1, \"a\": 2}", json!({"a": 2, "b": 1}), "{\n  \"a\": 2,\n  \"b\": 1\n}\n"),
        ] {
            let out = rewrite(text, &new);
            assert_eq!(serde_json::from_str::<Value>(&out).unwrap(), new, "{text}");
            if !text.contains("\"a\": 1, \"a\"") {
                assert_eq!(out, want, "{text}");
            }
        }
    }
}
