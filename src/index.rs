//! Deterministic code index: content hash, contract (export surface + HTTP routes), imports and
//! API usage for each file in each worktree. It is a derived cache (rebuildable from git), so it
//! lives outside the event log. It answers "who depends on this resource?" in microseconds.

use regex::Regex;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, OnceLock};

pub const CODE_EXT: &[&str] = &["ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs", "py", "pyi", "rs", "go", "vue", "svelte"];

/// Contracts are hashed under a scheme: a contract computed by another scheme (an older State)
/// is not comparable, so the first version seen under the new one becomes the baseline instead
/// of a change everyone hears about. `t1`: syntax trees (tree-sitter); none: regular expressions.
pub const CONTRACT_SCHEME: &str = "t1";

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

fn resolve_js(from_rel: &str, spec: &str, exists: &dyn Fn(&str) -> bool) -> Option<String> {
    let base = if let Some(rest) = spec.strip_prefix("@/") {
        format!("src/{rest}")
    } else if spec.starts_with('.') {
        let dir = Path::new(from_rel).parent().and_then(|p| p.to_str()).unwrap_or("");
        format!("{dir}/{spec}")
    } else {
        return None;
    };
    let base = normalize_path(&base);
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
    let ext = Path::new(rel).extension().and_then(|e| e.to_str()).unwrap_or("");
    // STATE_INDEX=regex: the older scan by regular expressions, kept as an escape hatch
    if std::env::var("STATE_INDEX").map(|v| v != "regex").unwrap_or(true) {
        if let Some(fx) = crate::syntax::facts(ext, content) {
            return from_syntax(rel, content, fx, exists);
        }
    }
    analyze_regex(rel, content, exists)
}

fn from_syntax(rel: &str, content: &str, fx: crate::syntax::Facts, exists: &dyn Fn(&str) -> bool) -> FileInfo {
    use crate::syntax::Import;
    let r = rx();
    let mut info = FileInfo { hash: hash_hex(content.as_bytes()), ..Default::default() };
    let mut contract = fx.exports;
    for i in &fx.imports {
        match i {
            Import::Js(spec) => {
                if let Some(p) = resolve_js(rel, spec, exists) {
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
    info.exports = contract;
    info
}

fn analyze_regex(rel: &str, content: &str, exists: &dyn Fn(&str) -> bool) -> FileInfo {
    let r = rx();
    let ext = Path::new(rel).extension().and_then(|e| e.to_str()).unwrap_or("");
    let mut info = FileInfo { hash: hash_hex(content.as_bytes()), ..Default::default() };
    let mut contract: BTreeSet<String> = BTreeSet::new();
    match ext {
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "vue" | "svelte" => {
            contract.extend(js_exports(content));
            for c in r.js_import.captures_iter(content) {
                if let Some(m) = c.get(1).or_else(|| c.get(2)) {
                    if let Some(p) = resolve_js(rel, m.as_str(), exists) {
                        info.imports.insert(p);
                    }
                }
            }
            for c in r.js_require.captures_iter(content) {
                if let Some(p) = resolve_js(rel, &c[1], exists) {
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
    info.exports = contract;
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
    Some(analyze(rel, &content, &exists))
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
