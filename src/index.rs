//! Deterministic code index: content hash, contract (export surface + HTTP routes), imports and
//! API usage for each file in each worktree. It is a derived cache (rebuildable from git), so it
//! lives outside the event log. It answers "who depends on this resource?" in microseconds.

use regex::Regex;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use serde_json::Value;
use std::path::{Path, PathBuf};
use crate::sync::Mutex;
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
/// changes still show as lines removed and added, but not what they say.
pub fn api_line(l: &str) -> String {
    if l.starts_with("api#") {
        return l.to_string();
    }
    format!("api#{}", &hash_hex(l.as_bytes())[..12])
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
}

fn name_hash(n: &str) -> u32 {
    fnv64(n.as_bytes()) as u32
}

impl FileInfo {
    /// Whether the text has this name, or calls this path; in doubt (a file of another machine) yes.
    pub fn has(&self, n: &str) -> bool {
        if n.starts_with('/') {
            return self.api_used.contains(n);
        }
        self.names.is_empty() || self.names.binary_search(&name_hash(n)).is_ok()
    }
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
    let s = s.replace("{", "").replace("}", "");
    if !s.starts_with('/') || s.len() < 2 {
        return None;
    }
    // :id style params -> *
    let s: Vec<String> = s.split('/').map(|p| if p.starts_with(':') || p.starts_with('<') { "*".to_string() } else { p.to_string() }).collect();
    Some(s.join("/").trim_end_matches('/').to_string())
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

/// The JS/TS config files of one repository (tsconfig/jsconfig `paths` and `baseUrl`, package.json
/// `workspaces`, pnpm-workspace.yaml), read from disk under `root` like `exists` checks files
/// there, each parsed once. Make one per index build, so the next build sees edited configs.
pub struct JsConfigs {
    root: PathBuf,
    /// folder -> the nearest config above it, resolved
    tsconfigs: Mutex<HashMap<String, Option<Arc<TsPaths>>>>,
    packages: OnceLock<HashMap<String, Package>>,
}

impl JsConfigs {
    pub fn new(root: &Path) -> Self {
        JsConfigs { root: root.to_path_buf(), tsconfigs: Mutex::new(HashMap::new()), packages: OnceLock::new() }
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

    /// A bare specifier through the nearest tsconfig (`paths`, `baseUrl`), then workspace packages.
    fn resolve(&self, from_rel: &str, spec: &str, exists: &dyn Fn(&str) -> bool) -> Option<String> {
        let dir = parent_dir(from_rel).unwrap_or_default();
        let via_ts = self.tsconfig_for(&dir).and_then(|cfg| cfg.targets(spec).iter().find_map(|t| locate_js(t, exists)));
        via_ts.or_else(|| self.package_import(spec, exists))
    }
}

/// The repository file a JS/TS import names: relative specs (`./x`, `../y`), then, with the
/// repository's configs, tsconfig `paths`/`baseUrl` and workspace packages, then `@/` → `src/`.
fn resolve_js(from_rel: &str, spec: &str, exists: &dyn Fn(&str) -> bool, js: Option<&JsConfigs>) -> Option<String> {
    if spec.starts_with('.') {
        let dir = Path::new(from_rel).parent().and_then(|p| p.to_str()).unwrap_or("");
        return probe_js(&format!("{dir}/{spec}"), exists);
    }
    if let Some(p) = js.and_then(|j| j.resolve(from_rel, spec, exists)) {
        return Some(p);
    }
    spec.strip_prefix("@/").and_then(|rest| probe_js(&format!("src/{rest}"), exists))
}

fn resolve_py(from_rel: &str, dots: &str, module: &str, names: &str, exists: &dyn Fn(&str) -> bool) -> Vec<String> {
    let mut base_dir = if dots.is_empty() {
        String::new()
    } else {
        let mut d = Path::new(from_rel).parent().and_then(|p| p.to_str()).unwrap_or("").to_string();
        for _ in 1..dots.len() {
            d = Path::new(&d).parent().and_then(|p| p.to_str()).unwrap_or("").to_string();
        }
        d
    };
    let modpath = module.replace('.', "/");
    if !modpath.is_empty() {
        base_dir = normalize_path(&format!("{base_dir}/{modpath}"));
    }
    let mut out = Vec::new();
    for c in [format!("{base_dir}.py"), format!("{base_dir}/__init__.py")] {
        if exists(&c) {
            out.push(c);
            return out;
        }
    }
    for n in names.split(',') {
        let n = n.trim();
        if n.is_empty() || n == "*" {
            continue;
        }
        let c = normalize_path(&format!("{base_dir}/{n}.py"));
        if exists(&c) {
            out.push(c);
        }
    }
    out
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

/// `crate::git::resolve` used in `src/hooks.rs` → `src/git.rs` (the longest module path that is
/// a file: `a/b.rs`, `a/b/mod.rs`, then `a.rs`, `a/mod.rs`).
fn resolve_rs(rel: &str, root: &str, base: &str, path: &[&str], exists: &dyn Fn(&str) -> bool) -> Option<String> {
    let me: Vec<String> = {
        let inner = rel.strip_prefix(root).unwrap_or(rel).trim_start_matches('/').trim_end_matches(".rs");
        let mut segs: Vec<String> = inner.split('/').map(|x| x.to_string()).collect();
        if matches!(segs.last().map(|x| x.as_str()), Some("mod" | "main" | "lib")) {
            segs.pop();
        }
        segs
    };
    let mut segs: Vec<String> = match base {
        "crate" => vec![],
        "self" => me.clone(),
        _ => me[..me.len().saturating_sub(1)].to_vec(),
    };
    segs.extend(path.iter().map(|x| x.to_string()));
    for n in (1..=segs.len()).rev() {
        let m = segs[..n].join("/");
        let at = |f: String| if root.is_empty() { f } else { format!("{root}/{f}") };
        for c in [at(format!("{m}.rs")), at(format!("{m}/mod.rs"))] {
            if c != rel && exists(&c) {
                return Some(c);
            }
        }
    }
    None
}

pub fn analyze(rel: &str, content: &str, exists: &dyn Fn(&str) -> bool) -> FileInfo {
    analyze_with(rel, content, exists, None)
}

/// `analyze`, also resolving bare JS/TS imports (tsconfig `paths`/`baseUrl`, workspace packages)
/// through the repository's configs in `js`: one `JsConfigs` per index build.
pub fn analyze_with(rel: &str, content: &str, exists: &dyn Fn(&str) -> bool, js: Option<&JsConfigs>) -> FileInfo {
    let mut info = analyze_api(rel, content, exists, js);
    if !info.imports.is_empty() || !info.api_used.is_empty() {
        crate::contracts::names(content, &mut |n| info.names.push(name_hash(n)));
        info.names.sort_unstable();
        info.names.dedup();
        info.names.shrink_to_fit();
    }
    info
}

fn analyze_api(rel: &str, content: &str, exists: &dyn Fn(&str) -> bool, js: Option<&JsConfigs>) -> FileInfo {
    let ext = Path::new(rel).extension().and_then(|e| e.to_str()).unwrap_or("");
    // STATE_INDEX=regex: the older scan by regular expressions, kept as an escape hatch
    if std::env::var("STATE_INDEX").map(|v| v != "regex").unwrap_or(true) {
        if let Some(fx) = crate::syntax::facts(ext, content) {
            return from_syntax(rel, content, fx, exists, js);
        }
    }
    analyze_regex(rel, content, exists, js)
}

fn from_syntax(rel: &str, content: &str, fx: crate::syntax::Facts, exists: &dyn Fn(&str) -> bool, js: Option<&JsConfigs>) -> FileInfo {
    use crate::syntax::Import;
    let r = rx();
    let mut info = FileInfo { hash: hash_hex(content.as_bytes()), broken: fx.broken, ..Default::default() };
    let mut contract = fx.exports;
    for i in &fx.imports {
        match i {
            Import::Js(spec) => {
                if let Some(p) = resolve_js(rel, spec, exists, js) {
                    info.imports.insert(p);
                }
            }
            Import::Py { dots, module, names } => {
                for p in resolve_py(rel, dots, module, &names.join(","), exists) {
                    info.imports.insert(p);
                }
            }
        }
    }
    // Rust module paths, scanned outside comments and strings
    if let Some(code) = fx.code_only.as_deref() {
        if let Some(root) = rs_crate_root(rel, exists) {
            for c in r.rs_path.captures_iter(code) {
                let path: Vec<&str> = c[2].split("::").collect();
                if let Some(p) = resolve_rs(rel, &root, &c[1], &path, exists) {
                    info.imports.insert(p);
                }
            }
            for c in r.rs_group.captures_iter(code) {
                for item in c[2].split(',') {
                    let path: Vec<&str> = item.trim().split("::").map(|x| x.trim()).filter(|x| !x.is_empty() && !x.starts_with('{')).collect();
                    if !path.is_empty() {
                        if let Some(p) = resolve_rs(rel, &root, &c[1], &path, exists) {
                            info.imports.insert(p);
                        }
                    }
                }
            }
        }
    }
    for (m, p) in &fx.routes {
        if let Some(p) = norm_api(p) {
            contract.insert(format!("route {m} {p}"));
            info.api_provided.insert(p);
        }
    }
    // Next.js app router: app/api/x/route.ts exporting GET/POST
    if rel.contains("/api/") && Path::new(rel).file_stem().map(|s| s == "route").unwrap_or(false) {
        let route = format!("/{}", Path::new(rel).parent().and_then(|p| p.to_str()).unwrap_or(""));
        let route = route.split("/app/").last().map(|s| format!("/{}", s.trim_start_matches('/'))).unwrap_or(route);
        let route = route.trim_start_matches("/app").to_string();
        if let Some(p) = norm_api(&route.replace('[', ":").replace(']', "")) {
            let methods: Vec<String> = contract.iter().filter_map(|e| r.next_method.captures(e).map(|c| c[1].to_string())).collect();
            for m in methods {
                contract.insert(format!("route {m} {p}"));
            }
            info.api_provided.insert(p);
        }
    }
    for u in &fx.api_used {
        if let Some(p) = norm_api(u) {
            if !info.api_provided.contains(&p) {
                info.api_used.insert(p);
            }
        }
    }
    info.imports.remove(rel);
    if !contract.is_empty() {
        let joined: Vec<&str> = contract.iter().map(|s| s.as_str()).collect();
        info.contract = Some(format!("{CONTRACT_SCHEME}:{}", hash_hex(joined.join("\n").as_bytes())));
    }
    // (the contract above tells a changed value from the same one, without showing it)
    info.exports = contract.iter().map(|l| crate::secrets::redact_signature(l)).collect();
    info
}

fn analyze_regex(rel: &str, content: &str, exists: &dyn Fn(&str) -> bool, js: Option<&JsConfigs>) -> FileInfo {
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
                for p in resolve_py(rel, &c[1], &c[2], &c[3], exists) {
                    info.imports.insert(p);
                }
            }
            for c in r.py_import.captures_iter(content) {
                for p in resolve_py(rel, "", &c[1], "", exists) {
                    info.imports.insert(p);
                }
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
                for c in r.rs_path.captures_iter(content) {
                    let path: Vec<&str> = c[2].split("::").collect();
                    if let Some(p) = resolve_rs(rel, &root, &c[1], &path, exists) {
                        info.imports.insert(p);
                    }
                }
                for c in r.rs_group.captures_iter(content) {
                    for item in c[2].split(',') {
                        let path: Vec<&str> = item.trim().split("::").map(|x| x.trim()).filter(|x| !x.is_empty() && !x.starts_with('{')).collect();
                        if let Some(p) = path.first().filter(|_| !path.is_empty()).and_then(|_| resolve_rs(rel, &root, &c[1], &path, exists)) {
                            info.imports.insert(p);
                        }
                    }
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
    Some(analyze_with(rel, &content, &exists, Some(&JsConfigs::new(root))))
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
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Dependent {
    pub resource: String,
    pub via: String,
}

fn repo_of(res: &str) -> &str {
    res.strip_prefix("file:").and_then(|r| r.split_once('/')).map(|x| x.0).unwrap_or("")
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

    fn any_version(&self, res: &str) -> impl Iterator<Item = &FileInfo> {
        self.files.get(res).into_iter().flat_map(|m| m.values().map(|a| a.as_ref()))
    }

    /// Resources (in any worktree) that depend on `res`: importers, and users of the HTTP routes it serves.
    pub fn dependents(&self, res: &str) -> BTreeSet<Dependent> {
        let mut out = BTreeSet::new();
        if let Some(api) = res.strip_prefix("api:") {
            for r in self.api_users.get(api).into_iter().flat_map(|m| m.keys()) {
                out.insert(Dependent { resource: r.clone(), via: format!("calls {api}") });
            }
            return out;
        }
        let repo = repo_of(res);
        for r in self.importers.get(res).into_iter().flat_map(|m| m.keys()) {
            if r != res {
                out.insert(Dependent { resource: r.clone(), via: "imports".into() });
            }
        }
        let provided: BTreeSet<&String> = self.any_version(res).flat_map(|f| f.api_provided.iter()).collect();
        for api in provided {
            for r in self.api_users.get(api).into_iter().flat_map(|m| m.keys()) {
                if r != res && repo_of(r) == repo {
                    out.insert(Dependent { resource: r.clone(), via: format!("calls {api}") });
                }
            }
        }
        out
    }

    /// What `res` depends on (union over worktrees).
    pub fn dependencies(&self, res: &str) -> BTreeSet<Dependent> {
        let mut out = BTreeSet::new();
        if !res.starts_with("file:") {
            return out;
        }
        let repo = repo_of(res);
        for f in self.any_version(res) {
            for i in &f.imports {
                out.insert(Dependent { resource: file_res(repo, i), via: "imports".into() });
            }
            for api in &f.api_used {
                let providers: Vec<&String> = self.api_providers.get(api).into_iter().flat_map(|m| m.keys()).filter(|r| repo_of(r) == repo).collect();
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
        let root = std::env::temp_dir().join(format!("state-index-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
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
        let js = JsConfigs::new(&root);
        let exists = |r: &str| root.join(r).is_file();
        assert_eq!(analyze_regex("apps/web/src/app/page.tsx", page, &exists, Some(&js)).imports, want);
        let _ = std::fs::remove_dir_all(&root);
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
        let _ = std::fs::remove_dir_all(&root);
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
        assert!(f.api_used.contains("/api/users"));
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
