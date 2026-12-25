//! What one file says: its text's hash, its contract (what it offers other code, and the HTTP
//! routes it serves), what it imports and which routes it calls. From a syntax tree (`syntax`);
//! `imports` says which file an import leads to.

use crate::imports::{module_name, Configs, Importer};
use crate::index::{fnv64, hash_hex};
use crate::syntax::functions::Functions;
use crate::syntax::{join_route, Facts, Import, Module, Mount, Speaks};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::OnceLock;

const CODE_EXT: &[&str] = &["ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs", "py", "pyi", "rs", "go", "vue", "svelte"];

/// Contracts are hashed under a scheme: a contract computed by another scheme (an older State)
/// is not comparable, so the first version seen under the new one becomes the baseline instead
/// of a change everyone hears about. None: regular expressions; `t1`: syntax trees (tree-sitter);
/// `t2`: with defaults, abstract members and private fields marked, and without formatting; `t3`: with
/// the types of a file that its exports name, attributes of Python classes that have no annotation,
/// the names taken out of an exported object, methods written as arrows, Vue's props, and without the
/// bodies in a namespace. Where one of two machines still runs `t2`, a line that only one of them has
/// is for the other a line that came or went with nobody using it.
const CONTRACT_SCHEME: &str = "t3";

fn contract_scheme(c: &str) -> &str {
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

/// A larger file is not read: it is data, or written by a program.
pub const MAX_FILE: u64 = 512 * 1024;

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FileInfo {
    pub hash: String,
    pub contract: Option<String>,
    pub exports: BTreeSet<String>,
    /// repo-relative paths this file imports
    pub imports: BTreeSet<String>,
    pub api_used: BTreeSet<String>,
    /// of a path among them, the methods it is called with; none where the code does not say of each call
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub api_methods: BTreeMap<String, BTreeSet<String>>,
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
    /// a route it serves -> the types its handler names. Not sent anywhere: what a change of a type
    /// asks of a caller shows in the caller's text only.
    #[serde(skip)]
    pub speaks: BTreeMap<String, Speaks>,
    /// re-exports: imported path -> name offered here -> its name there (`*` -> `*`: every name;
    /// name -> `*`: the module itself)
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub passes: BTreeMap<String, BTreeMap<String, String>>,
    /// what it imports that is no file here, by the last part of the name (`./ui/card` → card):
    /// the file may be written later. Not sent anywhere.
    #[serde(skip)]
    pub missing: BTreeSet<String>,
    /// its functions, by their prints. None: not known (the older scan by lines, or a machine whose
    /// State is older than them), which is not that it has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub functions: Option<Functions>,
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

    pub fn import(&mut self, path: String, names: impl IntoIterator<Item = String>, passes: impl IntoIterator<Item = (String, String)>) {
        self.uses.entry(path.clone()).or_default().extend(names);
        let mut passes = passes.into_iter().peekable();
        if passes.peek().is_some() {
            self.passes.entry(path.clone()).or_default().extend(passes);
        }
        self.imports.insert(path);
    }

    /// The end of reading the file `rel`: what it offers, and the hash of that under a scheme
    /// (`CONTRACT_SCHEME`). The hash tells a changed value from the same one, the lines do not show it.
    pub fn surface(mut self, rel: &str, contract: BTreeSet<String>, scheme: &str) -> FileInfo {
        // (a file is no import of its own)
        self.imports.remove(rel);
        self.uses.remove(rel);
        self.passes.remove(rel);
        let lines: Vec<&str> = contract.iter().map(|s| s.as_str()).collect();
        self.contract = (!lines.is_empty()).then(|| format!("{scheme}{}", hash_hex(lines.join("\n").as_bytes())));
        self.exports = contract.iter().map(|l| crate::secrets::redact_signature(l)).collect();
        self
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

pub fn is_code(rel: &str) -> bool {
    Path::new(rel).extension().and_then(|e| e.to_str()).map(|e| CODE_EXT.contains(&e)).unwrap_or(false)
}

pub fn norm_api(raw: &str) -> Option<String> {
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

/// Next.js app router: the path that `app/api/users/[id]/route.ts` serves.
pub fn next_route(rel: &str) -> Option<String> {
    if !rel.contains("/api/") || Path::new(rel).file_stem().is_none_or(|s| s != "route") {
        return None;
    }
    let folder = format!("/{}", Path::new(rel).parent().and_then(|p| p.to_str()).unwrap_or(""));
    let route = folder.split("/app/").last().map(|s| format!("/{}", s.trim_start_matches('/'))).unwrap_or(folder);
    // (`(shop)` only groups files, and `@modal` names a slot)
    let route: String = route.split('/').filter(|p| !p.is_empty() && !p.starts_with(['(', '@'])).map(|p| format!("/{p}")).collect();
    norm_api(&route.trim_start_matches("/app").replace('[', ":").replace(']', ""))
}

/// Next.js pages router: the path that the default export of `pages/api/users/[id].ts` serves.
fn next_page(rel: &str) -> Option<String> {
    let (stem, ext) = rel.rsplit_once('.')?;
    let at = if stem.starts_with("pages/api/") { 0 } else { stem.find("/pages/api/")? + 1 };
    let route = stem[at..].strip_prefix("pages")?;
    let route = route.strip_suffix("/index").unwrap_or(route).replace('[', ":").replace(']', "");
    matches!(ext, "ts" | "js").then(|| norm_api(&route)).flatten()
}

/// The methods such a file serves: the functions it exports under their names.
pub fn next_methods(text: &str) -> impl Iterator<Item = String> + '_ {
    static R: OnceLock<Regex> = OnceLock::new();
    let r = R.get_or_init(|| Regex::new(r"export\s+(?:async\s+)?function\s+(GET|POST|PUT|PATCH|DELETE)\b").unwrap());
    r.captures_iter(text).map(|c| c[1].to_string())
}

/// What the file `rel` with this text says. `exists` tells which paths are files of the repository;
/// `cfg`, its config files (one `Configs` per index build), lead to imports by a bare name.
pub fn analyze(rel: &str, content: &str, exists: &dyn Fn(&str) -> bool, cfg: Option<&Configs>) -> FileInfo {
    let mut info = analyze_api(Importer { rel, exists, cfg }, content);
    if !info.imports.is_empty() || !info.api_used.is_empty() {
        crate::contracts::names(content, &mut |n| info.names.push(name_hash(n)));
        info.names.sort_unstable();
        info.names.dedup();
        info.names.shrink_to_fit();
    }
    info
}

fn analyze_api(at: Importer, content: &str) -> FileInfo {
    let ext = Path::new(at.rel).extension().and_then(|e| e.to_str()).unwrap_or("");
    // STATE_INDEX=regex: the older scan by regular expressions, kept as an escape hatch
    if std::env::var("STATE_INDEX").map_or(true, |v| v != "regex") {
        if let Some(fx) = crate::syntax::facts(ext, content) {
            return from_syntax(at, content, fx);
        }
    }
    crate::linescan::analyze_lines(at, content)
}

fn from_syntax(at: Importer, content: &str, fx: Facts) -> FileInfo {
    let mut info = FileInfo { hash: hash_hex(content.as_bytes()), broken: fx.broken, functions: Some(fx.functions.clone()), ..Default::default() };
    if at.rel.ends_with(".rs") {
        at.rust_imports(&fx, &mut info);
    }
    let mut contract = fx.exports;
    // (a router of this file at no other path is as good as its routes)
    contract.extend(fx.mounts.iter().filter(|m| m.import.is_none() && norm_api(&m.prefix).is_some()).map(|m| mounted(m, &m.name, at.rel)));
    let mut calls: Vec<(String, String)> = fx.api_method.into_iter().zip(fx.api_used).collect();
    for (n, i) in fx.imports.into_iter().enumerate() {
        let mounts: Vec<&Mount> = fx.mounts.iter().filter(|m| m.import == Some(n)).collect();
        match &i.from {
            Module::Js(spec) => {
                let found = at.js(spec);
                for (_, client, method, path) in fx.api_through.iter().filter(|(of, ..)| *of == n) {
                    let base = found.as_ref().and_then(|p| at.cfg?.base_url(p, client)).unwrap_or_default();
                    calls.push((method.clone(), join_route(&base, path)));
                }
                let Some(p) = found else {
                    info.missing.extend(spec.contains('/').then(|| module_name(spec).to_string()));
                    continue;
                };
                contract.extend(mounts.iter().map(|m| mounted(m, if m.name == "*" && !m.member.is_empty() { &m.member } else { &m.name }, &p)));
                info.import(p, i.names.into_keys(), i.passes);
            }
            Module::Py { .. } => python_import(at, &i, &mounts, &mut contract, &mut info),
            Module::Go(path) => {
                if let Some(p) = at.go(path).filter(|_| !i.names.is_empty()) {
                    info.import(p, i.names.into_keys(), []);
                }
            }
            Module::Rs(_) => {}
        }
    }
    let answer = |m: &str, p: &str, sends: &str| format!("answer {m} {p}: {sends}");
    for (m, p) in fx.routes.iter().filter_map(|(m, p)| Some((m, norm_route(p)?))) {
        contract.insert(format!("route {m} {p}"));
        info.api_provided.insert(p);
    }
    contract.extend(fx.answers.iter().filter(|(_, p, _)| !p.is_empty()).filter_map(|(m, p, sends)| Some(answer(m, &norm_route(p)?, sends))));
    for (p, types) in fx.speaks {
        let path = if p.is_empty() { next_route(at.rel) } else { norm_route(&p) };
        let all = path.map(|p| info.speaks.entry(p).or_default());
        all.into_iter().for_each(|all| {
            all.takes.extend(types.takes.iter().cloned());
            all.gives.extend(types.gives.iter().cloned());
        });
    }
    if let Some(p) = next_route(at.rel) {
        contract.extend(fx.answers.iter().filter(|(_, p, _)| p.is_empty()).map(|(m, _, sends)| answer(m, &p, sends)));
        let methods: Vec<String> = contract.iter().flat_map(|line| next_methods(line)).collect();
        contract.extend(methods.iter().map(|m| format!("route {m} {p}")));
        info.api_provided.insert(p);
    }
    if let Some(p) = next_page(at.rel).filter(|_| contract.iter().any(|l| l.starts_with("export default"))) {
        contract.insert(format!("route ANY {p}"));
        info.api_provided.insert(p);
    }
    for (method, path) in calls.iter().filter_map(|(m, u)| Some((m, norm_api(u)?))).filter(|(_, p)| !info.api_provided.contains(p)) {
        info.api_methods.entry(path.clone()).or_default().insert(method.clone());
        info.api_used.insert(path);
    }
    info.api_methods.retain(|_, m| !m.contains(""));
    info.surface(at.rel, contract, &format!("{CONTRACT_SCHEME}:"))
}

/// The surface line of a router that is served below a path: `name` of the file `from`.
fn mounted(m: &Mount, name: &str, from: &str) -> String {
    format!("route MOUNT {}/** = {name} from {from}", norm_api(&m.prefix).unwrap_or_default())
}

/// `from package import a, b` takes modules of the package, and names that its `__init__.py` has.
fn python_import(at: Importer, i: &Import, mounts: &[&Mount], contract: &mut BTreeSet<String>, info: &mut FileInfo) {
    let Module::Py { dots, module, whole } = &i.from else { return };
    let names: Vec<&str> = i.names.keys().map(|n| n.as_str()).filter(|n| !whole && !n.starts_with(crate::contracts::PATCHED)).collect();
    let found = at.python(dots, module, &names);
    let modules: Vec<&str> = found.iter().filter_map(|(_, n)| *n).collect();
    // what a package does not have as a module may be one that is yet to be written
    let own = found.iter().find(|(_, n)| n.is_none());
    if own.is_none_or(|(p, _)| p.ends_with("__init__.py")) {
        let itself = module.rsplit('.').next().filter(|_| found.is_empty());
        info.missing.extend(names.iter().copied().filter(|n| !modules.contains(n)).chain(itself).map(String::from));
    }
    // names a module imported are there for others to take from it, and a package offers them on purpose
    if at.rel.ends_with("/__init__.py") && !found.is_empty() {
        contract.extend(i.passes.keys().filter(|n| *n != "*" && !n.starts_with('_')).cloned());
    }
    for (p, module) in found.iter().cloned() {
        match module {
            // what is taken of a module are the members used on it
            Some(module) => {
                contract.extend(mounts.iter().filter(|m| m.name == module).map(|m| mounted(m, if m.member.is_empty() { "*" } else { &m.member }, &p)));
                let passes = i.passes.iter().filter(|(_, there)| *there == module).map(|(here, _)| (here.clone(), "*".into()));
                info.import(p, i.names[module].iter().cloned(), passes);
            }
            None => {
                let other = |n: &String| !modules.contains(&n.as_str());
                contract.extend(mounts.iter().filter(|m| other(&m.name)).map(|m| mounted(m, &m.name, &p)));
                let passes = i.passes.iter().filter(|(_, there)| other(there)).map(|(here, there)| (here.clone(), there.clone()));
                info.import(p, i.names.keys().filter(|n| other(n)).cloned(), passes);
            }
        }
    }
}

pub fn analyze_path(root: &Path, rel: &str) -> Option<FileInfo> {
    let p = root.join(rel);
    let meta = std::fs::metadata(&p).ok()?;
    if !meta.is_file() || meta.len() > MAX_FILE {
        return None;
    }
    let content = std::fs::read_to_string(&p).ok()?;
    let exists = |r: &str| root.join(r).is_file();
    Some(analyze(rel, &content, &exists, Some(&Configs::new(root))))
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
        let f = analyze("server/auth.ts", src, &exists, None);
        assert!(f.imports.contains("server/db.ts"));
        assert!(f.imports.contains("types.ts"));
        assert!(f.api_provided.contains("/api/auth/login"));
        assert!(f.exports.iter().any(|e| e.starts_with("export interface LoginRequest { email: string; password: string")));
        assert!(f.exports.contains("export async function login(req: LoginRequest): Promise<Session>"));
        let src2 = src.replace("password: string;", "password: string;\n  tenantId: string;");
        let g = analyze("server/auth.ts", &src2, &exists, None);
        assert_ne!(f.contract, g.contract);
        let src3 = src.replace("return db.check(req);", "return db.check(req) ?? null;");
        let h = analyze("server/auth.ts", &src3, &exists, None);
        assert_eq!(f.contract, h.contract, "body edits keep the contract");
        assert_ne!(f.hash, h.hash);
    }

    #[test]
    fn next_serves_a_file_at_the_path_of_its_folders() {
        for (rel, path) in [("src/app/api/users/[id]/route.ts", "/api/users/*"), ("app/(shop)/api/(a)/users/route.ts", "/api/users"), ("web/app/(shop)/api/@x/users/route.ts", "/api/users")] {
            assert_eq!(next_route(rel).as_deref(), Some(path), "{rel}");
        }
        for (rel, path) in [("pages/api/users.ts", Some("/api/users")), ("src/pages/api/users/[id].js", Some("/api/users/*")), ("web/pages/api/index.ts", Some("/api")), ("src/pages/api/Users.tsx", None), ("pages/users.ts", None), ("mypages/api/users.ts", None)] {
            assert_eq!(next_page(rel).as_deref(), path, "{rel}");
        }
    }

    #[test]
    fn api_usage() {
        let src = "const r = await fetch(`${BASE}/api/auth/login?x=1`, {method:'POST'}); axios.get('/api/users/' + id)";
        let f = analyze("web/src/LoginForm.tsx", src, &|_| false, None);
        assert!(f.api_used.contains("/api/auth/login"), "{:?}", f.api_used);
        assert!(f.api_used.contains("/api/users/*"), "{:?}", f.api_used);
    }

    #[test]
    fn a_route_parameter_is_one_in_any_style() {
        for p in ["/users/:id", "/users/{user_id}", "/users/{path:path}", "/users/<int:id>", "/users/${id}", "http://api:8000/users/${id}?full=1", "/users/%s", "/users/{}"] {
            assert_eq!(norm_api(p).as_deref(), Some("/users/*"), "{p}");
        }
        assert_eq!(norm_api("${BASE}/orders${query}").as_deref(), Some("/orders"));
        let used = |ext: &str, src: &str| analyze(&format!("x.{ext}"), src, &|_| false, None).api_used.into_iter().collect::<Vec<_>>();
        assert_eq!(used("ts", "fetch(BASE + '/api/users/' + id + '/posts')"), ["/api/users/*/posts"]);
        assert_eq!(used("ts", "fetch('/api/orders' + query)"), ["/api/orders"]);
        assert_eq!(used("py", "requests.get('/api/users/' + uid)\nrequests.get('/api/items/{}'.format(i))\nrequests.get('/api/tags/%s' % t)"), ["/api/items/*", "/api/tags/*", "/api/users/*"]);
        assert_eq!(used("go", "package a\nfunc f() { http.Get(base + \"/api/users/\" + id); http.Get(fmt.Sprintf(\"/api/items/%d\", i)) }"), ["/api/items/*", "/api/users/*"]);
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
        let f = analyze("app/auth.py", src, &exists, None);
        assert!(f.imports.contains("app/models.py"));
        assert!(f.imports.contains("app/db.py"));
        assert!(f.api_provided.contains("/login"));
        assert!(f.exports.iter().any(|e| e.starts_with("def login")));
    }
}
