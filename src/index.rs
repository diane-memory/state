//! Deterministic code index: content hash, contract (export surface + HTTP routes), imports and
//! API usage for each file in each worktree. It is a derived cache (rebuildable from git), so it
//! lives outside the event log. It answers "who depends on this resource?" in microseconds.

use regex::Regex;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use serde_json::Value;
use std::path::{Path, PathBuf};
use crate::contracts::{mount, route_path, type_of, Ask};
use crate::sync::Mutex;
use crate::syntax::join_route;
use std::sync::{Arc, OnceLock};

pub const CODE_EXT: &[&str] = &["ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs", "py", "pyi", "rs", "go", "vue", "svelte"];

/// Contracts are hashed under a scheme: a contract computed by another scheme (an older State)
/// is not comparable, so the first version seen under the new one becomes the baseline instead
/// of a change everyone hears about. None: regular expressions; `t1`: syntax trees (tree-sitter);
/// `t2`: with defaults, abstract members and private fields marked, and without formatting.
pub const CONTRACT_SCHEME: &str = "t2";

pub fn contract_scheme(c: &str) -> &str {
    c.split_once(':').map(|x| x.0).unwrap_or("")
}

/// An export line as a machine that withholds its API shares it: a stable fingerprint, so
/// changes still show as lines removed and added, but not what they say. What a route answers
/// stays apart from the rest, since it is no break: `answer * api#…: api#…`, the route and the answer.
pub fn api_line(l: &str) -> String {
    let print = |l: &str| format!("api#{}", &hash_hex(l.as_bytes())[..12]);
    match l.strip_prefix("answer ").and_then(|a| a.split_once(": ")) {
        _ if withheld(l) => l.to_string(),
        Some((route, answer)) => format!("answer * {}: {}", print(route), print(answer)),
        None => print(l),
    }
}

/// Whether a surface line is such a fingerprint.
pub fn withheld(l: &str) -> bool {
    l.strip_prefix("answer * ").unwrap_or(l).starts_with("api#")
}

/// Whether two contract hashes can be compared at all (computed by the same scheme).
pub fn comparable(a: &Option<String>, b: &Option<String>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => contract_scheme(a) == contract_scheme(b),
        _ => true,
    }
}
const MAX_FILE: u64 = 512 * 1024;

pub fn fnv64(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in data {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

pub fn hash_hex(data: &[u8]) -> String {
    format!("{:016x}", fnv64(data))
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FileInfo {
    pub hash: String,
    pub contract: Option<String>,
    pub exports: BTreeSet<String>,
    /// repo-relative paths this file imports
    pub imports: BTreeSet<String>,
    pub api_used: BTreeSet<String>,
    pub api_provided: BTreeSet<String>,
    /// the text did not parse as a whole, so exports may be missing here
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub broken: bool,
    /// hashes of the names in its text (`contracts::names`), sorted, if it depends on anything:
    /// news of an API change says whether this file uses what changed. Not sent anywhere.
    #[serde(skip)]
    pub names: Vec<u32>,
    /// imported path -> the names this file takes from it (`*`: any of them)
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub uses: BTreeMap<String, BTreeSet<String>>,
    /// re-exports: imported path -> name offered here -> its name there (`*` -> `*`: every name;
    /// name -> `*`: the module itself)
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub passes: BTreeMap<String, BTreeMap<String, String>>,
    /// what it imports that is no file here, by the last part of the name (`./ui/card` → card):
    /// the file may be written later. Not sent anywhere.
    #[serde(skip)]
    pub missing: BTreeSet<String>,
}

fn name_hash(n: &str) -> u32 {
    fnv64(n.as_bytes()) as u32
}

impl FileInfo {
    /// Whether the text has this name; in doubt (a file of another machine,
    /// a fingerprint) yes.
    pub fn has(&self, n: &str) -> bool {
        n.starts_with("api#") || self.names.is_empty() || self.names.binary_search(&name_hash(n)).is_ok()
    }

    fn import(&mut self, path: String, names: impl IntoIterator<Item = String>, passes: impl IntoIterator<Item = (String, String)>) {
        self.uses.entry(path.clone()).or_default().extend(names);
        let mut passes = passes.into_iter().peekable();
        if passes.peek().is_some() {
            self.passes.entry(path.clone()).or_default().extend(passes);
        }
        self.imports.insert(path);
    }
}

/// The name an export line offers others: `export function load(id)` → load, `class User.name`
/// → User, `impl Engine: pub fn commit` → Engine. None: a route, or a name State cannot tell.
pub fn exported_name(line: &str) -> Option<&str> {
    const WORDS: &[&str] = &[
        "export", "async", "declare", "abstract", "function", "function*", "class", "interface", "type", "enum", "const", "let", "var", "namespace", "module", "def", "pub", "unsafe", "fn", "struct",
        "trait", "union", "static", "impl", "func", "macro",
    ];
    if line.starts_with("route ") || line.starts_with("answer ") || line.starts_with("api#") || line.starts_with("export *") && !line.starts_with("export * as ") {
        return None;
    }
    if line.starts_with("export default") {
        return Some("default");
    }
    // CommonJS: module.exports = f, module.exports.f, exports.f
    let line = match line.strip_prefix("module.exports") {
        Some(rest) if rest.starts_with('.') => &rest[1..],
        Some(_) => return Some("default"),
        None => line.strip_prefix("exports.").or(line.strip_prefix("export * as ")).unwrap_or(line),
    };
    // Go: func (s *Server) Serve() belongs to Server
    let line = line.strip_prefix("func (").and_then(|l| l.split_once(')')).map(|(r, _)| r.rsplit([' ', '*']).next().unwrap_or(r)).unwrap_or(line);
    // impl Drop for Engine, impl<T> List<T>: …
    let line = if line.starts_with("impl") { line.split_once(" for ").map(|x| x.1).unwrap_or(line) } else { line };
    let mut rest = line;
    loop {
        rest = rest.trim_start();
        if let Some(after) = rest.strip_prefix("pub(").or(rest.strip_prefix("impl<")).and_then(|r| r.split_once([')', '>'])) {
            rest = after.1;
            continue;
        }
        match rest.split_once(' ') {
            Some((w, after)) if WORDS.contains(&w) => rest = after,
            _ => break,
        }
    }
    let end = rest.find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).unwrap_or(rest.len());
    (end > 0).then(|| &rest[..end])
}

pub fn file_res(repo: &str, rel: &str) -> String {
    format!("file:{repo}/{rel}")
}
pub fn api_res(path: &str) -> String {
    format!("api:{path}")
}

pub fn is_code(rel: &str) -> bool {
    Path::new(rel).extension().and_then(|e| e.to_str()).map(|e| CODE_EXT.contains(&e)).unwrap_or(false)
}

struct Rx {
    js_import: Regex,
    js_require: Regex,
    py_from: Regex,
    py_import: Regex,
    route: Regex,
    py_route: Regex,
    used: Regex,
    py_used: Regex,
    next_method: Regex,
    ws: Regex,
    rs_path: Regex,
    rs_group: Regex,
    rs_any: Regex,
}

fn rx() -> &'static Rx {
    static R: OnceLock<Rx> = OnceLock::new();
    R.get_or_init(|| Rx {
        js_import: Regex::new(r#"(?m)(?:^|\s|;)(?:import|export)\s[^'";]*?from\s*['"]([^'"]+)['"]|(?:^|\s)import\s*\(?\s*['"]([^'"]+)['"]"#).unwrap(),
        js_require: Regex::new(r#"require\(\s*['"]([^'"]+)['"]\s*\)"#).unwrap(),
        py_from: Regex::new(r"(?m)^\s*from\s+(\.*)([\w\.]*)\s+import\s+([\w, \*]+)").unwrap(),
        py_import: Regex::new(r"(?m)^\s*import\s+([\w\.]+)").unwrap(),
        route: Regex::new(r#"\b(?:app|router|routes|server|r)\.(get|post|put|patch|delete)\(\s*['"`]([^'"`]+)['"`]"#).unwrap(),
        py_route: Regex::new(r#"@(?:app|router|bp|api)\.(get|post|put|patch|delete|route)\(\s*['"]([^'"]+)['"]"#).unwrap(),
        used: Regex::new(r#"(?:\bfetch|\b(?:axios|api|client|http|ky)\.(?:get|post|put|patch|delete))\(\s*['"`]([^'"`]+)['"`]"#).unwrap(),
        py_used: Regex::new(r#"\b(?:requests|httpx|client|session)\.(?:get|post|put|patch|delete)\(\s*f?['"]([^'"]+)['"]"#).unwrap(),
        next_method: Regex::new(r"export\s+(?:async\s+)?function\s+(GET|POST|PUT|PATCH|DELETE)\b").unwrap(),
        ws: Regex::new(r"\s+").unwrap(),
        rs_path: Regex::new(r"\b(crate|super|self)::((?:[a-z_][a-z0-9_]*::)*[A-Za-z_][A-Za-z0-9_]*)").unwrap(),
        rs_group: Regex::new(r"\b(crate|super|self)::\{([^}]*)\}").unwrap(),
        rs_any: Regex::new(r"\b[A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)+").unwrap(),
    })
}

fn norm_api(raw: &str) -> Option<String> {
    let mut s = raw.trim().to_string();
    if let Some(i) = s.find("://") {
        let rest = &s[i + 3..];
        s = rest.find('/').map(|j| rest[j..].to_string()).unwrap_or_else(|| "/".into());
    }
    // template pieces: `${base}/api/x` -> /api/x ; /users/${id} -> /users/*
    while let Some(i) = s.find("${") {
        let j = s[i..].find('}').map(|j| i + j + 1).unwrap_or(s.len());
        let star = if i == 0 { "" } else { "*" };
        s.replace_range(i..j, star);
    }
    if let Some(i) = s.find(['?', '#']) {
        s.truncate(i);
    }
    if !s.starts_with('/') || s.len() < 2 {
        return None;
    }
    // a parameter in any style -> *: `:id`, `<id>`, `{id}`, what a template puts in; what is
    // glued to a name is a query or a suffix (`/orders${query}`)
    let one = |p: &str| match p {
        _ if p.starts_with([':', '<', '{', '*']) || p.starts_with('%') && p.len() == 2 => "*".to_string(),
        _ => p.split('*').next().unwrap_or(p).to_string(),
    };
    let s: Vec<String> = s.split('/').map(one).collect();
    Some(s.join("/").trim_end_matches('/').to_string())
}

/// The path of a route a file serves: of a router, `/` is where it is mounted.
fn norm_route(raw: &str) -> Option<String> {
    norm_api(raw).or_else(|| matches!(raw.trim(), "" | "/").then(|| "/".into()))
}

fn clean(line: &str) -> String {
    let l = match line.find("//") {
        Some(i) if !line[..i].contains("://") => &line[..i],
        _ => line,
    };
    rx().ws.replace_all(l.trim(), " ").trim_end_matches([';', ',']).trim().to_string()
}

fn brace_delta(s: &str) -> i32 {
    s.chars().fold(0, |d, c| match c {
        '{' => d + 1,
        '}' => d - 1,
        _ => d,
    })
}

/// Export surface of JS/TS: exported functions (signature only), types/interfaces/enums (whole
/// block), constants (name only), classes (header only).
fn js_exports(content: &str) -> BTreeSet<String> {
    let lines: Vec<&str> = content.lines().collect();
    let mut out = BTreeSet::new();
    let mut i = 0;
    while i < lines.len() {
        let t = lines[i].trim_start();
        if !t.starts_with("export ") {
            i += 1;
            continue;
        }
        let is_block = ["export interface ", "export type ", "export enum ", "export declare ", "export const enum "]
            .iter()
            .any(|p| t.starts_with(p));
        if is_block {
            let mut acc = String::new();
            let mut depth = 0;
            let mut j = i;
            loop {
                let l = clean(lines[j]);
                depth += brace_delta(&l);
                if !acc.is_empty() && !l.is_empty() {
                    // keep member separators so field-level diffs stay readable
                    if acc.ends_with('{') || l.starts_with('}') || acc.ends_with(['|', '&', '=', '(', '<']) {
                        acc.push(' ');
                    } else {
                        acc.push_str("; ");
                    }
                }
                acc.push_str(&l);
                j += 1;
                let done = depth <= 0 && (acc.contains('{') || acc.ends_with(';') || !lines[j - 1].trim_end().ends_with(['=', '|', '&', '<', ',']));
                if done || j >= lines.len() || j - i > 80 {
                    break;
                }
            }
            out.insert(rx().ws.replace_all(&acc, " ").to_string());
            i = j;
            continue;
        }
        if t.starts_with("export class ") || t.starts_with("export abstract class ") || t.starts_with("export default class") {
            let head = clean(t);
            out.insert(head.split('{').next().unwrap_or("").trim().to_string());
            i += 1;
            continue;
        }
        if t.contains("function") || t.contains("=>") || (t.starts_with("export const ") && t.contains("= (")) || t.contains("= async") {
            // signature: accumulate until the body starts
            let mut acc = String::new();
            let mut j = i;
            loop {
                let l = clean(lines[j]);
                if !acc.is_empty() {
                    acc.push(' ');
                }
                acc.push_str(&l);
                j += 1;
                if acc.contains("=>") || acc.contains(") {") || acc.ends_with('{') || acc.contains("): ") && acc.contains('{') || j >= lines.len() || j - i > 20 {
                    break;
                }
            }
            let sig = if let Some(k) = acc.find("=>") {
                acc[..k].to_string()
            } else {
                // cut at the body brace that follows the parameter list
                let close = acc.rfind(')').unwrap_or(0);
                match acc[close..].find('{') {
                    Some(k) => acc[..close + k].to_string(),
                    None => acc.clone(),
                }
            };
            out.insert(rx().ws.replace_all(sig.trim(), " ").trim().to_string());
            i = j;
            continue;
        }
        // export const X = ... / export default ... / export { a, b }
        let l = clean(t);
        let name = l.split('=').next().unwrap_or(&l).trim().to_string();
        out.insert(name);
        i += 1;
    }
    out
}

fn py_exports(content: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let lines: Vec<&str> = content.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let l = lines[i];
        if l.starts_with("def ") || l.starts_with("async def ") || l.starts_with("class ") {
            let mut acc = String::new();
            let mut j = i;
            loop {
                if !acc.is_empty() {
                    acc.push(' ');
                }
                acc.push_str(lines[j].trim());
                j += 1;
                if acc.trim_end().ends_with(':') || j >= lines.len() || j - i > 15 {
                    break;
                }
            }
            if !acc.contains(" _") {
                out.insert(rx().ws.replace_all(acc.trim_end_matches(':'), " ").to_string());
            }
            i = j;
        } else {
            i += 1;
        }
    }
    out
}

fn rs_exports(content: &str) -> BTreeSet<String> {
    content
        .lines()
        .map(|l| l.trim())
        .filter(|l| l.starts_with("pub fn ") || l.starts_with("pub async fn ") || l.starts_with("pub struct ") || l.starts_with("pub enum ") || l.starts_with("pub trait "))
        .map(|l| clean(l.split('{').next().unwrap_or(l)))
        .collect()
}

fn go_exports(content: &str) -> BTreeSet<String> {
    content
        .lines()
        .filter(|l| {
            l.starts_with("func ") && {
                let rest = l.trim_start_matches("func ");
                let rest = if rest.starts_with('(') { rest.split(") ").nth(1).unwrap_or("") } else { rest };
                rest.chars().next().map(|c| c.is_uppercase()).unwrap_or(false)
            }
        })
        .map(|l| clean(l.split('{').next().unwrap_or(l)))
        .collect()
}

fn normalize_path(p: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

/// The first file a module path names: itself, with a TS/JS extension (`./db.js` also stands
/// for `./db.ts`), or a folder's index file.
fn probe_js(base: &str, exists: &dyn Fn(&str) -> bool) -> Option<String> {
    let base = normalize_path(base);
    let stripped = base.trim_end_matches(".js").to_string();
    let candidates = [
        base.clone(),
        format!("{stripped}.ts"),
        format!("{stripped}.tsx"),
        format!("{base}.ts"),
        format!("{base}.tsx"),
        format!("{base}.js"),
        format!("{base}.jsx"),
        format!("{base}.mjs"),
        format!("{base}/index.ts"),
        format!("{base}/index.tsx"),
        format!("{base}/index.js"),
    ];
    candidates.into_iter().find(|c| Path::new(c).extension().is_some() && exists(c))
}

/// A path the way a package declares it, found in the repository: the file or its TS source,
/// or for a build output the repository does not hold (`dist/x.js`) its source (`src/x.ts`).
fn locate_js(path: &str, exists: &dyn Fn(&str) -> bool) -> Option<String> {
    probe_js(path, exists).or_else(|| from_dist(&normalize_path(path)).and_then(|s| probe_js(&s, exists)))
}

/// `ui/dist/button.js` → `ui/src/button` (extension dropped, also `.d.ts`, `.mjs`, `.cjs`).
fn from_dist(p: &str) -> Option<String> {
    let src = match p.strip_prefix("dist/") {
        Some(rest) => format!("src/{rest}"),
        None if p.contains("/dist/") => p.replacen("/dist/", "/src/", 1),
        None => return None,
    };
    let exts = [".d.ts", ".d.mts", ".d.cts", ".js", ".mjs", ".cjs", ".jsx"];
    Some(exts.iter().find_map(|e| src.strip_suffix(e)).unwrap_or(&src).to_string())
}

/// `a/b` + `c` → `a/b/c`; an empty folder is the repository root.
fn join_rel(dir: &str, rel: &str) -> String {
    if dir.is_empty() {
        rel.to_string()
    } else {
        format!("{dir}/{rel}")
    }
}

/// The folder holding a repository path (`""` for the root), or None for the root itself.
fn parent_dir(rel: &str) -> Option<String> {
    match rel.rsplit_once('/') {
        Some((d, _)) => Some(d.to_string()),
        None if rel.is_empty() => None,
        None => Some(String::new()),
    }
}

/// What a `prefix*suffix` pattern (or an exact one) captures of `spec`.
fn star_match<'a>(pattern: &str, spec: &'a str) -> Option<&'a str> {
    match pattern.split_once('*') {
        None => (pattern == spec).then_some(""),
        Some((pre, suf)) => {
            let fits = spec.len() >= pre.len() + suf.len() && spec.starts_with(pre) && spec.ends_with(suf);
            fits.then(|| &spec[pre.len()..spec.len() - suf.len()])
        }
    }
}

/// JSONC (comments and trailing commas, as tsconfig allows) reduced to plain JSON.
fn strip_jsonc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.trim_start_matches('\u{feff}').chars().peekable();
    let mut in_str = false;
    while let Some(c) = chars.next() {
        if in_str {
            out.push(c);
            if c == '\\' {
                out.extend(chars.next());
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_str = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                while chars.next_if(|n| *n != '\n').is_some() {}
            }
            ('/', Some('*')) => {
                chars.next();
                let mut prev = ' ';
                for n in chars.by_ref() {
                    if prev == '*' && n == '/' {
                        break;
                    }
                    prev = n;
                }
                out.push(' ');
            }
            ('}' | ']', _) => {
                let end = out.trim_end().len();
                if out[..end].ends_with(',') {
                    out.truncate(end - 1);
                }
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

/// The `packages:` globs of a pnpm-workspace.yaml (a block or a flow list).
fn pnpm_packages(yaml: &str) -> Vec<String> {
    let unquote = |s: &str| s.trim().trim_matches(['\'', '"']).to_string();
    let mut out = Vec::new();
    let mut inside = false;
    for line in yaml.lines() {
        let t = line.split(" #").next().unwrap_or(line).trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if !line.starts_with([' ', '\t', '-']) {
            inside = false;
            if let Some(rest) = t.strip_prefix("packages:").map(str::trim) {
                if rest.starts_with('[') {
                    out.extend(rest.trim_matches(['[', ']']).split(',').map(unquote).filter(|s| !s.is_empty()));
                } else {
                    inside = true;
                }
            }
        } else if let Some(item) = t.strip_prefix('-').filter(|_| inside) {
            out.push(unquote(item));
        }
    }
    out
}

/// The text of a TOML value: `key = …` under `[section]`, a list up to its closing bracket.
/// Enough for a Cargo.toml, which State reads for crate names and folders only.
fn toml_raw(toml: &str, section: &str, key: &str) -> Option<String> {
    let header = format!("[{section}]");
    let mut lines = toml.lines().map(|l| l.split(" #").next().unwrap_or(l).trim()).filter(|l| !l.starts_with('#')).skip_while(|l| *l != header).skip(1).take_while(|l| !l.starts_with('[') || l.starts_with("[\""));
    let mut out = lines.by_ref().find_map(|l| l.strip_prefix(key).and_then(|r| r.trim_start().strip_prefix('=')).map(|v| v.trim().to_string()))?;
    while out.starts_with('[') && !out.contains(']') {
        out.push_str(lines.next()?);
    }
    Some(out)
}

fn toml_value(toml: &str, section: &str, key: &str) -> Option<String> {
    toml_raw(toml, section, key)?.split(['"', '\'']).nth(1).map(String::from)
}

fn toml_list(toml: &str, section: &str, key: &str) -> Vec<String> {
    toml_raw(toml, section, key).map(|v| v.split(['"', '\'']).skip(1).step_by(2).map(String::from).collect()).unwrap_or_default()
}

/// `@scope/name/sub/path` → (`@scope/name`, `sub/path`); `name/sub` → (`name`, `sub`).
fn split_package(spec: &str) -> Option<(&str, &str)> {
    let parts = if spec.starts_with('@') { 2 } else { 1 };
    let cut = spec.match_indices('/').nth(parts - 1).map(|(i, _)| i).unwrap_or(spec.len());
    let (name, rest) = spec.split_at(cut);
    let valid = !name.is_empty() && (parts == 1 || name.contains('/'));
    valid.then(|| (name, rest.trim_start_matches('/')))
}

/// An `exports` target flattened: a string, a list, or conditions (import, default, types,
/// require); `*` in a target takes what a pattern key captured.
fn export_conditions(v: &Value, star: &str, out: &mut Vec<String>) {
    match v {
        Value::String(s) => out.push(s.replace('*', star)),
        Value::Array(a) => a.iter().for_each(|x| export_conditions(x, star, out)),
        Value::Object(m) => {
            for c in ["import", "default", "types", "require"] {
                if let Some(x) = m.get(c) {
                    export_conditions(x, star, out);
                }
            }
        }
        _ => {}
    }
}

/// The paths a package.json `exports` gives a subpath (`.` or `./x`, also through `./*` keys).
fn export_targets(exports: &Value, key: &str) -> Vec<String> {
    let mut out = Vec::new();
    let map = exports.as_object().filter(|m| m.keys().any(|k| k.starts_with('.')));
    let Some(map) = map else {
        if key == "." {
            export_conditions(exports, "", &mut out);
        }
        return out;
    };
    if let Some(v) = map.get(key) {
        export_conditions(v, "", &mut out);
    } else if let Some((v, star)) = map.iter().filter(|(k, _)| k.contains('*')).find_map(|(k, v)| star_match(k, key).map(|s| (v, s))) {
        export_conditions(v, star, &mut out);
    }
    out
}

/// Module resolution settings of a tsconfig/jsconfig after `extends`: `baseUrl`, and `paths`
/// with the folder they are relative to when there is no `baseUrl` (repository-relative).
#[derive(Default)]
struct TsPaths {
    base_url: Option<String>,
    paths: Vec<(String, Vec<String>)>,
    paths_dir: String,
}

impl TsPaths {
    /// Settings a config inherits through `extends`, overriding what came before.
    fn inherit(&mut self, from: TsPaths) {
        if from.base_url.is_some() {
            self.base_url = from.base_url;
        }
        if !from.paths.is_empty() {
            self.paths = from.paths;
            self.paths_dir = from.paths_dir;
        }
    }

    /// Where `spec` may live: the `paths` entry that matches it (an exact key, else the longest
    /// prefix), then `baseUrl`/spec.
    fn targets(&self, spec: &str) -> Vec<String> {
        let base = self.base_url.as_deref().unwrap_or(&self.paths_dir);
        let best = self
            .paths
            .iter()
            .filter_map(|(k, t)| star_match(k, spec).map(|star| (if k.contains('*') { k.find('*').unwrap_or(0) } else { usize::MAX }, star, t)))
            .max_by_key(|(rank, _, _)| *rank);
        let mut out: Vec<String> = best.map(|(_, star, t)| t.iter().map(|t| join_rel(base, &t.replacen('*', star, 1))).collect()).unwrap_or_default();
        if let Some(b) = &self.base_url {
            out.push(join_rel(b, spec));
        }
        out
    }
}

/// A workspace package: its folder and its package.json.
struct Package {
    dir: String,
    manifest: Value,
}

/// What a repository's config files say about module paths (tsconfig/jsconfig `paths` and
/// `baseUrl`, package.json `workspaces`, pnpm-workspace.yaml, Cargo.toml), read from disk under
/// `root` like `exists` checks files there, each parsed once. Make one per index build, so the next build sees edited configs.
pub struct Configs {
    root: PathBuf,
    /// folder -> the nearest config above it, resolved
    tsconfigs: Mutex<HashMap<String, Option<Arc<TsPaths>>>>,
    packages: OnceLock<HashMap<String, Package>>,
    /// folder of a Rust file -> the crates code there can name -> the folder of their lib.rs
    crates: Mutex<HashMap<String, Arc<HashMap<String, String>>>>,
    /// (folder, first part of a module name) -> whether that folder holds such a module
    py_modules: Mutex<HashMap<(String, String), bool>>,
}

impl Configs {
    pub fn new(root: &Path) -> Self {
        Configs { root: root.to_path_buf(), tsconfigs: Mutex::new(HashMap::new()), packages: OnceLock::new(), crates: Mutex::new(HashMap::new()), py_modules: Mutex::new(HashMap::new()) }
    }

    /// The text of a repository file, if it is there and not huge.
    fn read(&self, rel: &str) -> Option<String> {
        let p = self.root.join(rel);
        let meta = std::fs::metadata(&p).ok()?;
        if !meta.is_file() || meta.len() > MAX_FILE {
            return None;
        }
        std::fs::read_to_string(p).ok()
    }

    /// The base URL of the HTTP client that the file `rel` offers as `name`.
    fn base_url(&self, rel: &str, name: &str) -> Option<String> {
        crate::syntax::base_url(Path::new(rel).extension()?.to_str()?, &self.read(rel)?, name)
    }

    /// A JSON or JSONC file parsed; None when missing or malformed.
    fn json(&self, rel: &str) -> Option<Value> {
        serde_json::from_str(&strip_jsonc(&self.read(rel)?)).ok()
    }

    /// One config's `baseUrl` and `paths` over those of the configs it `extends` (relative ones,
    /// a few levels deep).
    fn load_tsconfig(&self, rel: &str, depth: u8) -> Option<TsPaths> {
        let v = self.json(rel)?;
        let dir = parent_dir(rel).unwrap_or_default();
        let mut out = TsPaths::default();
        let extends: Vec<&str> = match &v["extends"] {
            Value::String(s) => vec![s.as_str()],
            Value::Array(a) => a.iter().filter_map(|x| x.as_str()).collect(),
            _ => vec![],
        };
        for ext in extends.into_iter().filter(|e| e.starts_with('.') && depth < 8) {
            let mut p = normalize_path(&join_rel(&dir, ext));
            if !p.ends_with(".json") && !self.root.join(&p).is_file() {
                p.push_str(".json");
            }
            if let Some(parent) = self.load_tsconfig(&p, depth + 1) {
                out.inherit(parent);
            }
        }
        let co = &v["compilerOptions"];
        if let Some(b) = co["baseUrl"].as_str() {
            out.base_url = Some(normalize_path(&join_rel(&dir, b)));
        }
        if let Some(map) = co["paths"].as_object() {
            let list = |t: &Value| t.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
            out.paths = map.iter().map(|(k, t)| (k.clone(), list(t))).collect();
            out.paths_dir = dir;
        }
        Some(out)
    }

    /// The tsconfig.json or jsconfig.json nearest at or above `dir`, cached per folder.
    fn tsconfig_for(&self, dir: &str) -> Option<Arc<TsPaths>> {
        let cache = || self.tsconfigs.lock().unwrap();
        let mut walked = Vec::new();
        let mut at = Some(dir.to_string());
        let found = loop {
            let Some(cur) = at else { break None };
            if let Some(hit) = cache().get(&cur) {
                break hit.clone();
            }
            let file = ["tsconfig.json", "jsconfig.json"].map(|f| join_rel(&cur, f)).into_iter().find(|f| self.root.join(f).is_file());
            at = parent_dir(&cur);
            walked.push(cur);
            if let Some(f) = file {
                break self.load_tsconfig(&f, 0).map(Arc::new);
            }
        };
        let mut c = cache();
        for w in walked {
            c.insert(w, found.clone());
        }
        found
    }

    /// The folders a workspace glob names: `dir`, `dir/*` or `dir/**` (exclusions are skipped).
    fn expand(&self, glob: &str) -> Vec<String> {
        if glob.starts_with('!') {
            return vec![];
        }
        let g = normalize_path(glob.trim());
        let under = |suffix: &str| g.strip_suffix(suffix).filter(|d| d.is_empty() || d.ends_with('/')).map(|d| d.trim_end_matches('/').to_string());
        if let Some(dir) = under("**") {
            self.subdirs(&dir, 3)
        } else if let Some(dir) = under("*") {
            self.subdirs(&dir, 1)
        } else if g.contains('*') {
            vec![]
        } else {
            vec![g]
        }
    }

    /// Folders below `dir`, `depth` levels down, leaving out node_modules and hidden ones.
    fn subdirs(&self, dir: &str, depth: u8) -> Vec<String> {
        let mut out = Vec::new();
        let Ok(entries) = std::fs::read_dir(self.root.join(dir)) else { return out };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || name == "node_modules" || !e.path().is_dir() {
                continue;
            }
            let sub = join_rel(dir, &name);
            if depth > 1 {
                out.extend(self.subdirs(&sub, depth - 1));
            }
            out.push(sub);
        }
        out.sort();
        out
    }

    /// Workspace packages by name, from the root package.json `workspaces` (a list, or an object
    /// with `packages`) and pnpm-workspace.yaml.
    fn packages(&self) -> &HashMap<String, Package> {
        self.packages.get_or_init(|| {
            let mut globs: Vec<String> = Vec::new();
            if let Some(v) = self.json("package.json") {
                let ws = &v["workspaces"];
                let list = ws.as_array().or_else(|| ws["packages"].as_array());
                globs.extend(list.into_iter().flatten().filter_map(|g| g.as_str().map(String::from)));
            }
            globs.extend(self.read("pnpm-workspace.yaml").map(|y| pnpm_packages(&y)).unwrap_or_default());
            let mut out = HashMap::new();
            for dir in globs.iter().flat_map(|g| self.expand(g)) {
                let Some(manifest) = self.json(&join_rel(&dir, "package.json")) else { continue };
                if let Some(name) = manifest["name"].as_str().map(String::from) {
                    out.entry(name).or_insert(Package { dir, manifest });
                }
            }
            out
        })
    }

    /// `@acme/ui` → the package's entry (`exports["."]`, `module`, `main`, `types`, then
    /// src/index, index); `@acme/ui/button` → that file inside it (`exports`, then the folder,
    /// then its src/).
    fn package_import(&self, spec: &str, exists: &dyn Fn(&str) -> bool) -> Option<String> {
        let (name, sub) = split_package(spec)?;
        let pkg = self.packages().get(name)?;
        let m = &pkg.manifest;
        let key = if sub.is_empty() { ".".to_string() } else { format!("./{sub}") };
        let mut targets = export_targets(&m["exports"], &key);
        if sub.is_empty() {
            targets.extend(["module", "main", "types", "typings"].iter().filter_map(|f| m[*f].as_str().map(String::from)));
            targets.extend(["src/index", "index"].map(String::from));
        } else {
            targets.extend([sub.to_string(), format!("src/{sub}")]);
        }
        targets.iter().find_map(|t| locate_js(&join_rel(&pkg.dir, t), exists))
    }

    /// The crates of the Cargo workspace (or lone package) `rel` belongs to, by the name code
    /// uses (`shop-core` → shop_core), with the folder of each one's lib.rs.
    fn crates_for(&self, rel: &str) -> Arc<HashMap<String, String>> {
        let dir = parent_dir(rel).unwrap_or_default();
        if let Some(c) = self.crates.lock().unwrap().get(&dir) {
            return c.clone();
        }
        let mut out = HashMap::new();
        let mut at = Some(dir.clone());
        while let Some(cur) = at {
            if let Some(toml) = self.read(&join_rel(&cur, "Cargo.toml")) {
                let members = toml_list(&toml, "workspace", "members");
                let nearby = toml.lines().filter_map(|l| l.split_once("path")).filter_map(|(_, r)| r.trim_start().strip_prefix('=')).filter_map(|r| r.split('"').nth(1)).map(String::from);
                let globs: Vec<String> = members.iter().cloned().chain(nearby).map(|m| join_rel(&cur, &m)).chain([cur.clone()]).collect();
                for d in globs.iter().flat_map(|g| self.expand(g)) {
                    let Some(t) = self.read(&join_rel(&d, "Cargo.toml")) else { continue };
                    let lib = toml_value(&t, "lib", "path").unwrap_or("src/lib.rs".into());
                    if let Some(name) = toml_value(&t, "lib", "name").or_else(|| toml_value(&t, "package", "name")).filter(|_| self.root.join(&d).join(&lib).is_file()) {
                        out.entry(name.replace('-', "_")).or_insert(parent_dir(&normalize_path(&join_rel(&d, &lib))).unwrap_or_default());
                    }
                }
                if !members.is_empty() || toml.contains("[workspace]") {
                    break;
                }
            }
            at = parent_dir(&cur);
        }
        let out = Arc::new(out);
        self.crates.lock().unwrap().insert(dir, out.clone());
        out
    }

    /// Whether `dir` holds a Python module or package named `name`.
    fn has_py(&self, dir: &str, name: &str) -> bool {
        let key = (dir.to_string(), name.to_string());
        if let Some(hit) = self.py_modules.lock().unwrap().get(&key) {
            return *hit;
        }
        let p = self.root.join(dir).join(name);
        let is = p.is_dir() || p.with_extension("py").is_file();
        self.py_modules.lock().unwrap().insert(key, is);
        is
    }

    /// The folder of a Go package of this repository, as `package_of` names it: by an import path
    /// under the name of the module `rel` is in, of one its go.mod replaces with a folder, or of
    /// another in the go.work above; an empty path is the package of `rel` itself.
    fn go_package(&self, rel: &str, path: &str) -> Option<String> {
        if path.is_empty() {
            return Some(format!("{}/", parent_dir(rel)?));
        }
        let mut at = parent_dir(rel);
        while let Some(cur) = at {
            let text: String = ["go.mod", "go.work"].iter().filter_map(|f| self.read(&join_rel(&cur, f))).collect();
            let named = text.split_whitespace().filter(|w| w.starts_with("./") || w.starts_with("../")).map(|d| normalize_path(&join_rel(&cur, d)));
            for dir in std::iter::once(cur.clone()).chain(named) {
                let manifest = self.read(&join_rel(&dir, "go.mod")).unwrap_or_default();
                let Some(module) = manifest.lines().find_map(|l| l.trim().strip_prefix("module ")) else { continue };
                let Some(rest) = path.strip_prefix(module.trim().trim_matches('"')).filter(|r| r.is_empty() || r.starts_with('/')) else { continue };
                let folder = normalize_path(&join_rel(&dir, rest));
                return self.root.join(&folder).is_dir().then(|| format!("{folder}/"));
            }
            at = parent_dir(&cur);
        }
        None
    }

    /// A bare specifier through the nearest tsconfig (`paths`, `baseUrl`), then workspace packages.
    fn resolve(&self, from_rel: &str, spec: &str, exists: &dyn Fn(&str) -> bool) -> Option<String> {
        let dir = parent_dir(from_rel).unwrap_or_default();
        let via_ts = self.tsconfig_for(&dir).and_then(|cfg| cfg.targets(spec).iter().find_map(|t| locate_js(t, exists)));
        via_ts.or_else(|| self.package_import(spec, exists))
    }
}

/// The repository file a JS/TS import names: relative specs (`./x`, `../y`), then, with the
/// repository's configs, tsconfig `paths`/`baseUrl` and workspace packages, then `@/` → `src/`.
fn resolve_js(from_rel: &str, spec: &str, exists: &dyn Fn(&str) -> bool, js: Option<&Configs>) -> Option<String> {
    if spec.starts_with('.') {
        let dir = Path::new(from_rel).parent().and_then(|p| p.to_str()).unwrap_or("");
        return probe_js(&format!("{dir}/{spec}"), exists);
    }
    if let Some(p) = js.and_then(|j| j.resolve(from_rel, spec, exists)) {
        return Some(p);
    }
    spec.strip_prefix("@/").and_then(|rest| probe_js(&format!("src/{rest}"), exists))
}

/// The folders an absolute Python import may start from: those above the importing file that are
/// not packages themselves (`backend/`, a script's own folder, the repository), nearest first,
/// each with its `src/`.
fn py_roots(from_rel: &str, first: &str, exists: &dyn Fn(&str) -> bool, cfg: Option<&Configs>) -> Vec<String> {
    let mut out = Vec::new();
    let mut at = parent_dir(from_rel);
    while let Some(dir) = at {
        if dir.is_empty() || !exists(&join_rel(&dir, "__init__.py")) {
            out.extend([dir.clone(), join_rel(&dir, "src")]);
        }
        at = parent_dir(&dir);
    }
    out.retain(|d| cfg.map(|c| c.has_py(d, first)).unwrap_or(true));
    out
}

/// The files a Python import names: the module (or a package's `__init__.py`) for the names it
/// defines, and for `from package import module` that module, with its name.
fn resolve_py<'n>(from_rel: &str, dots: &str, module: &str, names: &[&'n str], exists: &dyn Fn(&str) -> bool, cfg: Option<&Configs>) -> Vec<(String, Option<&'n str>)> {
    let path = module.replace('.', "/");
    let bases: Vec<String> = if dots.is_empty() {
        py_roots(from_rel, path.split('/').next().unwrap_or(""), exists, cfg).iter().map(|r| normalize_path(&join_rel(r, &path))).collect()
    } else {
        let up = "../".repeat(dots.len() - 1);
        vec![normalize_path(&format!("{}/{up}{path}", parent_dir(from_rel).unwrap_or_default()))]
    };
    let module_at = |base: &str| [format!("{base}.py"), join_rel(base, "__init__.py")].into_iter().find(|c| exists(c));
    for base in bases {
        let own = module_at(&base);
        let package = own.as_ref().map(|o| o.ends_with("__init__.py")).unwrap_or(true);
        let sub = |n: &&'n str| module_at(&join_rel(&base, n)).filter(|_| package && *n != "*").map(|m| (m, Some(*n)));
        let mut out: Vec<(String, Option<&str>)> = names.iter().filter_map(sub).collect();
        if names.is_empty() || out.len() < names.len() {
            out.extend(own.map(|o| (o, None)));
        }
        if !out.is_empty() {
            return out;
        }
    }
    vec![]
}

/// The folder of the crate a Rust file belongs to (the nearest one up with main.rs or lib.rs).
fn rs_crate_root(rel: &str, exists: &dyn Fn(&str) -> bool) -> Option<String> {
    let mut d = Path::new(rel).parent();
    while let Some(dir) = d {
        let ds = dir.to_str().unwrap_or("");
        let join = |f: &str| if ds.is_empty() { f.to_string() } else { format!("{ds}/{f}") };
        if exists(&join("main.rs")) || exists(&join("lib.rs")) {
            return Some(ds.to_string());
        }
        d = dir.parent();
    }
    None
}

/// `crate::git::resolve` used in `src/hooks.rs` → `src/git.rs` and what is left of the path
/// (`resolve`): the longest module path that is a file (`a/b.rs`, `a/b/mod.rs`, then `a.rs`,
/// `a/mod.rs`), else the crate's own lib.rs or main.rs. None when that is the file itself.
fn resolve_rs(rel: &str, root: &str, path: &[String], exists: &dyn Fn(&str) -> bool) -> Option<(String, Vec<String>)> {
    let me: Vec<String> = {
        let inner = rel.strip_prefix(root).unwrap_or(rel).trim_start_matches('/').trim_end_matches(".rs");
        let mut segs: Vec<String> = inner.split('/').map(|x| x.to_string()).collect();
        // (a test or an example is the root of a crate of its own)
        let alone = segs.len() == 1 && !["lib.rs", "main.rs"].iter().any(|f| exists(&join_rel(root, f)));
        if alone || matches!(segs.last().map(|x| x.as_str()), Some("mod" | "main" | "lib")) {
            segs.pop();
        }
        segs
    };
    let supers = path.iter().take_while(|s| *s == "super").count();
    // a path into this crate, or into another one by its name
    let here = matches!(path.first().map(|s| s.as_str()), Some("crate" | "self" | "super"));
    let mut segs: Vec<String> = match path.first().map(|s| s.as_str()) {
        Some("self") => me,
        Some("super") => me[..me.len().saturating_sub(supers)].to_vec(),
        _ => vec![],
    };
    segs.extend(path[supers.max(1)..].iter().cloned());
    for n in (0..=segs.len()).rev() {
        let m = segs[..n].join("/");
        let files: Vec<String> = match n {
            0 if here => vec!["lib.rs".into(), "main.rs".into()],
            0 => vec!["lib.rs".into()],
            _ => vec![format!("{m}.rs"), format!("{m}/mod.rs")],
        };
        let files: Vec<String> = files.iter().map(|f| join_rel(root, f)).collect();
        if files.iter().any(|f| f == rel) {
            return None;
        }
        if let Some(f) = files.into_iter().find(|f| exists(f)) {
            return Some((f, segs[n..].to_vec()));
        }
    }
    None
}

/// The Rust imports of a file: every `use`, and every path written out in the code.
fn rust_imports(rel: &str, fx: &crate::syntax::Facts, exists: &dyn Fn(&str) -> bool, cfg: Option<&Configs>, info: &mut FileInfo) {
    use crate::syntax::Module;
    let root = rs_crate_root(rel, exists).or_else(|| parent_dir(rel)).unwrap_or_default();
    let find = |path: &[String]| -> Option<(String, Vec<String>)> {
        let mut path = path.to_vec();
        for _ in 0..4 {
            let first = path.first()?.clone();
            if matches!(first.as_str(), "crate" | "self" | "super") {
                return resolve_rs(rel, &root, &path, exists);
            }
            if matches!(first.as_str(), "std" | "core" | "alloc") {
                return None;
            }
            // a name this file gave: `mod user;`, `use crate::user;`; else a crate next door
            match fx.local.get(&first).filter(|p| p.first() != Some(&first)) {
                Some(p) => path.splice(0..1, p.iter().cloned()),
                None => {
                    let lib = cfg?.crates_for(rel).get(&first)?.clone();
                    return resolve_rs(rel, &lib, &path, exists);
                }
            };
        }
        None
    };
    // `crate::late::go`, before late.rs is there
    let module = |rest: &[String]| rest.first().filter(|m| rest.len() > 1 && m.starts_with(|c: char| c.is_ascii_lowercase())).cloned();
    for i in &fx.imports {
        let Module::Rs(path) = &i.from else { continue };
        if let Some((file, rest)) = find(path) {
            let there = rest.first().cloned();
            info.missing.extend(module(&rest));
            let passes: Vec<(String, String)> = i.passes.keys().map(|here| (here.clone(), there.clone().unwrap_or("*".into()))).collect();
            info.import(file, there, passes);
        }
    }
    let code = fx.code_only.as_deref().unwrap_or_default();
    for m in rx().rs_any.find_iter(code) {
        let path: Vec<String> = m.as_str().split("::").map(String::from).collect();
        let depth = fx.inline_mods.iter().filter(|(a, z)| *a <= m.start() && m.start() < *z).count();
        if let Some((file, rest)) = crate::syntax::rs_outside(&path, depth).and_then(|p| find(&p)) {
            info.missing.extend(module(&rest));
            info.import(file, rest.into_iter().next(), []);
        }
    }
}

pub fn analyze(rel: &str, content: &str, exists: &dyn Fn(&str) -> bool) -> FileInfo {
    analyze_with(rel, content, exists, None)
}

/// `analyze`, also resolving bare JS/TS imports (tsconfig `paths`/`baseUrl`, workspace packages)
/// through the repository's configs in `js`: one `Configs` per index build.
pub fn analyze_with(rel: &str, content: &str, exists: &dyn Fn(&str) -> bool, js: Option<&Configs>) -> FileInfo {
    let mut info = analyze_api(rel, content, exists, js);
    if !info.imports.is_empty() || !info.api_used.is_empty() {
        crate::contracts::names(content, &mut |n| info.names.push(name_hash(n)));
        info.names.sort_unstable();
        info.names.dedup();
        info.names.shrink_to_fit();
    }
    info
}

fn analyze_api(rel: &str, content: &str, exists: &dyn Fn(&str) -> bool, js: Option<&Configs>) -> FileInfo {
    let ext = Path::new(rel).extension().and_then(|e| e.to_str()).unwrap_or("");
    // STATE_INDEX=regex: the older scan by regular expressions, kept as an escape hatch
    if std::env::var("STATE_INDEX").map(|v| v != "regex").unwrap_or(true) {
        if let Some(fx) = crate::syntax::facts(ext, content) {
            return from_syntax(rel, content, fx, exists, js);
        }
    }
    analyze_regex(rel, content, exists, js)
}

fn from_syntax(rel: &str, content: &str, fx: crate::syntax::Facts, exists: &dyn Fn(&str) -> bool, js: Option<&Configs>) -> FileInfo {
    use crate::syntax::Module;
    let r = rx();
    let mut info = FileInfo { hash: hash_hex(content.as_bytes()), broken: fx.broken, ..Default::default() };
    if rel.ends_with(".rs") {
        rust_imports(rel, &fx, exists, js, &mut info);
    }
    let mut contract = fx.exports;
    let mounted = |m: &crate::syntax::Mount, name: &str, from: &str| format!("route MOUNT {}/** = {name} from {from}", norm_api(&m.prefix).unwrap_or_default());
    // (a router of this file at no other path is as good as its routes)
    contract.extend(fx.mounts.iter().filter(|m| m.import.is_none() && norm_api(&m.prefix).is_some()).map(|m| mounted(m, &m.name, rel)));
    let mut api_used = fx.api_used;
    for (at, i) in fx.imports.into_iter().enumerate() {
        let mounts = || fx.mounts.iter().filter(|m| m.import == Some(at));
        match &i.from {
            Module::Js(spec) => {
                let found = resolve_js(rel, spec, exists, js);
                for (_, name, path) in fx.api_through.iter().filter(|(i, ..)| *i == at) {
                    let base = found.as_ref().and_then(|p| js?.base_url(p, name)).unwrap_or_default();
                    api_used.push(join_route(&base, path));
                }
                match found {
                    Some(p) => {
                        contract.extend(mounts().map(|m| mounted(m, if m.name == "*" && !m.member.is_empty() { &m.member } else { &m.name }, &p)));
                        info.import(p, i.names.into_keys(), i.passes)
                    }
                    None => info.missing.extend(spec.contains('/').then(|| module_name(spec).to_string())),
                }
            }
            Module::Py { dots, module, whole } => {
                let names: Vec<&str> = i.names.keys().map(|n| n.as_str()).filter(|_| !whole).collect();
                let found = resolve_py(rel, dots, module, &names, exists, js);
                let modules: Vec<&str> = found.iter().filter_map(|(_, n)| *n).collect();
                // what a package does not have as a module may be one that is yet to be written
                match found.iter().find(|(_, n)| n.is_none()) {
                    Some((p, _)) if !p.ends_with("__init__.py") => {}
                    _ => info.missing.extend(names.iter().filter(|n| !modules.contains(n)).chain(&module.rsplit('.').next().filter(|_| found.is_empty())).map(|n| n.to_string())),
                }
                // names a module imported are there for others to take from it
                let passes = |f: &dyn Fn(&str) -> bool| i.passes.iter().filter(|(_, there)| f(there)).map(|(h, t)| (h.clone(), t.clone())).collect::<Vec<_>>();
                // and a package offers them on purpose
                if rel.ends_with("/__init__.py") && !found.is_empty() {
                    contract.extend(i.passes.keys().filter(|n| *n != "*" && !n.starts_with('_')).cloned());
                }
                for (p, module) in &found {
                    let named = |m: &&crate::syntax::Mount| module.map_or(!modules.contains(&m.name.as_str()), |n| n == m.name);
                    contract.extend(mounts().filter(named).map(|m| mounted(m, if module.is_none() { &m.name } else if m.member.is_empty() { "*" } else { &m.member }, p)));
                    match module {
                        // from package import module: what is taken are the members used on it
                        Some(m) => info.import(p.clone(), i.names[*m].iter().cloned(), passes(&|t| t == *m).into_iter().map(|(h, _)| (h, "*".into()))),
                        None => info.import(p.clone(), i.names.keys().filter(|n| !modules.contains(&n.as_str())).cloned(), passes(&|t| !modules.contains(&t))),
                    }
                }
            }
            Module::Go(path) => {
                if let Some(p) = js.and_then(|c| c.go_package(rel, path)).filter(|_| !i.names.is_empty()) {
                    info.import(p, i.names.into_keys(), []);
                }
            }
            Module::Rs(_) => {}
        }
    }
    for (m, p) in &fx.routes {
        if let Some(p) = norm_route(p) {
            contract.insert(format!("route {m} {p}"));
            info.api_provided.insert(p);
        }
    }
    for (m, p, answer) in fx.answers.iter().filter(|(_, p, _)| !p.is_empty()) {
        contract.extend(norm_route(p).map(|p| format!("answer {m} {p}: {answer}")));
    }
    // Next.js app router: app/api/x/route.ts exporting GET/POST
    if rel.contains("/api/") && Path::new(rel).file_stem().map(|s| s == "route").unwrap_or(false) {
        let route = format!("/{}", Path::new(rel).parent().and_then(|p| p.to_str()).unwrap_or(""));
        let route = route.split("/app/").last().map(|s| format!("/{}", s.trim_start_matches('/'))).unwrap_or(route);
        let route = route.trim_start_matches("/app").to_string();
        if let Some(p) = norm_api(&route.replace('[', ":").replace(']', "")) {
            contract.extend(fx.answers.iter().filter(|(_, p, _)| p.is_empty()).map(|(m, _, answer)| format!("answer {m} {p}: {answer}")));
            let methods: Vec<String> = contract.iter().filter_map(|e| r.next_method.captures(e).map(|c| c[1].to_string())).collect();
            for m in methods {
                contract.insert(format!("route {m} {p}"));
            }
            info.api_provided.insert(p);
        }
    }
    for u in &api_used {
        if let Some(p) = norm_api(u) {
            if !info.api_provided.contains(&p) {
                info.api_used.insert(p);
            }
        }
    }
    info.imports.remove(rel);
    info.uses.remove(rel);
    info.passes.remove(rel);
    if !contract.is_empty() {
        let joined: Vec<&str> = contract.iter().map(|s| s.as_str()).collect();
        info.contract = Some(format!("{CONTRACT_SCHEME}:{}", hash_hex(joined.join("\n").as_bytes())));
    }
    // (the contract above tells a changed value from the same one, without showing it)
    info.exports = contract.iter().map(|l| crate::secrets::redact_signature(l)).collect();
    info
}

fn analyze_regex(rel: &str, content: &str, exists: &dyn Fn(&str) -> bool, js: Option<&Configs>) -> FileInfo {
    let r = rx();
    let ext = Path::new(rel).extension().and_then(|e| e.to_str()).unwrap_or("");
    let mut info = FileInfo { hash: hash_hex(content.as_bytes()), ..Default::default() };
    let mut contract: BTreeSet<String> = BTreeSet::new();
    match ext {
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "vue" | "svelte" => {
            contract.extend(js_exports(content));
            for c in r.js_import.captures_iter(content) {
                if let Some(m) = c.get(1).or_else(|| c.get(2)) {
                    if let Some(p) = resolve_js(rel, m.as_str(), exists, js) {
                        info.imports.insert(p);
                    }
                }
            }
            for c in r.js_require.captures_iter(content) {
                if let Some(p) = resolve_js(rel, &c[1], exists, js) {
                    info.imports.insert(p);
                }
            }
            for c in r.route.captures_iter(content) {
                if let Some(p) = norm_api(&c[2]) {
                    contract.insert(format!("route {} {}", c[1].to_uppercase(), p));
                    info.api_provided.insert(p);
                }
            }
            // Next.js app router: app/api/x/route.ts exporting GET/POST
            if rel.contains("/api/") && Path::new(rel).file_stem().map(|s| s == "route").unwrap_or(false) {
                let route = format!("/{}", Path::new(rel).parent().and_then(|p| p.to_str()).unwrap_or(""));
                let route = route.split("/app/").last().map(|s| format!("/{}", s.trim_start_matches('/'))).unwrap_or(route);
                let route = route.trim_start_matches("/app").to_string();
                if let Some(p) = norm_api(&route.replace('[', ":").replace(']', "")) {
                    for c in r.next_method.captures_iter(content) {
                        contract.insert(format!("route {} {}", &c[1], p));
                    }
                    info.api_provided.insert(p);
                }
            }
            for c in r.used.captures_iter(content) {
                if let Some(p) = norm_api(&c[1]) {
                    if !info.api_provided.contains(&p) {
                        info.api_used.insert(p);
                    }
                }
            }
        }
        "py" => {
            contract.extend(py_exports(content));
            for c in r.py_from.captures_iter(content) {
                let names: Vec<&str> = c[3].split(',').map(|n| n.trim()).filter(|n| !n.is_empty()).collect();
                info.imports.extend(resolve_py(rel, &c[1], &c[2], &names, exists, js).into_iter().map(|x| x.0));
            }
            for c in r.py_import.captures_iter(content) {
                info.imports.extend(resolve_py(rel, "", &c[1], &[], exists, js).into_iter().map(|x| x.0));
            }
            for c in r.py_route.captures_iter(content) {
                if let Some(p) = norm_api(&c[2]) {
                    contract.insert(format!("route {} {}", c[1].to_uppercase(), p));
                    info.api_provided.insert(p);
                }
            }
            for c in r.py_used.captures_iter(content) {
                if let Some(p) = norm_api(&c[1]) {
                    info.api_used.insert(p);
                }
            }
        }
        "rs" => {
            contract.extend(rs_exports(content));
            if let Some(root) = rs_crate_root(rel, exists) {
                let find = |base: &str, path: &str| {
                    let path: Vec<String> = std::iter::once(base).chain(path.split("::").map(|x| x.trim())).filter(|x| !x.is_empty() && !x.starts_with('{')).map(String::from).collect();
                    resolve_rs(rel, &root, &path, exists).map(|x| x.0)
                };
                info.imports.extend(r.rs_path.captures_iter(content).filter_map(|c| find(&c[1], &c[2])));
                for c in r.rs_group.captures_iter(content) {
                    info.imports.extend(c[2].split(',').filter_map(|item| find(&c[1], item)));
                }
            }
        }
        "go" => contract.extend(go_exports(content)),
        _ => {}
    }
    info.imports.remove(rel);
    if !contract.is_empty() {
        let joined: Vec<&str> = contract.iter().map(|s| s.as_str()).collect();
        info.contract = Some(hash_hex(joined.join("\n").as_bytes()));
    }
    // (the contract above tells a changed value from the same one, without showing it)
    info.exports = contract.iter().map(|l| crate::secrets::redact_signature(l)).collect();
    info
}

pub fn analyze_path(root: &Path, rel: &str) -> Option<FileInfo> {
    let p = root.join(rel);
    let meta = std::fs::metadata(&p).ok()?;
    if !meta.is_file() || meta.len() > MAX_FILE {
        return None;
    }
    let content = std::fs::read_to_string(&p).ok()?;
    let exists = |r: &str| root.join(r).is_file();
    Some(analyze_with(rel, &content, &exists, Some(&Configs::new(root))))
}

// ---------------------------------------------------------------- the index

#[derive(Default)]
pub struct Index {
    /// resource id -> worktree path -> info. Worktrees of one repository share almost every file,
    /// so identical versions share one analysed `FileInfo` (interned by git blob id).
    pub files: HashMap<String, HashMap<String, Arc<FileInfo>>>,
    /// "resource@blob" -> analysed version, so a file is parsed once however many worktrees hold it
    pub blobs: HashMap<String, Arc<FileInfo>>,
    pub scanned: HashSet<String>,
    pub scan_ms: BTreeMap<String, u128>,
    /// reverse maps, maintained on every put/remove so impact queries never scan the whole index.
    /// The counts are per (source, worktree) occurrence, so a source disappears only when no
    /// worktree's version of it still has the edge.
    importers: HashMap<String, HashMap<String, u32>>,
    api_users: HashMap<String, HashMap<String, u32>>,
    api_providers: HashMap<String, HashMap<String, u32>>,
    /// a name that some file imports and no file has -> those files
    waiting: HashMap<String, HashMap<String, u32>>,
    /// repository -> its files that mount routers
    mounting: HashMap<String, HashMap<String, u32>>,
    /// a Go package (`package_of`) -> its files
    packages: HashMap<String, HashMap<String, u32>>,
}

/// The start of a link of `Index::type_between`; the file in between follows.
pub const TYPE_BETWEEN: &str = "imports a type through ";

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Dependent {
    pub resource: String,
    pub via: String,
}

/// The name others import a file by: `ui/card.tsx`, `card/index.ts`, `card/__init__.py`, `./ui/card` → card.
fn module_name(path: &str) -> &str {
    let mut parts = path.rsplit('/').map(|p| p.split('.').next().unwrap_or(p));
    let last = parts.next().unwrap_or("");
    if matches!(last, "index" | "__init__" | "mod") { parts.next().unwrap_or(last) } else { last }
}

fn repo_of(res: &str) -> &str {
    res.strip_prefix("file:").and_then(|r| r.split_once('/')).map(|x| x.0).unwrap_or("")
}

/// The path inside the repository of a `file:` resource.
fn path_of(res: &str) -> &str {
    res.strip_prefix("file:").and_then(|r| r.split_once('/')).map(|x| x.1).unwrap_or(res)
}

/// What stands for the package of a Go file among imports: its folder, with a slash at the end.
/// Tests offer others nothing.
fn package_of(path: &str) -> Option<String> {
    let go = path.ends_with(".go") && !path.ends_with("_test.go");
    go.then(|| format!("{}/", parent_dir(path).unwrap_or_default()))
}

/// Of `names` in a module, those a re-export offers, by the name it gives them.
fn handed_on(passes: &BTreeMap<String, String>, names: &BTreeSet<String>) -> Vec<String> {
    let mut out: Vec<String> = passes.iter().filter(|(here, there)| *here != "*" && (*there == "*" || names.contains(*there))).map(|(here, _)| here.clone()).collect();
    if passes.contains_key("*") {
        out.extend(names.iter().filter(|n| *n != "default").cloned());
    }
    out
}

/// The other way: what taking `names` from the file with these re-exports takes from the module.
fn taken_from(passes: &BTreeMap<String, String>, names: &BTreeSet<String>) -> BTreeSet<String> {
    if names.contains("*") {
        return passes.values().cloned().collect();
    }
    let star = passes.contains_key("*");
    names.iter().filter_map(|n| passes.get(n).cloned().or((star && n != "default").then(|| n.clone()))).collect()
}

/// Of `names`, those not yet noted for `file`, which are noted now.
fn unseen(seen: &mut HashMap<String, BTreeSet<String>>, file: &str, names: impl IntoIterator<Item = String>) -> BTreeSet<String> {
    let known = seen.entry(file.to_string()).or_default();
    names.into_iter().filter(|n| known.insert(n.clone())).collect()
}

pub fn same_repo(a: &str, b: &str) -> bool {
    repo_of(a) == repo_of(b)
}

fn bump(map: &mut HashMap<String, HashMap<String, u32>>, key: String, src: &str, up: bool) {
    let m = map.entry(key.clone()).or_default();
    let c = m.entry(src.to_string()).or_insert(0);
    if up {
        *c += 1;
    } else {
        *c = c.saturating_sub(1);
        if *c == 0 {
            m.remove(src);
        }
        if m.is_empty() {
            map.remove(&key);
        }
    }
}

impl Index {
    pub fn get(&self, res: &str, wt: &str) -> Option<&FileInfo> {
        self.files.get(res).and_then(|m| m.get(wt)).map(|a| a.as_ref())
    }

    fn account(&mut self, res: &str, info: &FileInfo, up: bool) {
        let repo = repo_of(res).to_string();
        for i in &info.imports {
            bump(&mut self.importers, file_res(&repo, i), res, up);
        }
        for api in &info.api_used {
            bump(&mut self.api_users, api.clone(), res, up);
        }
        for api in &info.api_provided {
            bump(&mut self.api_providers, api.clone(), res, up);
        }
        for name in &info.missing {
            bump(&mut self.waiting, format!("{repo}/{name}"), res, up);
        }
        if info.exports.iter().any(|l| l.starts_with("route MOUNT ")) {
            bump(&mut self.mounting, repo.clone(), res, up);
        }
        if let Some(p) = package_of(path_of(res)) {
            bump(&mut self.packages, file_res(&repo, &p), res, up);
        }
    }

    pub fn put(&mut self, res: String, wt: &str, info: Arc<FileInfo>) -> Option<Arc<FileInfo>> {
        self.account(&res, &info, true);
        let old = self.files.entry(res.clone()).or_default().insert(wt.to_string(), info);
        if let Some(o) = &old {
            self.account(&res, o, false);
        }
        old
    }

    pub fn remove(&mut self, res: &str, wt: &str) -> Option<Arc<FileInfo>> {
        let old = self.files.get_mut(res).and_then(|m| m.remove(wt));
        if let Some(o) = &old {
            self.account(res, o, false);
        }
        old
    }

    /// The files of a worktree that import something by the name of `res` which was no file.
    pub fn waiting_for(&self, res: &str, wt: &str) -> Vec<String> {
        let name = module_name(path_of(res));
        let by = self.waiting.get(&format!("{}/{name}", repo_of(res))).into_iter().flat_map(|m| m.keys());
        by.filter(|r| self.get(r, wt).is_some_and(|f| f.missing.contains(name))).map(|r| path_of(r).to_string()).collect()
    }

    /// A worktree is gone: what only it held depends on nothing any more.
    pub fn forget(&mut self, wt: &str) {
        let had: Vec<String> = self.files.iter().filter(|(_, m)| m.contains_key(wt)).map(|(r, _)| r.clone()).collect();
        for res in had {
            self.remove(&res, wt);
        }
        self.files.retain(|_, m| !m.is_empty());
        self.blobs.retain(|_, a| Arc::strong_count(a) > 1);
        self.scanned.remove(wt);
        self.scan_ms.remove(wt);
    }

    /// The versions of a file the worktrees hold (most hold the same one, which counts once in a row).
    fn any_version(&self, res: &str) -> impl Iterator<Item = &FileInfo> {
        let mut last = std::ptr::null();
        self.files.get(res).into_iter().flat_map(|m| m.values()).filter(move |a| std::mem::replace(&mut last, Arc::as_ptr(a)) != Arc::as_ptr(a)).map(|a| a.as_ref())
    }

    /// The names a file offers in any worktree, as far as its surface tells.
    fn defines(&self, res: &str) -> BTreeSet<&str> {
        self.any_version(res).flat_map(|f| f.exports.iter().filter_map(|l| exported_name(l))).collect()
    }

    /// The names of a Go package that `names` lead to by the types in their declarations, or, with
    /// `back`, those that lead to them: `New` gives a `Store`, whose `Get` gives a `User`.
    fn led_to(&self, package: &str, mut names: BTreeSet<String>, back: bool) -> BTreeSet<String> {
        let files = self.packages.get(package).into_iter().flat_map(|m| m.keys());
        let lines = files.flat_map(|r| self.any_version(r)).flat_map(|f| &f.exports);
        let lines: Vec<(&str, &String)> = lines.filter_map(|l| Some((exported_name(l)?, l))).collect();
        // (also an unexported type: `func New() *store`)
        let known: HashSet<&str> = lines.iter().map(|(n, _)| *n).chain(names.iter().map(|n| n.as_str())).collect();
        let words = |l: &str| crate::contracts::words(l).filter(|w| known.contains(w)).map(String::from).collect::<BTreeSet<String>>();
        let mut lines: Vec<(&str, BTreeSet<String>)> = lines.iter().map(|(n, l)| (*n, words(l))).collect();
        loop {
            let before = lines.len();
            lines.retain(|(name, words)| {
                let met = if back { !words.is_disjoint(&names) } else { names.contains(*name) };
                match (met, back) {
                    (true, true) => names.extend([name.to_string()]),
                    (true, false) => names.extend(words.iter().cloned()),
                    _ => {}
                }
                !met
            });
            if lines.len() == before {
                return names;
            }
        }
    }

    /// Resources (in any worktree) that depend on `res`: importers, and users of the HTTP routes it serves.
    pub fn dependents(&self, res: &str) -> BTreeSet<Dependent> {
        self.dependents_of_change(res, &[], &[])
    }

    /// Who depends on `res` through what a change of its surface removed and added: whoever
    /// calls a route among those lines (also one that is gone by now), whoever imports the file
    /// when there are other lines, and whoever takes one of its names through a file that hands
    /// it on. Without lines: everyone who depends on it.
    pub fn dependents_of_change(&self, res: &str, removed: &[String], added: &[String]) -> BTreeSet<Dependent> {
        let mut out = BTreeSet::new();
        if let Some(api) = res.strip_prefix("api:") {
            for r in self.api_users.get(api).into_iter().flat_map(|m| m.keys()) {
                out.insert(Dependent { resource: r.clone(), via: format!("calls {api}") });
            }
            return out;
        }
        let repo = repo_of(res);
        let lines = || removed.iter().chain(added);
        if self.concerns(res, "imports", lines()) {
            for r in self.importers.get(res).into_iter().flat_map(|m| m.keys()) {
                if r != res {
                    out.insert(Dependent { resource: r.clone(), via: "imports".into() });
                }
            }
            let mut names = self.defines(res);
            names.extend(removed.iter().filter_map(|l| exported_name(l)));
            let mut names: BTreeSet<String> = names.into_iter().map(String::from).collect();
            // an importer of a Go package has nothing to do with most of its files: it counts for
            // the names that changed, and what leads to them
            if let Some(p) = package_of(path_of(res)) {
                let changed: BTreeSet<&str> = lines().filter_map(|l| exported_name(l)).collect();
                names.retain(|n| changed.is_empty() || changed.contains(n.as_str()));
                names = self.led_to(&file_res(repo, &p), names, true);
            }
            self.through(res, names, &mut out);
            let types: BTreeSet<String> = removed.iter().filter_map(|l| type_of(l)).map(String::from).collect();
            let types = if types.is_empty() { HashMap::new() } else { self.offered(res, types) };
            let between: BTreeSet<&String> = types.keys().filter_map(|f| self.importers.get(f)).flat_map(|m| m.keys()).filter(|m| *m != res).collect();
            let linked: BTreeSet<String> = out.iter().map(|d| d.resource.clone()).collect();
            for r in between.into_iter().filter_map(|m| self.importers.get(m)).flat_map(|m| m.keys()).filter(|r| *r != res && !linked.contains(*r)) {
                out.extend(self.type_between(r, &types).map(|via| Dependent { resource: r.clone(), via }));
            }
        }
        let mut routes: BTreeSet<&str> = removed.iter().filter_map(|l| route_path(l)).collect();
        routes.extend(self.any_version(res).flat_map(|f| f.exports.iter().filter_map(|l| route_path(l)).chain(f.api_provided.iter().map(|p| p.as_str()))));
        routes.retain(|p| lines().next().is_none() || lines().any(|l| withheld(l) || route_path(l) == Some(p)));
        let at = self.mounted_at(res);
        let (mounts, routes): (Vec<&str>, Vec<&str>) = routes.into_iter().partition(|p| mount(p).is_some());
        let paths: HashSet<String> = routes.iter().flat_map(|p| at.iter().map(move |q| join_route(q, p))).collect();
        for (api, users) in self.api_users.iter().filter(|(api, _)| paths.contains(*api) || mounts.iter().any(|p| self.serves(res, &at, p, api))) {
            for r in users.keys().filter(|r| *r != res && repo_of(r) == repo) {
                out.insert(Dependent { resource: r.clone(), via: format!("calls {api}") });
            }
        }
        out
    }

    /// Whether a change of these lines of the surface of `res` is news for code linked through
    /// `via`: a caller cares for the routes it calls, an importer for the rest.
    pub fn concerns<'a>(&self, res: &str, via: &str, lines: impl IntoIterator<Item = &'a String>) -> bool {
        let mut lines = lines.into_iter().peekable();
        if lines.peek().is_none() {
            return true;
        }
        match via.strip_prefix("calls ").or_else(|| via.strip_prefix("serves ")) {
            // a machine that withholds its API sends fingerprints: any line may be the one
            Some(api) => {
                let at = self.mounted_at(res);
                lines.any(|l| withheld(l) || route_path(l).is_some_and(|p| self.serves(res, &at, p, api)))
            }
            None if via.starts_with("imports") => lines.any(|l| route_path(l).is_none()),
            // to who works on the file itself, another answer is another body of a function
            None => lines.any(|l| !l.starts_with("answer ")),
        }
    }

    /// The files that mount routers in the repository of `res`: each with what it mounts (`mount`).
    fn mounts(&self, res: &str) -> Vec<(&str, (&str, &str, &str))> {
        let by = self.mounting.get(repo_of(res)).into_iter().flat_map(|m| m.keys());
        by.flat_map(|r| self.any_version(r).flat_map(|f| &f.exports).filter_map(|l| Some((r.as_str(), mount(route_path(l)?)?)))).collect()
    }

    /// The files a mounted router may be made in: the one it is taken from, and those that one
    /// hands on.
    fn router_files(&self, res: &str, (_, name, from): (&str, &str, &str)) -> Vec<String> {
        self.sources(repo_of(res), from, [name.to_string()].into(), None).into_keys().map(|p| file_res(repo_of(res), &p)).collect()
    }

    /// The paths in front of the routes of `res`: none, and those it is mounted at by other files,
    /// which may be mounted themselves (a few levels deep).
    pub fn mounted_at(&self, res: &str) -> BTreeSet<String> {
        let mut seen = BTreeSet::from([(res.to_string(), String::new())]);
        let mounts: Vec<_> = self.mounts(res).into_iter().map(|(by, m)| (by, m.0, self.router_files(res, m))).collect();
        let mut last = seen.clone();
        for _ in 0..4 {
            let up = |(file, at): &(String, String)| mounts.iter().filter(|(_, _, of)| of.contains(file)).map(|(by, prefix, _)| (by.to_string(), join_route(prefix, at))).collect::<Vec<_>>();
            last = last.iter().flat_map(up).filter(|x| seen.insert(x.clone())).collect();
        }
        seen.into_iter().map(|(_, at)| at).collect()
    }

    /// Whether whoever calls `api` calls the route `p` of `res`, which is mounted `at` these paths; or
    /// one of a router that `p` mounts (`mount`).
    pub fn serves(&self, res: &str, at: &BTreeSet<String>, p: &str, api: &str) -> bool {
        let Some(m) = mount(p) else { return at.iter().any(|q| join_route(q, p) == api) };
        let rest = |q: &String| api.strip_prefix(&join_route(q, m.0)).filter(|r| r.is_empty() || r.starts_with('/'));
        let mut rests = at.iter().filter_map(rest).peekable();
        if rests.peek().is_none() {
            return false;
        }
        let files = self.router_files(res, m);
        rests.any(|rest| files.iter().any(|f| self.has_route(f, rest, 4)))
    }

    /// Whether `res`, or a router it mounts, has the route `path` (empty: `/`).
    fn has_route(&self, res: &str, path: &str, deep: u8) -> bool {
        let own = self.any_version(res).any(|f| f.api_provided.contains(if path.is_empty() { "/" } else { path }));
        let nested = |l: &String| {
            let Some(m) = route_path(l).and_then(mount) else { return false };
            path.strip_prefix(m.0).is_some_and(|rest| self.router_files(res, m).iter().any(|f| f != res && self.has_route(f, rest, deep - 1)))
        };
        own || deep > 0 && self.any_version(res).any(|f| f.exports.iter().any(nested))
    }

    /// Whether this router (`mount`), which `res` mounts, serves anything.
    pub fn is_router(&self, res: &str, m: (&str, &str, &str)) -> bool {
        let routes = |f: &FileInfo| f.exports.iter().any(|l| route_path(l).is_some());
        self.router_files(res, m).iter().any(|f| self.any_version(f).any(routes))
    }

    /// `asks` of `file` without the routers in whose place `res`, with the surface `now`, serves all
    /// that the file calls of them.
    pub fn without_replaced(&self, res: &str, file: &FileInfo, mut asks: Vec<Ask>, now: &[String]) -> Vec<Ask> {
        if asks.iter().all(|a| a.mounted().is_none()) {
            return asks;
        }
        let at = self.mounted_at(res);
        let there = |api: &str| now.iter().filter_map(|l| route_path(l)).any(|p| self.serves(res, &at, p, api));
        asks.retain(|a| {
            let Some(p) = a.mounted() else { return true };
            let mut called = file.api_used.iter().filter(|api| self.serves(res, &at, p, api)).peekable();
            called.peek().is_none() || called.any(|api| !there(api))
        });
        asks
    }

    /// Whether `file` calls the route `p` of `res`.
    pub fn calls(&self, file: &FileInfo, res: &str, p: &str) -> bool {
        let at = self.mounted_at(res);
        file.api_used.iter().any(|api| self.serves(res, &at, p, api))
    }

    /// How `res` has one of `types` (`offered`) without importing it: by a name it takes from a file
    /// that does, whose declaration names the type (`current(): User`). That says who may have one;
    /// what a change of the type asks of it is for `contracts::of_type_between`.
    fn type_between(&self, res: &str, types: &HashMap<String, BTreeSet<String>>) -> Option<String> {
        let takes = |f: &FileInfo, line: &str| {
            let mut own = f.uses.iter().filter_map(|(p, names)| Some((names, types.get(&file_res(repo_of(res), p))?)));
            own.any(|(names, types)| names.intersection(types).any(|t| crate::contracts::words(line).any(|w| w == t)))
        };
        let mut from = self.any_version(res).flat_map(|f| &f.uses);
        from.find(|(m, taken)| {
            let by = |l: &&String| exported_name(l).is_some_and(|n| taken.contains(n) || taken.contains("*"));
            self.any_version(&file_res(repo_of(res), m)).any(|f| f.exports.iter().filter(by).any(|l| takes(f, l)))
        }).map(|(m, _)| format!("{TYPE_BETWEEN}{m}"))
    }

    /// Files that take one of `names` of `res` from a file that hands them on (a barrel, an
    /// `__init__.py`, `pub use`), however many such files are in between.
    fn through(&self, res: &str, names: BTreeSet<String>, out: &mut BTreeSet<Dependent>) {
        for (file, names) in self.offered(res, names).iter().filter(|(f, _)| *f != res) {
            let path = path_of(file);
            for r in self.importers.get(file).into_iter().flat_map(|m| m.keys()).filter(|r| *r != res) {
                if self.any_version(r).filter_map(|f| f.uses.get(path)).flatten().any(|n| n == "*" || names.contains(n)) {
                    out.insert(Dependent { resource: r.clone(), via: format!("imports through {path}") });
                }
            }
        }
    }

    /// Every file that offers one of `names` of `res`, itself first, and under which names.
    fn offered(&self, res: &str, names: BTreeSet<String>) -> HashMap<String, BTreeSet<String>> {
        let mut out = HashMap::from([(res.to_string(), names.clone())]);
        // (who imports a Go package takes from all its files)
        out.extend(package_of(path_of(res)).map(|p| (file_res(repo_of(res), &p), names.clone())));
        let mut todo = vec![(res.to_string(), names)];
        while let Some((file, names)) = todo.pop() {
            for r in self.importers.get(&file).into_iter().flat_map(|m| m.keys()).filter(|r| *r != res) {
                let on: Vec<String> = self.any_version(r).filter_map(|f| f.passes.get(path_of(&file))).flat_map(|p| handed_on(p, &names)).collect();
                // (two files may each hand on a part, so one that is known may get more)
                let new = if on.is_empty() { BTreeSet::new() } else { unseen(&mut out, r, on) };
                if !new.is_empty() {
                    todo.push((r.clone(), new));
                }
            }
        }
        out
    }

    /// Where `names` of the file `path` come from: that file and every one it takes them from to
    /// hand them on, with the names they have there. As the worktree `wt` has them, or any does.
    fn sources(&self, repo: &str, path: &str, names: BTreeSet<String>, wt: Option<&str>) -> HashMap<String, BTreeSet<String>> {
        let mut out = HashMap::new();
        let mut todo = vec![(path.to_string(), names)];
        while let Some((path, names)) = todo.pop() {
            let names = unseen(&mut out, &path, names);
            let file = file_res(repo, &path);
            if let Some(files) = self.packages.get(&file).filter(|_| !names.is_empty()) {
                let names = self.led_to(&file, names, false);
                let has = |r: &&String| names.contains("*") || self.defines(r).iter().any(|n| names.contains(*n));
                todo.extend(files.keys().filter(has).map(|r| (path_of(r).to_string(), names.clone())));
                continue;
            }
            let copies: Vec<&FileInfo> = match wt {
                Some(wt) => self.get(&file, wt).into_iter().collect(),
                None => self.any_version(&file).collect(),
            };
            for (from, passes) in copies.into_iter().flat_map(|f| &f.passes) {
                let taken = taken_from(passes, &names);
                if !taken.is_empty() {
                    todo.push((from.clone(), taken));
                }
            }
        }
        out
    }

    /// Whether `file`, in the worktree `wt`, takes something of `res` from a file that hands it on.
    pub fn takes_through(&self, file: &FileInfo, res: &str, wt: &str) -> bool {
        // (a Go file imports the package, also one that has nothing of what it takes any more)
        package_of(path_of(res)).is_some_and(|p| file.uses.contains_key(&p)) || file.uses.iter().any(|(p, names)| self.sources(repo_of(res), p, names.clone(), Some(wt)).contains_key(path_of(res)))
    }

    /// Whether `res`, as the worktree `wt` has it, still offers what this line of its surface said:
    /// the declaration moved to a file whose names it hands on (`export * from './account'`).
    pub fn hands_on(&self, res: &str, wt: &str, line: &str) -> bool {
        let (Some(f), Some(name)) = (self.get(res, wt), exported_name(line)) else { return false };
        let there = |p: &str| self.get(&file_res(repo_of(res), p), wt).is_some_and(|t| t.exports.contains(line));
        f.passes.iter().any(|(p, passes)| taken_from(passes, &[name.to_string()].into()).contains(name) && there(p))
    }

    /// Whether a text that `has` names uses the name `n` of `res`, maybe under the one a file that
    /// hands it on gives it (`export { load as get } from './user'`), or calls the route `n`. `n` as
    /// `contracts::names` writes it: `load`, `load(`, `User{`, `impl User`. A name that `file`, the
    /// text's own, imports from elsewhere is not that of `res`, unless the text reaches into something
    /// for it.
    pub fn uses_name(&self, res: &str, file: Option<&FileInfo>, n: &str, has: &dyn Fn(&str) -> bool) -> bool {
        if n.starts_with('/') {
            return file.is_some_and(|f| self.calls(f, res, n));
        }
        let word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
        let name = n.trim_start_matches("impl ").trim_end_matches(|c| !word(c));
        let uses = || file.into_iter().flat_map(|f| &f.uses);
        let named = uses().any(|(p, names)| p != path_of(res) && names.contains(name));
        if !named && has(n) {
            return true;
        }
        let offered = self.offered(res, [name.to_string()].into());
        let of = |p: &str| offered.get(&file_res(repo_of(res), p));
        let from_here = uses().any(|(p, names)| names.contains(name) && of(p).is_some_and(|o| o.contains(name)));
        if named && !from_here && has(&format!(".{name}")) || (from_here || !named) && has(n) {
            return true;
        }
        let mut others = uses().filter_map(|(p, names)| Some((names, of(p)?))).flat_map(|(names, o)| o.iter().filter(move |a| *a != name && (names.contains("*") || names.contains(*a))));
        others.any(|a| has(&n.replacen(name, a, 1)))
    }

    /// What `res` depends on (union over worktrees).
    pub fn dependencies(&self, res: &str) -> BTreeSet<Dependent> {
        let mut out = BTreeSet::new();
        if !res.starts_with("file:") {
            return out;
        }
        let repo = repo_of(res);
        for f in self.any_version(res) {
            for i in f.imports.iter().filter(|i| !i.ends_with('/')) {
                out.insert(Dependent { resource: file_res(repo, i), via: "imports".into() });
            }
            // the files that define the names taken from a file that hands them on
            for (i, names) in &f.uses {
                for (path, taken) in self.sources(repo, i, names.clone(), None) {
                    let there = file_res(repo, &path);
                    if path != *i && there != res && (taken.contains("*") || self.defines(&there).iter().any(|n| taken.contains(*n))) {
                        out.insert(Dependent { resource: there, via: format!("imports through {i}") });
                    }
                }
            }
            let mounted: BTreeSet<String> = if f.api_used.is_empty() { BTreeSet::new() } else { self.mounts(res).into_iter().flat_map(|(_, m)| self.router_files(res, m)).collect() };
            let mounted: Vec<(&String, BTreeSet<String>)> = mounted.iter().map(|r| (r, self.mounted_at(r))).collect();
            for api in &f.api_used {
                let mut providers: BTreeSet<&String> = self.api_providers.get(api).into_iter().flat_map(|m| m.keys()).filter(|r| repo_of(r) == repo).collect();
                providers.extend(mounted.iter().filter(|(r, at)| self.any_version(r).any(|v| v.api_provided.iter().any(|p| self.serves(r, at, p, api)))).map(|(r, _)| *r));
                if providers.is_empty() {
                    out.insert(Dependent { resource: api_res(api), via: "calls".into() });
                }
                for p in providers {
                    out.insert(Dependent { resource: p.clone(), via: format!("calls {api}") });
                }
            }
        }
        out
    }

    /// How `res` used something that this change of the file `changed` took away and that the index
    /// has no link for: a route it calls or a name of a Go package, which nobody offers any more, or
    /// a type it has from a file in between.
    pub fn used_removed(&self, res: &str, changed: &str, removed: &[String]) -> Option<String> {
        if let Some(p) = package_of(path_of(changed)) {
            let took = |n: &str| self.any_version(res).any(|f| f.uses.get(&p).is_some_and(|u| u.contains(n)));
            if res != changed && removed.iter().filter_map(|l| exported_name(l)).any(took) {
                return Some(format!("imports through {p}"));
            }
        }
        let types: BTreeSet<String> = removed.iter().filter_map(|l| type_of(l)).map(String::from).collect();
        let direct = || self.any_version(res).any(|f| f.imports.contains(path_of(changed)));
        if let Some(via) = (!types.is_empty() && same_repo(res, changed) && !direct()).then(|| self.type_between(res, &self.offered(changed, types))).flatten() {
            return Some(via);
        }
        let mut routes = removed.iter().filter_map(|l| route_path(l)).peekable();
        routes.peek()?;
        let at = self.mounted_at(changed);
        let called: BTreeSet<&String> = self.any_version(res).flat_map(|f| &f.api_used).collect();
        routes.find_map(|p| called.iter().find(|api| self.serves(changed, &at, p, api))).map(|api| format!("calls {api}"))
    }

    /// Dependency edges among a set of interesting resources (for the graph view).
    pub fn edges_among(&self, focus: &BTreeSet<String>) -> Vec<(String, String, String)> {
        let mut out = Vec::new();
        for r in focus {
            for d in self.dependencies(r) {
                out.push((r.clone(), d.via.clone(), d.resource.clone()));
            }
            for d in self.dependents(r) {
                out.push((d.resource.clone(), d.via.clone(), r.clone()));
            }
        }
        out.sort();
        out.dedup();
        out
    }

    pub fn file_count(&self) -> usize {
        self.files.values().map(|m| m.len()).sum()
    }

    /// Distinct analysed versions actually held in memory.
    pub fn unique_count(&self) -> usize {
        let mut seen = HashSet::new();
        for m in self.files.values() {
            for a in m.values() {
                seen.insert(Arc::as_ptr(a) as usize);
            }
        }
        seen.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Write `files` under a fresh temp folder named for the test.
    fn temp_repo(name: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
        let root = crate::scratch::dir(&format!("index-{name}"));
        for (rel, text) in files {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        root
    }

    #[test]
    fn ts_monorepo_paths_and_workspaces() {
        let page = r#"
import { Button } from "@acme/ui";
import { Card } from "@acme/ui/card";
import { fmt } from "@acme/utils";
import { money } from "@acme/utils/format";
import { serve } from "@acme/api";
import { Nav } from "@app/nav";
import { theme } from "~/theme";
import cfg from "config";
import React from "react";
export const Page = () => null;
"#;
        let root = temp_repo(
            "monorepo",
            &[
                ("package.json", r#"{ "private": true, "workspaces": { "packages": ["packages/*"] } }"#),
                ("pnpm-workspace.yaml", "# apps live here too\npackages:\n  - 'apps/*'\n  - \"!**/test/**\"\n"),
                (
                    "tsconfig.base.json",
                    "{\n  // shared by every app\n  \"compilerOptions\": {\n    \"baseUrl\": \".\",\n    \"paths\": {\n      \"@app/*\": [\"apps/web/src/app/*\"],\n      \"~/*\": [\"./apps/web/src/*\"],\n      \"config\": [\"apps/web/src/config.ts\"], /* exact key */\n    },\n  },\n}\n",
                ),
                ("apps/web/tsconfig.json", "{ \"extends\": \"./tsconfig.app\", // no .json\n  \"include\": [\"src\"], }"),
                ("apps/web/tsconfig.app.json", r#"{ "extends": "../../tsconfig.base.json", "compilerOptions": { "jsx": "react-jsx", "outDir": "http://not-a-comment" } }"#),
                ("apps/web/package.json", r#"{ "name": "web" }"#),
                ("apps/web/src/app/page.tsx", page),
                ("apps/web/src/app/nav.tsx", "export const Nav = 1;"),
                ("apps/web/src/theme.ts", "export const theme = 1;"),
                ("apps/web/src/config.ts", "export default {};"),
                ("apps/api/package.json", r#"{ "name": "@acme/api", "main": "src/server.ts" }"#),
                ("apps/api/tsconfig.json", r#"{ "compilerOptions": { "baseUrl": "src" } }"#),
                ("apps/api/src/server.ts", "import { db } from \"services/db\";\nimport { old } from \"@/legacy\";\nexport const serve = 1;"),
                ("apps/api/src/services/db.ts", "export const db = 1;"),
                ("src/legacy.ts", "export const old = 1;"),
                ("packages/ui/package.json", r#"{ "name": "@acme/ui", "exports": { ".": { "types": "./dist/index.d.ts", "import": "./dist/index.mjs" }, "./*": "./src/*.tsx" } }"#),
                ("packages/ui/src/index.ts", "export const Button = 1;"),
                ("packages/ui/src/card.tsx", "export const Card = 1;"),
                ("packages/utils/package.json", r#"{ "name": "@acme/utils", "main": "dist/index.js" }"#),
                ("packages/utils/src/index.ts", "export const fmt = 1;"),
                ("packages/utils/src/format.ts", "export const money = 1;"),
            ],
        );
        let f = analyze_path(&root, "apps/web/src/app/page.tsx").unwrap();
        let want: BTreeSet<String> = [
            "packages/ui/src/index.ts",
            "packages/ui/src/card.tsx",
            "packages/utils/src/index.ts",
            "packages/utils/src/format.ts",
            "apps/api/src/server.ts",
            "apps/web/src/app/nav.tsx",
            "apps/web/src/theme.ts",
            "apps/web/src/config.ts",
        ]
        .map(String::from)
        .into();
        assert_eq!(f.imports, want);
        // baseUrl of the nearest tsconfig, and "@/" → "src/" when no config maps it
        let g = analyze_path(&root, "apps/api/src/server.ts").unwrap();
        assert_eq!(g.imports, ["apps/api/src/services/db.ts", "src/legacy.ts"].map(String::from).into());
        // the regular-expression scan resolves the same way
        let js = Configs::new(&root);
        let exists = |r: &str| root.join(r).is_file();
        assert_eq!(analyze_regex("apps/web/src/app/page.tsx", page, &exists, Some(&js)).imports, want);
    }

    #[test]
    fn malformed_js_configs_do_not_break_resolution() {
        let root = temp_repo(
            "badcfg",
            &[
                ("package.json", r#"{ "workspaces": ["packages/*""#),
                ("pnpm-workspace.yaml", "packages: [[[\n- :"),
                ("tsconfig.json", "{ \"extends\": \"./tsconfig.json\", \"compilerOptions\": { \"paths\": { \"@x/*\": 7, \"*\": [] } } }"),
                ("packages/a/package.json", "not json"),
                ("src/a.ts", "import { b } from './b';\nimport { c } from '@/c';\nimport x from '@x/y';\nimport z from 'zod';"),
                ("src/b.ts", "export const b = 1;"),
                ("src/c.ts", "export const c = 1;"),
            ],
        );
        let f = analyze_path(&root, "src/a.ts").unwrap();
        assert_eq!(f.imports, ["src/b.ts", "src/c.ts"].map(String::from).into());
    }

    #[test]
    fn js_config_helpers() {
        let v: Value = serde_json::from_str(&strip_jsonc("{\"a\": \"//x\", /* c */ \"b\": [1, 2,], // end\n}")).unwrap();
        assert_eq!(v["a"], "//x");
        assert_eq!(v["b"].as_array().map(|a| a.len()), Some(2));
        assert_eq!(split_package("@acme/ui/button"), Some(("@acme/ui", "button")));
        assert_eq!(split_package("lodash/fp"), Some(("lodash", "fp")));
        assert_eq!(split_package("@acme"), None);
        assert_eq!(star_match("@app/*", "@app/x/y"), Some("x/y"));
        assert_eq!(star_match("*.css", "a.css"), Some("a"));
        assert_eq!(star_match("config", "configs"), None);
        assert_eq!(from_dist("ui/dist/x/index.d.ts").as_deref(), Some("ui/src/x/index"));
        assert_eq!(pnpm_packages("packages: ['a/*', \"b\"]\nother: 1"), vec!["a/*", "b"]);
    }

    #[test]
    fn ts_contract_and_routes() {
        let src = r#"
import { db } from './db';
import type { Session } from "../types";
export interface LoginRequest {
  email: string;
  password: string;
}
export async function login(req: LoginRequest): Promise<Session> {
  return db.check(req);
}
export const TOKEN_TTL = 3600;
router.post('/api/auth/login', async (req, res) => { res.json(await login(req.body)) });
"#;
        let exists = |p: &str| p == "server/db.ts" || p == "types.ts";
        let f = analyze("server/auth.ts", src, &exists);
        assert!(f.imports.contains("server/db.ts"));
        assert!(f.imports.contains("types.ts"));
        assert!(f.api_provided.contains("/api/auth/login"));
        assert!(f.exports.iter().any(|e| e.starts_with("export interface LoginRequest { email: string; password: string")));
        assert!(f.exports.contains("export async function login(req: LoginRequest): Promise<Session>"));
        let src2 = src.replace("password: string;", "password: string;\n  tenantId: string;");
        let g = analyze("server/auth.ts", &src2, &exists);
        assert_ne!(f.contract, g.contract);
        let src3 = src.replace("return db.check(req);", "return db.check(req) ?? null;");
        let h = analyze("server/auth.ts", &src3, &exists);
        assert_eq!(f.contract, h.contract, "body edits keep the contract");
        assert_ne!(f.hash, h.hash);
    }

    #[test]
    fn api_usage() {
        let src = "const r = await fetch(`${BASE}/api/auth/login?x=1`, {method:'POST'}); axios.get('/api/users/' + id)";
        let f = analyze("web/src/LoginForm.tsx", src, &|_| false);
        assert!(f.api_used.contains("/api/auth/login"), "{:?}", f.api_used);
        assert!(f.api_used.contains("/api/users/*"), "{:?}", f.api_used);
    }

    #[test]
    fn a_route_parameter_is_one_in_any_style() {
        for p in ["/users/:id", "/users/{user_id}", "/users/{path:path}", "/users/<int:id>", "/users/${id}", "http://api:8000/users/${id}?full=1", "/users/%s", "/users/{}"] {
            assert_eq!(norm_api(p).as_deref(), Some("/users/*"), "{p}");
        }
        assert_eq!(norm_api("${BASE}/orders${query}").as_deref(), Some("/orders"));
        let used = |ext: &str, src: &str| analyze(&format!("x.{ext}"), src, &|_| false).api_used.into_iter().collect::<Vec<_>>();
        assert_eq!(used("ts", "fetch(BASE + '/api/users/' + id + '/posts')"), ["/api/users/*/posts"]);
        assert_eq!(used("ts", "fetch('/api/orders' + query)"), ["/api/orders"]);
        assert_eq!(used("py", "requests.get('/api/users/' + uid)\nrequests.get('/api/items/{}'.format(i))\nrequests.get('/api/tags/%s' % t)"), ["/api/items/*", "/api/tags/*", "/api/users/*"]);
        assert_eq!(used("go", "package a\nfunc f() { http.Get(base + \"/api/users/\" + id); http.Get(fmt.Sprintf(\"/api/items/%d\", i)) }"), ["/api/items/*", "/api/users/*"]);
    }

    #[test]
    fn rust_module_paths() {
        let files = ["src/main.rs", "src/git.rs", "src/engine.rs", "src/model.rs", "src/net/mod.rs", "src/net/client.rs"];
        let exists = |p: &str| files.contains(&p);
        let src = "use crate::engine::Engine;\nuse crate::{model::Body, net::client};\nfn f() { crate::git::resolve(\"x\"); }\n";
        let f = analyze("src/hooks.rs", src, &exists);
        for want in ["src/engine.rs", "src/model.rs", "src/git.rs", "src/net/client.rs"] {
            assert!(f.imports.contains(want), "{want}: {:?}", f.imports);
        }
        // super:: from a nested module
        let g = analyze("src/net/client.rs", "use super::Conn;\nuse crate::model::Body;", &exists);
        assert!(g.imports.contains("src/net/mod.rs") && g.imports.contains("src/model.rs"), "{:?}", g.imports);
    }

    #[test]
    fn this_repository_links_its_modules() {
        let exists = |p: &str| Path::new(p).is_file();
        let f = analyze("src/hooks.rs", &std::fs::read_to_string("src/hooks.rs").unwrap(), &exists);
        assert!(f.imports.contains("src/engine.rs") && f.imports.contains("src/git.rs"), "{:?}", f.imports);
    }

    /// The files of `files` that `rel` imports, with the names it takes from each.
    fn uses(name: &str, files: &[(&str, &str)], rel: &str) -> Vec<String> {
        let root = temp_repo(name, files);
        let f = analyze_path(&root, rel).unwrap();
        assert!(f.imports.iter().eq(f.uses.keys()), "{f:?}");
        f.uses.iter().map(|(p, n)| format!("{p}: {}", n.iter().cloned().collect::<Vec<_>>().join(" "))).collect()
    }

    #[test]
    fn python_imports_find_the_module() {
        let shop = [("app/__init__.py", ""), ("app/models.py", ""), ("app/db/__init__.py", ""), ("app/logging.py", "")];
        let with = |rel: &'static str, src: &'static str| uses("py", &[&shop[..], &[(rel, src)]].concat(), rel);
        // a package's module is the module, though the package has an __init__.py
        assert_eq!(with("run.py", "from app import models as m, db, LIMIT\nm.load()\nm.User\n"), ["app/__init__.py: LIMIT", "app/db/__init__.py: ", "app/models.py: User load"]);
        assert_eq!(with("app/page.py", "from . import models\nfrom .models import *\n"), ["app/models.py: *"]);
        assert_eq!(with("run.py", "import app.models\nprint(app.models.load)\n"), ["app/models.py: load"]);
        // a module inside a package does not shadow the standard library
        assert_eq!(with("app/page.py", "import logging\n"), Vec::<String>::new());
        // src/ layout, an app in a folder of its own, a script beside its helper
        for (module, page) in [("src/shop/models.py", "src/shop/page.py"), ("src/shop/models.py", "tests/test_models.py"), ("backend/shop/models.py", "backend/shop/page.py"), ("backend/shop/models.py", "backend/tests/test_models.py")] {
            let init = module.replace("models", "__init__");
            assert_eq!(uses("py-root", &[(module, ""), (&init, ""), (page, "from shop.models import load\n")], page), [format!("{module}: load")], "{page}");
        }
        assert_eq!(uses("py-script", &[("tools/run.py", "import helper\n"), ("tools/helper.py", "")], "tools/run.py"), ["tools/helper.py: "]);
    }

    #[test]
    fn rust_imports_follow_the_module_tree() {
        let shop: &[(&str, &str)] = &[
            ("Cargo.toml", "[workspace]\nmembers = [\n  \"core\", # the library\n  \"apps/*\",\n]\n"),
            ("core/Cargo.toml", "[package]\nname = \"shop-core\"\n"),
            ("core/src/lib.rs", ""),
            ("core/src/user.rs", ""),
            ("apps/web/Cargo.toml", "[package]\nname = \"web\"\n"),
            ("apps/web/src/other.rs", ""),
            ("apps/web/src/page/mod.rs", ""),
            ("apps/web/src/page/row.rs", ""),
        ];
        let with = |rel: &'static str, src: &'static str| uses("rs", &[&[("apps/web/src/main.rs", "")], shop, &[(rel, src)]].concat(), rel);
        // a module declared here is used without `crate::`, also inside a macro
        assert_eq!(with("apps/web/src/main.rs", "mod other;\nmod page;\nfn main() { assert!(page::row::draw()); other::go() }"), ["apps/web/src/other.rs: go", "apps/web/src/page/row.rs: draw"]);
        assert_eq!(with("apps/web/src/other.rs", "use crate::{page::{row::{draw, Row as R}}, Config};\n"), ["apps/web/src/main.rs: Config", "apps/web/src/page/row.rs: Row draw"]);
        assert_eq!(with("apps/web/src/other.rs", "use shop_core::{load, user::{self, User}};\nuse serde::Serialize;\nfn f() { user::find() }"), ["core/src/lib.rs: load", "core/src/user.rs: User find"]);
        // `super` in an inline module is this file, one more is its parent
        assert_eq!(with("apps/web/src/page/row.rs", "mod tests {\n use super::*;\n use super::super::Page;\n fn t() { super::draw() }\n}"), ["apps/web/src/page/mod.rs: Page"]);
        assert_eq!(uses("rs-tests", &[("Cargo.toml", "[package]\nname = \"shop\"\n"), ("src/lib.rs", ""), ("tests/common/mod.rs", ""), ("tests/it.rs", "mod common;\nuse shop::load;\nfn t() { common::go() }")], "tests/it.rs"), ["src/lib.rs: load", "tests/common/mod.rs: go"]);
    }

    /// An index of `files` in one worktree.
    fn index_of(name: &str, files: &[(&str, &str)]) -> Index {
        let root = temp_repo(name, files);
        let mut idx = Index::default();
        for (rel, _) in files {
            idx.put(file_res("shop", rel), "/w", Arc::new(analyze_path(&root, rel).unwrap()));
        }
        idx
    }

    fn links(d: BTreeSet<Dependent>) -> Vec<String> {
        d.into_iter().map(|d| format!("{} {}", d.via, d.resource.trim_start_matches("file:shop/"))).collect()
    }

    #[test]
    fn a_change_reaches_whoever_takes_the_name_through_a_barrel() {
        let idx = index_of(
            "barrel",
            &[
                ("lib/user.ts", "export function load(id: string) {}\nexport interface User { id: string }\n"),
                ("lib/order.ts", "export const order = 1;\n"),
                ("lib/index.ts", "export * from './user';\nexport { order as buy } from './order';\nexport * from './index2';\n"),
                // a circle of barrels
                ("lib/index2.ts", "export * from './index';\n"),
                ("index.ts", "import { load as l } from './lib';\nexport { l as loadUser };\n"),
                ("a.ts", "import { load } from './lib';\n"),
                ("b.ts", "import { buy } from './lib';\n"),
                ("c.ts", "import * as lib from './lib';\nlib.load('1');\n"),
                ("d.ts", "import { loadUser } from './index';\n"),
                ("e.ts", "import type { Gone } from './lib';\n"),
            ],
        );
        assert_eq!(links(idx.dependents("file:shop/lib/user.ts")), ["imports through lib/index.ts a.ts", "imports through lib/index.ts c.ts", "imports through index.ts d.ts", "imports through lib/index.ts index.ts", "imports lib/index.ts"]);
        assert_eq!(links(idx.dependents("file:shop/lib/order.ts")), ["imports through lib/index.ts b.ts", "imports lib/index.ts"]);
        // the name went away with the change itself
        let gone = ["export type Gone = string".to_string()];
        assert!(links(idx.dependents_of_change("file:shop/lib/user.ts", &gone, &[])).contains(&"imports through lib/index.ts e.ts".into()));
        // and the other way round, for whoever comes to the file later
        assert_eq!(links(idx.dependencies("file:shop/a.ts")), ["imports lib/index.ts", "imports through lib/index.ts lib/user.ts"]);
        assert_eq!(links(idx.dependencies("file:shop/d.ts")), ["imports index.ts", "imports through index.ts lib/user.ts"]);
    }

    #[test]
    fn a_route_is_served_where_its_router_is_mounted() {
        let files = [
            ("server/app.ts", "import express from 'express';\nimport { v1 } from './v1';\nimport { auth } from './auth';\nconst app = express();\napp.use('/api', auth, v1);\nconst own = express.Router();\nown.get('/', h);\napp.use('/own', own);\n"),
            ("server/auth.ts", "export function auth(req, res, next) {}\n"),
            ("server/v1/index.ts", "import { Router } from 'express';\nimport users from './users';\nimport { cartsRouter } from './carts';\nexport const v1 = Router();\nv1.use('/users', users);\nv1.use('/orders', require('./orders'));\nv1.use('/carts', cartsRouter(db));\n"),
            ("server/v1/carts.ts", "import { Router } from 'express';\nexport function cartsRouter(db) {\n  const router = Router();\n  router.get('/:id', h);\n  return router;\n}\n"),
            ("web/cart.ts", "fetch(`/api/carts/${id}`);\n"),
            ("server/v1/users.ts", "import { Router } from 'express';\nconst router = Router();\nrouter.get('/', h);\nrouter.get('/:id', h);\nexport default router;\n"),
            ("server/v1/orders.js", "const router = require('express').Router();\nrouter.get('/:id', h);\nmodule.exports = router;\n"),
            ("web/http.ts", "import axios from 'axios';\nexport const http = axios.create({ baseURL: process.env.API || 'http://localhost/api' });\n"),
            ("web/list.ts", "import { http } from './http';\nhttp.get('/users');\n"),
            ("web/one.ts", "fetch(`/api/users/${id}`);\n"),
            ("web/order.ts", "fetch(`/api/orders/${id}`);\n"),
            ("web/own.ts", "fetch('/own');\n"),
        ];
        let idx = index_of("mounts", &files);
        let of = |rel: &str, line: &str| links(idx.dependents_of_change(&format!("file:shop/{rel}"), &[line.to_string()], &[]));
        assert_eq!(of("server/v1/users.ts", "route GET /"), ["calls /api/users web/list.ts"]);
        assert_eq!(of("server/v1/users.ts", "route GET /*"), ["calls /api/users/* web/one.ts"]);
        assert_eq!(of("server/v1/orders.js", "route GET /*"), ["calls /api/orders/* web/order.ts"]);
        assert_eq!(of("server/v1/carts.ts", "route GET /*"), ["calls /api/carts/* web/cart.ts"], "a function makes the router");
        assert_eq!(of("server/v1/index.ts", "route MOUNT /users/** = default from server/v1/users.ts"), ["calls /api/users web/list.ts", "calls /api/users/* web/one.ts"]);
        assert_eq!(of("server/app.ts", "route MOUNT /api/** = v1 from server/v1/index.ts").len(), 4);
        assert_eq!(of("server/app.ts", "route MOUNT /api/** = auth from server/auth.ts"), Vec::<String>::new());
        assert_eq!(of("server/app.ts", "route MOUNT /own/** = own from server/app.ts"), ["calls /own web/own.ts"]);
        assert_eq!(links(idx.dependencies("file:shop/web/one.ts")), ["calls /api/users/* server/v1/users.ts"]);
        assert_eq!(idx.used_removed("file:shop/web/one.ts", "file:shop/server/v1/users.ts", &["route GET /*".into()]), Some("calls /api/users/*".into()));
    }

    #[test]
    fn a_go_package_is_all_its_files() {
        let files = [
            ("go.work", "go 1.22\n\nuse (\n\t./api\n\t./lib/v2\n)\n"),
            ("api/go.mod", "module example.com/api\n\ngo 1.22\n"),
            ("lib/v2/go.mod", "module example.com/lib/v2\n"),
            ("lib/v2/lib.go", "package lib\n\nfunc Log(s string) {}\n"),
            ("api/store/store.go", "package store\n\nfunc New() *Store { return open() }\n\nfunc (s *Store) Get(id string) User { return User{} }\n"),
            ("api/store/types.go", "package store\n\ntype Store struct{}\n\ntype User struct {\n\tName string\n}\n"),
            ("api/store/size.go", "package store\n\nfunc Size() int { return 0 }\n"),
            ("api/store/size_test.go", "package store\n\nfunc TestSize(t *testing.T) { Size() }\n"),
            ("api/main.go", "package main\n\nimport (\n\t\"fmt\"\n\tdb \"example.com/api/store\"\n\t\"example.com/lib/v2\"\n)\n\nfunc main() { fmt.Println(db.New().Get(\"1\").Name); lib.Log(\"x\") }\n"),
            ("api/pool/pool.go", "package pool\n\ntype pool struct{}\n\nfunc New() *pool { return nil }\n\nfunc Size() int { return 0 }\n\nfunc (p *pool) Take(id string) int { return 0 }\n"),
            ("api/take.go", "package main\n\nimport \"example.com/api/pool\"\n\nvar t = pool.New().Take(\"1\")\n"),
            ("api/count.go", "package main\n\nimport \"example.com/api/pool\"\n\nvar s = pool.Size()\n"),
            ("api/dots.go", "package main\n\nimport . \"example.com/api/store\"\n\nvar n = Size()\n"),
        ];
        let idx = index_of("go", &files);
        let on = |rel: &str| links(idx.dependencies(&format!("file:shop/{rel}")));
        assert_eq!(on("api/main.go"), ["imports through api/store/ api/store/store.go", "imports through api/store/ api/store/types.go", "imports through lib/v2/ lib/v2/lib.go"]);
        assert_eq!(on("api/dots.go").len(), 3, "a dot import may take anything");
        assert_eq!(on("api/store/store.go"), ["imports through api/store/ api/store/types.go"]);
        assert_eq!(on("api/store/size_test.go"), ["imports through api/store/ api/store/size.go"]);
        let of = |rel: &str, line: &str| links(idx.dependents_of_change(&format!("file:shop/{rel}"), &[line.to_string()], &[]));
        assert_eq!(of("api/store/types.go", "type User struct.Name string"), ["imports through api/store/ api/dots.go", "imports through api/store/ api/main.go", "imports through api/store/ api/store/store.go"]);
        assert_eq!(of("api/store/size.go", "func Size() int"), ["imports through api/store/ api/dots.go", "imports through api/store/ api/store/size_test.go"]);
        assert_eq!(of("api/pool/pool.go", "func (p *pool) Take(id string) int"), ["imports through api/pool/ api/take.go"], "by a type that is not exported");
        assert_eq!(idx.used_removed("file:shop/api/main.go", "file:shop/api/store/store.go", &["func New() *Store".into()]), Some("imports through api/store/".into()));
    }

    /// Two barrels that each hand on a part of one file, behind a third.
    #[test]
    fn each_name_is_followed_through_every_file_that_hands_it_on() {
        let files = [
            ("res.ts", "export function load(a) {}\nexport function save(a) {}\n"),
            ("a.ts", "export { load } from './res';\n"),
            ("b.ts", "export { save as store } from './res';\n"),
            ("index.ts", "export * from './a';\nexport * from './b';\n"),
            ("top.ts", "export * from './index';\n"),
            ("x.ts", "import { load } from './top';\nload(1);\n"),
            ("y.ts", "import { store } from './top';\nstore(1);\n"),
            ("z.ts", "import { save } from './other';\nimport { load } from './top';\nsave(1);\n"),
            ("other.ts", "export function save() {}\n"),
        ];
        let idx = index_of("parts", &files);
        assert_eq!(links(idx.dependents("file:shop/res.ts")), ["imports a.ts", "imports b.ts", "imports through top.ts x.ts", "imports through top.ts y.ts", "imports through top.ts z.ts"]);
        for f in ["x.ts", "y.ts"] {
            assert!(links(idx.dependencies(&format!("file:shop/{f}"))).contains(&"imports through top.ts res.ts".into()), "{f}");
        }
        let uses = |rel: &str, n: &str| {
            let f = idx.get(&format!("file:shop/{rel}"), "/w").unwrap();
            idx.uses_name("file:shop/res.ts", Some(f), n, &|n| f.has(n))
        };
        assert!(uses("x.ts", "load(") && !uses("x.ts", "save("));
        assert!(uses("y.ts", "save(") && !uses("y.ts", "load("));
        assert!(!uses("z.ts", "save("), "it is the one of other.ts");
    }

    #[test]
    fn a_name_passes_through_init_py_and_pub_use() {
        let idx = index_of("init", &[("app/__init__.py", "from .models import load as load_user\nfrom . import jobs\n"), ("app/models.py", "def load(id): pass\n"), ("app/jobs.py", "def run(): pass\n"), ("a.py", "import app\napp.load_user(1)\n"), ("b.py", "from app import other\n")]);
        assert_eq!(links(idx.dependents("file:shop/app/models.py")), ["imports through app/__init__.py a.py", "imports app/__init__.py"]);
        // a name that goes from the package is a change of the package
        assert!(idx.get("file:shop/app/__init__.py", "/w").unwrap().exports.iter().eq(["jobs", "load_user"]));
        // from any module that imported the name, and to nobody who takes another one from it
        let idx = index_of("plain", &[("m.py", "def load(id): pass\n"), ("n.py", "from m import load\ndef own(): pass\n"), ("a.py", "from n import load\n"), ("b.py", "from n import own\n")]);
        assert_eq!(links(idx.dependents("file:shop/m.py")), ["imports through n.py a.py", "imports n.py"]);
        let idx = index_of("pubuse", &[("src/main.rs", "mod model;\nmod page;"), ("src/model/mod.rs", "mod user;\npub use user::load;\n"), ("src/model/user.rs", "pub fn load() {}\npub fn drop_it() {}"), ("src/page.rs", "use crate::model::load;")]);
        assert_eq!(links(idx.dependents("file:shop/src/model/user.rs")), ["imports src/model/mod.rs", "imports through src/model/mod.rs src/page.rs"]);
    }

    #[test]
    fn a_route_change_is_news_for_its_callers_only() {
        let idx = index_of("routes", &[("app.ts", "app.get('/api/users/:id', h);\napp.get('/api/orders', h);\nexport default app;\n"), ("main.ts", "import app from './app';\n"), ("user.ts", "fetch(`/api/users/${id}`);\n"), ("order.ts", "fetch('/api/orders');\n"), ("login.ts", "fetch('/api/login');\n")]);
        let lines = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let hit = |removed: &[&str], added: &[&str]| links(idx.dependents_of_change("file:shop/app.ts", &lines(removed), &lines(added)));
        assert_eq!(hit(&["route GET /api/orders"], &["route POST /api/orders"]), ["calls /api/orders order.ts"]);
        // gone from every copy of the file: the callers are still known
        assert_eq!(hit(&["route POST /api/login"], &[]), ["calls /api/login login.ts"]);
        assert_eq!(idx.used_removed("file:shop/login.ts", "file:shop/server.ts", &lines(&["route POST /api/login"])).as_deref(), Some("calls /api/login"));
        assert_eq!(hit(&["export const PORT"], &[]), ["imports main.ts"]);
        assert_eq!(links(idx.dependents("file:shop/app.ts")), ["imports main.ts", "calls /api/orders order.ts", "calls /api/users/* user.ts"]);
    }

    #[test]
    fn the_name_an_export_line_offers() {
        for (line, name) in [
            ("export async function load(id: string): User", "load"),
            ("export const users.load = (id)", "users"),
            ("export abstract class UserStore.add(u: User)", "UserStore"),
            ("export loadUser (= load)", "loadUser"),
            ("export default function Page({ id }: Props)", "default"),
            ("export * as ui from ./ui", "ui"),
            ("module.exports.load = function load(id)", "load"),
            ("exports.load", "load"),
            ("module.exports = (id)", "default"),
            ("async def load(id: str) -> User", "load"),
            ("class User.name: str", "User"),
            ("LIMIT", "LIMIT"),
            ("pub(crate) async fn load(id: &str)", "load"),
            ("impl Engine: pub fn commit(&self)", "Engine"),
            ("impl Drop for Engine", "Engine"),
            ("impl<T> List<T>: pub fn new()", "List"),
            ("func (s *Server) Serve()", "Server"),
            ("type User struct.ID string", "User"),
        ] {
            assert_eq!(exported_name(line), Some(name), "{line}");
        }
        for line in ["route GET /api/users", "export * from ./user", "api#1234"] {
            assert_eq!(exported_name(line), None, "{line}");
        }
    }

    #[test]
    fn python() {
        let src = "from .models import User\nimport app.db\n@router.post('/login')\ndef login(email: str, password: str) -> Token:\n    pass\n";
        let exists = |p: &str| p == "app/models.py" || p == "app/db.py";
        let f = analyze("app/auth.py", src, &exists);
        assert!(f.imports.contains("app/models.py"));
        assert!(f.imports.contains("app/db.py"));
        assert!(f.api_provided.contains("/login"));
        assert!(f.exports.iter().any(|e| e.starts_with("def login")));
    }
}
