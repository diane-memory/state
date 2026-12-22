//! Contracts from syntax trees (tree-sitter): what a file offers other code (its export surface),
//! what it imports, the HTTP routes it serves and the ones it calls. Exact where the regular
//! expressions it replaces guessed: comments and strings never count, multi-line signatures,
//! class and impl members, re-exports, `__all__`, router prefixes and decorators are understood.
//!
//! Each entry of the export surface is one normalised line (`export function login(req:
//! LoginRequest): Promise<Token>`, `class User.email: str`): the contract hash covers the set,
//! and a change lists the lines that went away and the ones that came.

use regex::Regex;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::OnceLock;
use tree_sitter::{Language, Node, Parser, Tree};

/// What the index needs from one file, before import paths are resolved against the repository.
#[derive(Default, Debug)]
pub struct Facts {
    pub exports: BTreeSet<String>,
    pub imports: Vec<Import>,
    /// (METHOD, raw path)
    pub routes: Vec<(String, String)>,
    /// (METHOD, raw path, what its handler sends back, as written in the code); the path is empty
    /// for a function named after a method (`export function GET`), whose path is its file's
    pub answers: Vec<(String, String, String)>,
    /// raw URLs or paths this file calls
    pub api_used: Vec<String>,
    /// the same through a client made in another file: (index in `imports`, its name there, path)
    pub api_through: Vec<(usize, String, String)>,
    pub mounts: Vec<Mount>,
    /// Rust: the source with comments, strings and `use` lines blanked (same byte offsets), for
    /// the paths written out in the code, which macros hide from the syntax tree
    pub code_only: Option<String>,
    /// the text does not parse as a whole: half-written, half-merged, or newer than the grammar
    pub broken: bool,
    /// Rust: inline modules (`mod tests { … }`) as byte ranges: `super::` there is this very file
    pub inline_mods: Vec<(usize, usize)>,
    /// Rust: what a first path segment stands for here: `mod user;` → self::user, a `use`d name
    /// → its path
    pub local: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Module {
    /// a JS/TS module specifier (`./db`, `@/lib/x`)
    Js(String),
    /// `from ..pkg.mod import …` → dots "..", module "pkg.mod"; `import pkg.mod` is `whole`
    Py { dots: String, module: String, whole: bool },
    /// `use crate::user::load` → the whole path
    Rs(Vec<String>),
    /// `import "example.com/shop/user"`; empty: the package of the file itself
    Go(String),
}

/// One import: from where, which names, and which of them this file hands on.
#[derive(Debug, Clone, PartialEq)]
pub struct Import {
    pub from: Module,
    /// each name taken, with the members the code uses on it (`from app import models` →
    /// models: load_user). `*`: any, it cannot be told. A namespace import takes its members.
    pub names: BTreeMap<String, BTreeSet<String>>,
    /// a re-export: name offered here → its name there; `*` → `*` for all of them, and
    /// name → `*` for the module itself
    pub passes: BTreeMap<String, String>,
}

/// `app.use('/api/users', users)`, `app.include_router(users.router, prefix="/api")`: a router and
/// where its routes are served.
#[derive(Debug, Clone, PartialEq)]
pub struct Mount {
    pub prefix: String,
    /// what it is imported by (index in `Facts::imports`); None: it is made in this file
    pub import: Option<usize>,
    /// its name there, and the member of that which is the router (empty: itself)
    pub name: String,
    pub member: String,
}

impl Import {
    fn of<'a>(from: Module, names: impl IntoIterator<Item = &'a str>) -> Import {
        Import { from, names: names.into_iter().map(|n| (n.to_string(), BTreeSet::new())).collect(), passes: BTreeMap::new() }
    }

    fn passing(mut self, here: &str, there: &str) -> Import {
        self.passes.insert(here.to_string(), there.to_string());
        self
    }
}

/// Object text → the members read on it anywhere in the file (`models` → load_user).
type Members = HashMap<String, BTreeSet<String>>;
/// A local name → the import it came from (index in `Facts::imports`) and its name there.
type Locals = HashMap<String, (usize, String)>;

#[derive(Clone, Copy, PartialEq)]
enum Lang {
    Ts,
    Tsx,
    Py,
    Rs,
    Go,
}

fn language(l: Lang) -> Language {
    match l {
        Lang::Ts => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        Lang::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        Lang::Py => tree_sitter_python::LANGUAGE.into(),
        Lang::Rs => tree_sitter_rust::LANGUAGE.into(),
        Lang::Go => tree_sitter_go::LANGUAGE.into(),
    }
}

fn parse(l: Lang, src: &str) -> Option<Tree> {
    thread_local! {
        static PARSERS: RefCell<BTreeMap<u8, Parser>> = RefCell::new(BTreeMap::new());
    }
    PARSERS.with(|p| {
        let mut p = p.borrow_mut();
        let parser = p.entry(l as u8).or_insert_with(|| {
            let mut x = Parser::new();
            x.set_language(&language(l)).expect("grammar matches the tree-sitter version");
            x
        });
        parser.parse(src, None)
    })
}

/// None: a language without a grammar here (the caller falls back to its own scan).
pub fn facts(ext: &str, src: &str) -> Option<Facts> {
    let (lang, code) = match ext {
        "ts" | "mts" | "cts" => (Lang::Ts, src.to_string()),
        "tsx" | "js" | "jsx" | "mjs" | "cjs" => (Lang::Tsx, src.to_string()),
        // single-file components: the <script> blocks, at their own offsets
        "vue" | "svelte" => (Lang::Tsx, script_blocks(src)),
        "py" | "pyi" => (Lang::Py, src.to_string()),
        "rs" => (Lang::Rs, src.to_string()),
        "go" => (Lang::Go, src.to_string()),
        _ => return None,
    };
    let tree = parse(lang, &code)?;
    let root = tree.root_node();
    let b = code.as_bytes();
    let mut f = Facts { broken: root.has_error(), ..Default::default() };
    match lang {
        Lang::Ts | Lang::Tsx => js(root, b, &mut f),
        Lang::Py => py(root, b, &mut f),
        Lang::Rs => {
            rs_items(root, b, "", &mut f);
            rs_uses(root, b, 0, &mut f);
            f.code_only = Some(blank(root, b, &["line_comment", "block_comment", "string_literal", "raw_string_literal", "char_literal", "use_declaration"]));
        }
        Lang::Go => go(root, b, &mut f),
    }
    Some(f)
}

// ---------------------------------------------------------------- shared helpers

fn text<'a>(n: Node, b: &'a [u8]) -> &'a str {
    n.utf8_text(b).unwrap_or("")
}

fn field<'t>(n: Node<'t>, name: &str) -> Option<Node<'t>> {
    n.child_by_field_name(name)
}

fn kids<'t>(n: Node<'t>) -> Vec<Node<'t>> {
    let mut c = n.walk();
    n.children(&mut c).collect()
}

fn named<'t>(n: Node<'t>) -> Vec<Node<'t>> {
    let mut c = n.walk();
    n.named_children(&mut c).collect()
}

fn is_comment(k: &str) -> bool {
    matches!(k, "comment" | "line_comment" | "block_comment")
}

/// The source of `n` from its start up to `end` (a byte offset inside it), comments dropped and
/// whitespace collapsed to single spaces, and without what else only formats it: the kind of
/// quotes, and what separates the members of a type (`;`, `,` or a new line).
fn sig_until(n: Node, b: &[u8], end: usize) -> String {
    let (start, end) = (n.start_byte(), end.min(n.end_byte()).max(n.start_byte()));
    let mut cuts: Vec<(usize, usize, &str)> = Vec::new();
    let mut stack = vec![n];
    while let Some(x) = stack.pop() {
        if x.start_byte() >= end || x.end_byte() <= start {
            continue;
        }
        if is_comment(x.kind()) {
            cuts.push((x.start_byte().max(start), x.end_byte().min(end), " "));
            continue;
        }
        let t = text(x, b);
        if x.kind() == "string" && x.end_byte() <= end && t.len() > 1 && t.starts_with('\'') && !t.starts_with("'''") && !t.contains(['"', '\\']) {
            cuts.extend([(x.start_byte(), x.start_byte() + 1, "\""), (x.end_byte() - 1, x.end_byte(), "\"")]);
        }
        if matches!(x.kind(), "interface_body" | "object_type" | "interface_type") && x.end_byte() <= end {
            cuts.extend(kids(x).iter().filter(|k| matches!(k.kind(), ";" | ",")).map(|k| (k.start_byte(), k.end_byte(), "")));
            cuts.extend(named(x).iter().filter(|k| !is_comment(k.kind())).map(|k| (k.end_byte(), k.end_byte(), "; ")));
        }
        stack.extend(kids(x));
    }
    cuts.sort();
    let mut out = String::new();
    let mut at = start;
    for (s, e, instead) in cuts {
        if s > at {
            out.push_str(&String::from_utf8_lossy(&b[at..s]));
        }
        out.push_str(instead);
        at = at.max(e);
    }
    if at < end {
        out.push_str(&String::from_utf8_lossy(&b[at..end]));
    }
    collapse(&out)
}

fn whole(n: Node, b: &[u8]) -> String {
    sig_until(n, b, n.end_byte())
}

/// Up to the node's body (the field `body`), without it.
fn head(n: Node, b: &[u8]) -> String {
    match field(n, "body") {
        Some(body) => sig_until(n, b, body.start_byte()),
        None => whole(n, b),
    }
}

fn collapse(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            space = true;
        } else {
            if space && !out.is_empty() {
                out.push(' ');
            }
            space = false;
            out.push(c);
        }
    }
    // `( a` / `a )` / `a ,` → tight, so formatting alone never changes a contract
    let mut t = out;
    for (from, to) in [("( ", "("), (" )", ")"), (" ,", ","), ("[ ", "["), (" ]", "]"), ("< ", "<"), (" >", ">"), (" ;", ";"), (" :", ":"), (",)", ")"), (",]", "]"), (",>", ">"), (", }", " }"), ("; }", " }"), (";}", "}")] {
        while t.contains(from) {
            t = t.replace(from, to);
        }
    }
    t.trim_end_matches([';', ',', ':', '{']).trim().to_string()
}

/// String literal content: quotes and string prefixes dropped; `${x}`, `{x}` (f-strings) kept as
/// `${…}` so the route normaliser treats them as parameters.
fn string_value(n: Node, b: &[u8]) -> Option<String> {
    let t = text(n, b);
    match n.kind() {
        "string" | "interpreted_string_literal" | "raw_string_literal" | "string_literal" => {
            let t = t.trim_start_matches(|c: char| c.is_ascii_alphabetic());
            let q = t.chars().next()?;
            if !matches!(q, '"' | '\'' | '`') {
                return None;
            }
            let quotes = if t.starts_with("\"\"\"") || t.starts_with("'''") { 3 } else { 1 };
            if t.len() < 2 * quotes {
                return None;
            }
            let inner = &t[quotes..t.len() - quotes];
            // a Python f-string: {expr} → ${expr}
            let f = text(n, b).starts_with(['f', 'F']) || text(n, b).starts_with("rf") || text(n, b).starts_with("fr");
            Some(if f { inner.replace('{', "${") } else { inner.to_string() })
        }
        "template_string" => Some(t.trim_matches('`').to_string()),
        _ => None,
    }
}

/// Argument `idx` of a call as the text of a URL or a path: a literal, or one put together from
/// literals and values, where each value stands as `${}`.
fn arg_string(call: Node, b: &[u8], idx: usize) -> Option<String> {
    let args = field(call, "arguments")?;
    built_string(named(args).into_iter().filter(|x| !is_comment(x.kind())).nth(idx)?, b)
}

fn built_string(a: Node, b: &[u8]) -> Option<String> {
    match a.kind() {
        // '/api/users/' + id, base + '/api/users', '/api/users/%s' % id
        "binary_expression" | "binary_operator" => {
            let (l, r) = (field(a, "left")?, field(a, "right")?);
            match kids(a).get(1).map(|o| text(*o, b)) {
                Some("%") => built_string(l, b),
                Some("+") => match (built_string(l, b), built_string(r, b)) {
                    (None, None) => None,
                    (l, r) => Some(format!("{}{}", l.unwrap_or("${}".into()), r.unwrap_or("${}".into()))),
                },
                _ => None,
            }
        }
        // "/api/users/{}".format(id), fmt.Sprintf("/api/users/%s", id)
        "call" | "call_expression" => {
            let func = field(a, "function")?;
            match text(func, b) {
                "fmt.Sprintf" => arg_string(a, b, 0),
                t if t.ends_with(".format") => field(func, "object").and_then(|o| string_value(o, b)),
                _ => None,
            }
        }
        _ => string_value(a, b),
    }
}

/// Keyword argument `name=` of a Python call, as a string, or as a list of strings.
fn py_kwarg(call: Node, b: &[u8], name: &str) -> Vec<String> {
    let Some(args) = field(call, "arguments") else { return vec![] };
    for a in named(args) {
        if a.kind() == "keyword_argument" && field(a, "name").map(|x| text(x, b) == name).unwrap_or(false) {
            let Some(v) = field(a, "value") else { continue };
            return match v.kind() {
                "list" | "tuple" | "set" => named(v).into_iter().filter_map(|x| string_value(x, b)).collect(),
                _ => string_value(v, b).into_iter().collect(),
            };
        }
    }
    vec![]
}

/// The source with the given node kinds replaced by spaces (newlines kept).
fn blank(root: Node, b: &[u8], kinds: &[&str]) -> String {
    let mut out = b.to_vec();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if kinds.contains(&n.kind()) {
            for x in &mut out[n.start_byte()..n.end_byte()] {
                if *x != b'\n' {
                    *x = b' ';
                }
            }
            continue;
        }
        stack.extend(kids(n));
    }
    String::from_utf8_lossy(&out).to_string()
}

/// Every node of the tree, depth first.
fn each<'t>(root: Node<'t>, mut f: impl FnMut(Node<'t>)) {
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        f(n);
        let mut k = kids(n);
        k.reverse();
        stack.extend(k);
    }
}

pub fn join_route(prefix: &str, path: &str) -> String {
    if prefix.is_empty() {
        return path.to_string();
    }
    if path.trim_matches('/').is_empty() {
        return prefix.trim_end_matches('/').to_string();
    }
    format!("{}/{}", prefix.trim_end_matches('/'), path.trim_start_matches('/'))
}

const HTTP: &[&str] = &["get", "post", "put", "patch", "delete", "head", "options", "all"];
/// Objects whose `.get('/x')` calls an API rather than declaring a route.
const CLIENTS: &[&str] = &["axios", "api", "client", "http", "ky", "$http", "request", "superagent", "got", "ofetch", "$fetch", "httpClient", "apiClient"];

/// `<script>` blocks of a .vue/.svelte file, everything else blanked (offsets kept).
fn script_blocks(src: &str) -> String {
    let mut out: Vec<u8> = src.bytes().map(|c| if c == b'\n' { b'\n' } else { b' ' }).collect();
    let lower = src.to_ascii_lowercase();
    let mut at = 0;
    while let Some(s) = lower[at..].find("<script") {
        let s = at + s;
        let Some(open_end) = lower[s..].find('>').map(|i| s + i + 1) else { break };
        let Some(close) = lower[open_end..].find("</script>").map(|i| open_end + i) else { break };
        out[open_end..close].copy_from_slice(&src.as_bytes()[open_end..close]);
        at = close + 9;
    }
    String::from_utf8_lossy(&out).to_string()
}

// ---------------------------------------------------------------- JavaScript / TypeScript

fn js(root: Node, b: &[u8], f: &mut Facts) {
    // imports, requires, routes and calls anywhere in the file
    let decls = js_decls(root, b);
    let mut controllers: Vec<(Node, String)> = Vec::new();
    let mut members: Members = HashMap::new();
    let mut imported: Vec<(String, Node)> = Vec::new();
    let mut calls: Vec<Node> = Vec::new();
    each(root, |n| match n.kind() {
        "import_statement" => {
            if let Some(s) = field(n, "source").and_then(|s| string_value(s, b)) {
                imported.push((s, n));
            }
        }
        "member_expression" | "nested_identifier" | "nested_type_identifier" => {
            let (o, m) = (field(n, "object").or_else(|| field(n, "module")), field(n, "property").or_else(|| field(n, "name")));
            if let (Some(o), Some(m)) = (o.filter(|o| o.kind() == "identifier"), m) {
                members.entry(text(o, b).to_string()).or_default().insert(text(m, b).to_string());
            }
        }
        "call_expression" => {
            if let Some(s) = js_required(n, b) {
                imported.push((s, n));
            }
            calls.push(n);
        }
        "class_declaration" | "abstract_class_declaration" | "class" => {
            // NestJS: @Controller('users') on the class
            for d in decorators_of(n) {
                if let Some((name, arg)) = decorator_call(d, b) {
                    if name == "Controller" {
                        controllers.push((n, arg.unwrap_or_default()));
                    }
                }
            }
        }
        _ => {}
    });
    let locals = js_imports(imported, &members, b, f);
    for n in calls {
        js_call(n, b, &decls, &locals, f);
        js_mount(n, b, &decls, &locals, f);
    }
    for (name, d) in decls.iter().filter(|(n, _)| HTTP.contains(&n.to_ascii_lowercase().as_str()) && n.chars().all(|c| c.is_ascii_uppercase())) {
        f.answers.extend(js_answer(*d, b, &decls).map(|a| (name.clone(), String::new(), a)));
    }
    for n in named(root) {
        match n.kind() {
            "export_statement" => js_export(n, b, &decls, &locals, f),
            // CommonJS: module.exports = …, exports.x = …
            "expression_statement" => {
                if let Some(a) = named(n).into_iter().find(|x| x.kind() == "assignment_expression") {
                    js_commonjs(a, b, &decls, &locals, f);
                }
            }
            _ => {}
        }
    }
    for (class, prefix) in controllers {
        let Some(body) = field(class, "body") else { continue };
        let mut pending: Vec<Node> = Vec::new();
        for m in named(body) {
            if m.kind() == "decorator" {
                pending.push(m);
                continue;
            }
            let mut ds = std::mem::take(&mut pending);
            ds.extend(named(m).into_iter().filter(|x| x.kind() == "decorator"));
            for d in ds {
                if let Some((name, arg)) = decorator_call(d, b) {
                    let method = name.to_ascii_lowercase();
                    if HTTP.contains(&method.as_str()) {
                        let path = join_route(&format!("/{}", prefix.trim_start_matches('/')), &arg.unwrap_or_default());
                        f.answers.extend(js_answer(m, b, &decls).map(|a| (method.to_uppercase(), path.clone(), a)));
                        f.routes.push((method.to_uppercase(), path));
                    }
                }
            }
        }
    }
}

/// The module a `require('./x')` or `import('./x')` names.
fn js_required(call: Node, b: &[u8]) -> Option<String> {
    let func = field(call, "function")?;
    let is = func.kind() == "import" || func.kind() == "identifier" && matches!(text(func, b), "require" | "import");
    is.then(|| arg_string(call, b, 0)).flatten()
}

/// What one import statement, `require(…)` or `import(…)` takes: `(name there, local name)`; the
/// name `*` binds the whole module. None: it cannot be told.
fn js_taken(n: Node, b: &[u8]) -> Option<Vec<(String, String)>> {
    let mut out = Vec::new();
    if n.kind() == "import_statement" {
        for c in named(n).into_iter().filter(|c| c.kind() == "import_clause").flat_map(named) {
            match c.kind() {
                "identifier" => out.push(("default".into(), text(c, b).to_string())),
                "namespace_import" => out.extend(named(c).first().map(|x| ("*".to_string(), text(*x, b).to_string()))),
                "named_imports" => {
                    for s in named(c).into_iter().filter(|s| s.kind() == "import_specifier") {
                        let name = field(s, "name").map(|x| text(x, b)).unwrap_or("");
                        out.push((name.to_string(), field(s, "alias").map(|x| text(x, b)).unwrap_or(name).to_string()));
                    }
                }
                _ => {}
            }
        }
        return Some(out);
    }
    // const x = require(…), const { a, b: c } = await import(…)
    let mut p = n.parent()?;
    while matches!(p.kind(), "await_expression" | "parenthesized_expression") {
        p = p.parent()?;
    }
    if p.kind() == "expression_statement" {
        return Some(out);
    }
    let name = Some(p).filter(|p| p.kind() == "variable_declarator").and_then(|p| field(p, "name"))?;
    if name.kind() == "identifier" {
        return Some(vec![("*".into(), text(name, b).to_string()), ("default".into(), text(name, b).to_string())]);
    }
    for k in Some(name).filter(|n| n.kind() == "object_pattern").map(named)? {
        match k.kind() {
            "shorthand_property_identifier_pattern" => out.push((text(k, b).to_string(), text(k, b).to_string())),
            "pair_pattern" => out.push((field(k, "key").map(|x| text(x, b)).unwrap_or("").to_string(), field(k, "value").map(|x| text(x, b)).unwrap_or("").to_string())),
            _ => return None,
        }
    }
    Some(out)
}

fn js_imports(imported: Vec<(String, Node)>, members: &Members, b: &[u8], f: &mut Facts) -> Locals {
    let mut locals = Locals::new();
    for (spec, n) in imported {
        let mut imp = Import::of(Module::Js(spec), []);
        match js_taken(n, b) {
            Some(taken) => {
                for (name, local) in taken {
                    if name == "*" {
                        imp.names.extend(members.get(&local).into_iter().flatten().map(|m| (m.clone(), BTreeSet::new())));
                    } else {
                        imp.names.insert(name.clone(), BTreeSet::new());
                    }
                    locals.entry(local).or_insert((f.imports.len(), name));
                }
            }
            None => {
                imp.names.insert("*".into(), BTreeSet::new());
            }
        }
        f.imports.push(imp);
    }
    locals
}

/// `app`, `router`, `authRouter`, `userRoutes`, `fastify`…: an object that declares routes (a
/// `Map`'s `get('/x')` does not).
fn is_router(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    matches!(l.as_str(), "app" | "router" | "routes" | "route" | "server" | "r" | "fastify" | "hono" | "api" | "express") || l.ends_with("router") || l.ends_with("routes") || l.ends_with("app") || l.ends_with("server")
}

/// More of an answer than this is not kept word for word, only whether it changed.
const ANSWER: usize = 240;

/// The different things a handler sends back as one line.
fn one_answer(mut all: Vec<String>) -> Option<String> {
    let mut seen = BTreeSet::new();
    all.retain(|a| !a.is_empty() && seen.insert(a.clone()));
    let a = all.join(" | ");
    let cut = a.char_indices().nth(ANSWER).map(|(i, _)| i);
    (!a.is_empty()).then(|| match cut {
        Some(i) => format!("{}… #{}", &a[..i], &crate::index::hash_hex(a.as_bytes())[..8]),
        None => a,
    })
}

/// Whether a status written in the code says that this is no answer but an error.
fn error_status(n: Node, b: &[u8]) -> bool {
    matches!(n.kind(), "number" | "integer") && text(n, b).parse::<u32>().is_ok_and(|s| (400..600).contains(&s))
}

/// What a request handler sends back: `res.json(x)`, `c.json(x)`, `Response.json(x)`, else what it
/// returns. A local name stands for the value it was given; errors (`res.status(404)`) are left out.
fn js_answer(h: Node, b: &[u8], decls: &HashMap<String, Node>) -> Option<String> {
    let mut h = h;
    // listOrders, async (req, res) => {…}, wrap(async (req, res) => {…})
    for _ in 0..4 {
        h = match h.kind() {
            "identifier" => *decls.get(text(h, b))?,
            "variable_declarator" => field(h, "value")?,
            "call_expression" => named(field(h, "arguments")?).into_iter().find(|a| matches!(a.kind(), "arrow_function" | "function_expression" | "identifier"))?,
            _ => break,
        };
    }
    let body = field(h, "body")?;
    let mut values: HashMap<&str, Node> = HashMap::new();
    let (mut sent, mut returned): (Vec<Node>, Vec<Node>) = (vec![], vec![]);
    if body.kind() != "statement_block" {
        returned.push(body);
    }
    each(body, |n| match n.kind() {
        "variable_declarator" => {
            if let (Some(name), Some(v)) = (field(n, "name"), field(n, "value")) {
                values.insert(text(name, b), v);
            }
        }
        "call_expression" => {
            let Some(func) = field(n, "function").filter(|f| f.kind() == "member_expression") else { return };
            let (Some(obj), Some(prop)) = (field(func, "object"), field(func, "property")) else { return };
            let who = text(obj, b).split(['.', '(']).next().unwrap_or("");
            if !matches!(text(prop, b), "json" | "send" | "jsonp") || !matches!(who, "res" | "response" | "reply" | "rep" | "c" | "ctx" | "context" | "Response" | "NextResponse") {
                return;
            }
            let args = field(n, "arguments").map(named).unwrap_or_default();
            // res.status(404).json(…), c.json(…, 404), Response.json(…, { status: 404 })
            let mut error = false;
            for x in std::iter::once(obj).chain(args.iter().skip(1).copied()) {
                each(x, |y| error |= error_status(y, b));
            }
            sent.extend(args.first().filter(|_| !error));
        }
        "return_statement" => {
            let mut up = n.parent();
            while let Some(p) = up.filter(|p| !matches!(p.kind(), "arrow_function" | "function_expression" | "function_declaration" | "method_definition")) {
                up = p.parent();
            }
            if up.is_some_and(|p| p.id() == h.id()) {
                returned.extend(named(n).first());
            }
        }
        _ => {}
    });
    let mut show = |n: &Node| -> String {
        let mut n = *n;
        for _ in 0..3 {
            n = match n.kind() {
                "identifier" => match values.get(text(n, b)) {
                    Some(v) => *v,
                    None => break,
                },
                "await_expression" | "parenthesized_expression" => named(n).first().copied().unwrap_or(n),
                _ => break,
            };
        }
        whole(n, b)
    };
    let all = if sent.is_empty() { returned.iter().filter(|r| !text(**r, b).starts_with("res.")).map(&mut show).collect() } else { sent.iter().map(&mut show).collect() };
    one_answer(all)
}

fn decorators_of(n: Node) -> Vec<Node> {
    let mut out: Vec<Node> = named(n).into_iter().filter(|x| x.kind() == "decorator").collect();
    // `@Controller() export class X` hangs the decorator on the export statement
    if let Some(p) = n.parent().filter(|p| p.kind() == "export_statement") {
        out.extend(named(p).into_iter().filter(|x| x.kind() == "decorator"));
    }
    out
}

/// `@Name('arg')` → (Name, Some(arg)); `@Name()` / `@Name` → (Name, None).
fn decorator_call(d: Node, b: &[u8]) -> Option<(String, Option<String>)> {
    let inner = named(d).into_iter().find(|x| !is_comment(x.kind()))?;
    match inner.kind() {
        "call_expression" => {
            let name = text(field(inner, "function")?, b).rsplit('.').next()?.to_string();
            Some((name, arg_string(inner, b, 0)))
        }
        "identifier" | "member_expression" => Some((text(inner, b).rsplit('.').next()?.to_string(), None)),
        _ => None,
    }
}

/// The base URL a client of this file is made with, or, for a `name` it does not declare (a default
/// export), the one there is: `const api = axios.create({ baseURL: "/api" })`.
pub fn base_url(ext: &str, src: &str, name: &str) -> Option<String> {
    let tree = parse(if ext == "ts" { Lang::Ts } else { Lang::Tsx }, src)?;
    let decls = js_decls(tree.root_node(), src.as_bytes());
    client_base(decls.get(name).map(|d| text(*d, src.as_bytes())).unwrap_or(src))
}

fn client_base(made: &str) -> Option<String> {
    static R: OnceLock<Regex> = OnceLock::new();
    // (the last string of the value: `process.env.API ?? "/api"`)
    let r = R.get_or_init(|| Regex::new(r#"\b(?:baseURL|baseUrl|prefixUrl)\s*:[^,\n]*['"`]([^'"`]*)['"`]"#).unwrap());
    r.captures(made).map(|c| c[1].to_string())
}

/// Whether a variable of this file is set to a router: `express.Router()`, `new Hono()`.
fn makes_router(name: &str, b: &[u8], decls: &HashMap<String, Node>) -> bool {
    decls.get(name).is_some_and(|d| ["Router(", "Hono(", "Hono<", "express("].iter().any(|m| text(*d, b).contains(m)))
}

/// Express and Koa `use`, Hono `route`, Fastify `register`: routers imported or made here, and the
/// path they are put at. A function in between (`app.use('/api', auth, users)`) serves nothing,
/// which shows when its file has no routes.
fn js_mount(n: Node, b: &[u8], decls: &HashMap<String, Node>, locals: &Locals, f: &mut Facts) {
    let Some(func) = field(n, "function").filter(|x| x.kind() == "member_expression") else { return };
    let (Some(on), Some(how)) = (field(func, "object"), field(func, "property")) else { return };
    if !matches!(text(how, b), "use" | "route" | "register") || !makes_router(text(on, b), b, decls) && !is_router(text(on, b).rsplit('.').next().unwrap_or("")) {
        return;
    }
    let args: Vec<Node> = field(n, "arguments").map(named).unwrap_or_default().into_iter().filter(|a| !is_comment(a.kind())).collect();
    let option = |o: &Node| named(*o).into_iter().find(|p| p.kind() == "pair" && field(*p, "key").is_some_and(|k| text(k, b) == "prefix")).and_then(|p| built_string(field(p, "value")?, b));
    let prefix = args.first().and_then(|a| built_string(*a, b)).or_else(|| args.iter().filter(|a| a.kind() == "object").find_map(option)).unwrap_or_default();
    for a in args {
        // require('./users'), users.routes(), usersRouter(db)
        if let Some(spec) = (a.kind() == "call_expression").then(|| js_required(a, b)).flatten() {
            let import = f.imports.iter().position(|i| i.from == Module::Js(spec.clone()));
            f.mounts.push(Mount { prefix: prefix.clone(), import, name: "*".into(), member: String::new() });
            continue;
        }
        let made = field(a, "function").filter(|_| a.kind() == "call_expression").unwrap_or(a);
        let a = field(made, "object").filter(|_| field(made, "property").is_some_and(|p| text(p, b) == "routes")).unwrap_or(made);
        let (name, member) = match a.kind() {
            "identifier" => (text(a, b), ""),
            "member_expression" => (field(a, "object").map(|o| text(o, b)).unwrap_or(""), field(a, "property").map(|p| text(p, b)).unwrap_or("")),
            _ => continue,
        };
        match locals.get(name) {
            Some((i, there)) => f.mounts.push(Mount { prefix: prefix.clone(), import: Some(*i), name: there.clone(), member: member.to_string() }),
            None if makes_router(name, b, decls) => f.mounts.push(Mount { prefix: prefix.clone(), import: None, name: name.to_string(), member: String::new() }),
            None => {}
        }
    }
}

fn js_call(n: Node, b: &[u8], decls: &HashMap<String, Node>, locals: &Locals, f: &mut Facts) {
    let Some(func) = field(n, "function") else { return };
    match func.kind() {
        "identifier" | "import" => {
            let name = text(func, b);
            if name == "fetch" || name == "$fetch" || name == "ofetch" || name == "useFetch" {
                if let Some(s) = arg_string(n, b, 0) {
                    f.api_used.push(s);
                }
            }
        }
        "member_expression" => {
            let (Some(obj), Some(prop)) = (field(func, "object"), field(func, "property")) else { return };
            let method = text(prop, b).to_ascii_lowercase();
            if !HTTP.contains(&method.as_str()) {
                return;
            }
            // router.route('/x').get(h)
            let (obj_name, path) = if obj.kind() == "call_expression" && field(obj, "function").and_then(|g| field(g, "property")).map(|p| text(p, b) == "route").unwrap_or(false) {
                ("router".to_string(), arg_string(obj, b, 0))
            } else {
                (text(obj, b).to_string(), arg_string(n, b, 0))
            };
            let Some(path) = path else { return };
            let last = obj_name.rsplit('.').next().unwrap_or("");
            // (`api` may be either)
            let router = makes_router(&obj_name, b, decls);
            if !router && (CLIENTS.contains(&last) || last.ends_with("Client") || last.ends_with("client") || path.contains("://")) {
                match (locals.get(&obj_name), decls.get(&obj_name).and_then(|d| client_base(text(*d, b)))) {
                    _ if path.contains("://") => f.api_used.push(path),
                    (Some((i, there)), _) => f.api_through.push((*i, there.clone(), path)),
                    (_, base) => f.api_used.push(join_route(&base.unwrap_or_default(), &path)),
                }
            } else if path.starts_with('/') && (router || is_router(last)) {
                let method = if method == "all" { "ANY".into() } else { method.to_uppercase() };
                // the last argument handles the request, what stands before it is middleware
                let handler = field(n, "arguments").and_then(|a| named(a).into_iter().rfind(|x| !is_comment(x.kind())));
                f.answers.extend(handler.and_then(|h| js_answer(h, b, decls)).map(|a| (method.clone(), path.clone(), a)));
                f.routes.push((method, path));
            }
        }
        _ => {}
    }
}

/// The top-level declarations of a file by name: what `export { f }`, `export default f` and
/// `module.exports = { f }` offer.
fn js_decls<'t>(root: Node<'t>, b: &[u8]) -> HashMap<String, Node<'t>> {
    let mut out = HashMap::new();
    for n in named(root) {
        let n = if n.kind() == "export_statement" { field(n, "declaration").unwrap_or(n) } else { n };
        match n.kind() {
            "lexical_declaration" | "variable_declaration" => {
                for v in named(n).into_iter().filter(|x| x.kind() == "variable_declarator") {
                    out.insert(field(v, "name").map(|x| text(x, b)).unwrap_or("").to_string(), v);
                }
            }
            _ => {
                if let Some(name) = field(n, "name") {
                    out.insert(text(name, b).to_string(), n);
                }
            }
        }
    }
    out
}

/// The surface of the local declaration `name`, offered under `as_name` when that differs.
fn js_local(name: &str, as_name: &str, prefix: &str, b: &[u8], decls: &HashMap<String, Node>, f: &mut Facts) -> bool {
    let Some(d) = decls.get(name) else { return false };
    let mut one = Facts::default();
    js_declaration(*d, b, prefix, &mut one);
    for l in one.exports {
        f.exports.insert(if name == as_name { l } else { format!("{prefix}{as_name} (= {})", l.trim_start_matches(prefix)) });
    }
    true
}

/// `name` was imported here and is offered to others as `as_name`.
fn pass_on(name: &str, as_name: &str, locals: &Locals, f: &mut Facts) {
    if let Some((i, there)) = locals.get(name) {
        f.imports[*i].passes.insert(as_name.to_string(), there.clone());
    }
}

fn js_export(n: Node, b: &[u8], decls: &HashMap<String, Node>, locals: &Locals, f: &mut Facts) {
    let default = kids(n).iter().any(|k| k.kind() == "default");
    let prefix = if default { "export default " } else { "export " };
    let source = field(n, "source").and_then(|s| string_value(s, b));
    let clause = named(n).into_iter().find(|k| k.kind() == "export_clause");
    if let Some(clause) = clause {
        let mut from = source.map(|s| Import::of(Module::Js(s), []));
        for s in named(clause).into_iter().filter(|k| k.kind() == "export_specifier") {
            let name = field(s, "name").map(|x| text(x, b)).unwrap_or("");
            let alias = field(s, "alias").map(|x| text(x, b)).unwrap_or(name);
            match &mut from {
                Some(i) => {
                    i.passes.insert(alias.to_string(), name.to_string());
                }
                None if js_local(name, alias, prefix, b, decls, f) => continue,
                None => pass_on(name, alias, locals, f),
            }
            f.exports.insert(if alias == name { format!("export {name}") } else { format!("export {alias} (= {name})") });
        }
        f.imports.extend(from);
        return;
    }
    if let Some(src) = source {
        // export * from './x' / export * as ns from './x'
        let ns = named(n).into_iter().find(|k| k.kind() == "namespace_export").and_then(|k| named(k).first().map(|x| text(*x, b).to_string()));
        f.exports.insert(format!("{} from {src}", sig_until(n, b, field(n, "source").map(|s| s.start_byte()).unwrap_or(n.end_byte())).trim_end_matches(" from")));
        f.imports.push(Import::of(Module::Js(src), []).passing(ns.as_deref().unwrap_or("*"), "*"));
        return;
    }
    let Some(d) = field(n, "declaration").or_else(|| field(n, "value")) else {
        f.exports.insert(whole(n, b));
        return;
    };
    if d.kind() == "identifier" {
        let name = text(d, b);
        pass_on(name, "default", locals, f);
        if js_local(name, name, prefix, b, decls, f) {
            return;
        }
    }
    js_declaration(d, b, prefix, f);
}

fn js_declaration(d: Node, b: &[u8], prefix: &str, f: &mut Facts) {
    match d.kind() {
        "function_declaration" | "generator_function_declaration" | "function_signature" | "function_expression" | "function" => {
            f.exports.insert(format!("{prefix}{}", head(d, b)));
        }
        "class_declaration" | "abstract_class_declaration" | "class" => {
            let h = head(d, b);
            let h = strip_decorators(&h);
            f.exports.insert(format!("{prefix}{h}"));
            let cname = field(d, "name").map(|x| text(x, b).to_string()).unwrap_or_else(|| "default".into());
            if let Some(body) = field(d, "body") {
                for m in named(body) {
                    if let Some(sig) = js_member(m, b) {
                        f.exports.insert(format!("{prefix}class {cname}.{sig}"));
                    }
                }
            }
        }
        "interface_declaration" | "type_alias_declaration" | "enum_declaration" | "ambient_declaration" | "internal_module" | "module" => {
            f.exports.insert(format!("{prefix}{}", whole(d, b)));
        }
        "lexical_declaration" | "variable_declaration" => {
            for v in named(d).into_iter().filter(|x| x.kind() == "variable_declarator") {
                js_declaration(v, b, prefix, f);
            }
        }
        "variable_declarator" => {
            let kw = d.parent().and_then(|p| kids(p).first().map(|k| text(*k, b).to_string())).unwrap_or_else(|| "const".into());
            let name = field(d, "name").map(|x| text(x, b)).unwrap_or("");
            let ty = field(d, "type").map(|t| whole(t, b)).unwrap_or_default();
            let value = field(d, "value");
            let line = match value.map(|x| (x.kind(), x)) {
                Some(("arrow_function" | "function_expression" | "function", fv)) => format!("{prefix}{kw} {name}{ty} = {}", arrow_head(fv, b)),
                // a wrapped component or handler: memo(…), forwardRef(…), withAuth(async (req) => …)
                Some(("call_expression", c)) => match field(c, "arguments").and_then(|a| named(a).into_iter().find(|x| matches!(x.kind(), "arrow_function" | "function_expression"))) {
                    Some(inner) => format!("{prefix}{kw} {name}{ty} = {}({})", field(c, "function").map(|x| text(x, b)).unwrap_or(""), arrow_head(inner, b)),
                    None => format!("{prefix}{kw} {name}{ty}"),
                },
                _ => format!("{prefix}{kw} {name}{ty}"),
            };
            f.exports.insert(line);
            // a typed constant says its shape in its type
            if ty.is_empty() {
                for m in value.map(|v| js_shape(v, b)).unwrap_or_default() {
                    f.exports.insert(format!("{prefix}{kw} {name}.{m}"));
                }
            }
        }
        "identifier" => {
            f.exports.insert(format!("{prefix}{}", text(d, b)));
        }
        "arrow_function" => {
            f.exports.insert(format!("{prefix}{}", arrow_head(d, b)));
        }
        _ => {
            f.exports.insert(prefix.trim_end().to_string());
            for m in js_shape(d, b) {
                f.exports.insert(format!("{}.{m}", prefix.trim_end()));
            }
        }
    }
}

/// More keys than this is data (translations, a theme), not an API.
const SHAPE_KEYS: usize = 40;

/// The members a value offers, one level deep: the keys of an object literal (functions with
/// their signature), and the fields of a schema with their types (`z.object({ … })`).
fn js_shape(v: Node, b: &[u8]) -> Vec<String> {
    let mut v = v;
    let mut schema = false;
    let object = loop {
        match v.kind() {
            "object" => break v,
            "as_expression" | "satisfies_expression" | "parenthesized_expression" => match named(v).first() {
                Some(x) => v = *x,
                None => return vec![],
            },
            // z.object({…}), z.object({…}).strict(), pgTable('users', {…}), new Schema({…})
            "call_expression" | "new_expression" => {
                let Some(func) = field(v, "function").or_else(|| field(v, "constructor")) else { return vec![] };
                let name = text(func, b).rsplit('.').next().unwrap_or("");
                if matches!(name, "object" | "strictObject" | "looseObject" | "Schema") || name.ends_with("Table") {
                    schema = true;
                    match field(v, "arguments").and_then(|a| named(a).into_iter().find(|x| x.kind() == "object")) {
                        Some(x) => v = x,
                        None => return vec![],
                    }
                } else {
                    match field(func, "object").filter(|o| o.kind() == "call_expression") {
                        Some(o) => v = o,
                        None => return vec![],
                    }
                }
            }
            _ => return vec![],
        }
    };
    let keys = named(object);
    if keys.len() > SHAPE_KEYS {
        return vec![];
    }
    let mut out = Vec::new();
    for p in keys {
        match p.kind() {
            "shorthand_property_identifier" => out.push(text(p, b).to_string()),
            "method_definition" => out.push(head(p, b)),
            "pair" => {
                let key = field(p, "key").map(|k| text(k, b).trim_matches(['"', '\''])).unwrap_or("");
                match field(p, "value") {
                    Some(x) if matches!(x.kind(), "arrow_function" | "function_expression" | "function") => out.push(format!("{key} = {}", arrow_head(x, b))),
                    Some(x) if schema => out.push(format!("{key}: {}", whole(x, b))),
                    _ => out.push(key.to_string()),
                }
            }
            _ => {}
        }
    }
    out
}

fn strip_decorators(h: &str) -> String {
    // decorators are not part of the type surface
    let mut s = h;
    while s.starts_with('@') {
        match s.find(|c: char| c == ' ') {
            Some(i) if !s[..i].contains('(') || s[..i].contains(')') => s = s[i..].trim_start(),
            _ => match s.find(") ") {
                Some(i) => s = s[i + 2..].trim_start(),
                None => break,
            },
        }
    }
    s.to_string()
}

fn arrow_head(fv: Node, b: &[u8]) -> String {
    // `x => …` is `(x) => …`
    if let Some(x) = field(fv, "parameter") {
        let asynchronous = kids(fv).iter().any(|k| k.kind() == "async");
        return format!("{}({})", if asynchronous { "async " } else { "" }, text(x, b));
    }
    match field(fv, "body") {
        Some(body) => sig_until(fv, b, body.start_byte()).trim_end_matches("=>").trim().to_string(),
        None => whole(fv, b),
    }
}

/// A public member of a class: methods (signature), fields (name and type).
fn js_member(m: Node, b: &[u8]) -> Option<String> {
    let private = named(m).iter().any(|k| k.kind() == "accessibility_modifier" && matches!(text(*k, b), "private" | "protected"));
    let name = field(m, "name").map(|x| text(x, b)).unwrap_or("");
    if private || name.starts_with('#') {
        return None;
    }
    match m.kind() {
        "method_definition" | "method_signature" | "abstract_method_signature" => Some(strip_decorators(&head(m, b))),
        "public_field_definition" | "property_signature" | "field_definition" => {
            let ty = field(m, "type").map(|t| whole(t, b)).unwrap_or_default();
            let has = |k: &str| kids(m).iter().any(|x| x.kind() == k);
            let marks: String = ["static", "abstract", "readonly"].iter().filter(|k| has(k)).map(|k| format!("{k} ")).collect();
            Some(format!("{marks}{name}{}{ty}", if has("?") { "?" } else { "" }))
        }
        "index_signature" => Some(whole(m, b)),
        _ => None,
    }
}

fn js_commonjs(a: Node, b: &[u8], decls: &HashMap<String, Node>, locals: &Locals, f: &mut Facts) {
    let (Some(left), Some(right)) = (field(a, "left"), field(a, "right")) else { return };
    let l = text(left, b);
    let name = if l == "module.exports" {
        "module.exports".to_string()
    } else if let Some(x) = l.strip_prefix("exports.").or_else(|| l.strip_prefix("module.exports.")) {
        format!("exports.{x}")
    } else {
        return;
    };
    // `f` offered as `name`: its declaration's line, or the name alone when it is not made here
    let offer = |f: &mut Facts, name: String, value: &str| {
        let mut one = Facts::default();
        if js_local(value, value, "", b, decls, &mut one) {
            f.exports.extend(one.exports.into_iter().map(|l| format!("{name} = {l}")));
        } else {
            pass_on(value, name.trim_start_matches("exports.").trim_start_matches("module.exports."), locals, f);
            f.exports.insert(name);
        }
    };
    match right.kind() {
        "object" => {
            for p in named(right) {
                match p.kind() {
                    "shorthand_property_identifier" => offer(f, format!("{name}.{}", text(p, b)), text(p, b)),
                    "pair" => {
                        let key = field(p, "key").map(|k| text(k, b)).unwrap_or("");
                        match field(p, "value") {
                            Some(v) if v.kind() == "identifier" => offer(f, format!("{name}.{key}"), text(v, b)),
                            Some(v) if matches!(v.kind(), "arrow_function" | "function_expression" | "function") => {
                                f.exports.insert(format!("{name}.{key} = {}", arrow_head(v, b)));
                            }
                            _ => {
                                f.exports.insert(format!("{name}.{key}"));
                            }
                        }
                    }
                    "method_definition" => {
                        f.exports.insert(format!("{name}.{}", head(p, b)));
                    }
                    _ => {}
                }
            }
        }
        "arrow_function" | "function_expression" | "function" => {
            f.exports.insert(format!("{name} = {}", arrow_head(right, b)));
        }
        "identifier" => offer(f, name, text(right, b)),
        _ => {
            // module.exports = require('./lib')
            if let Some(i) = js_required(right, b).filter(|_| l == "module.exports").and_then(|s| f.imports.iter().position(|i| i.from == Module::Js(s.clone()))) {
                f.imports[i].passes.insert("*".into(), "*".into());
            }
            f.exports.insert(name);
        }
    }
}

// ---------------------------------------------------------------- Python

/// `MAX_USERS`: a name Python code writes for a constant others read.
fn constant(name: &str) -> bool {
    name.chars().any(|c| c.is_ascii_uppercase()) && name.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

fn py(root: Node, b: &[u8], f: &mut Facts) {
    // `__all__` names the public surface when present
    let mut all: Option<BTreeSet<String>> = None;
    // router variables with their prefixes: router = APIRouter(prefix="/users")
    let mut prefixes: BTreeMap<String, String> = BTreeMap::new();
    let mut routers: BTreeSet<&str> = BTreeSet::new();
    for n in named(root) {
        if n.kind() != "expression_statement" {
            continue;
        }
        for a in named(n).into_iter().filter(|x| x.kind() == "assignment") {
            let (Some(left), Some(right)) = (field(a, "left"), field(a, "right")) else { continue };
            let l = text(left, b);
            if l == "__all__" && matches!(right.kind(), "list" | "tuple") {
                all = Some(named(right).into_iter().filter_map(|x| string_value(x, b)).collect());
            } else if right.kind() == "call" && left.kind() == "identifier" {
                if field(right, "function").is_some_and(|f| text(f, b).ends_with("Router") || text(f, b).ends_with("Blueprint")) {
                    routers.insert(l);
                }
                let p = py_kwarg(right, b, "prefix").into_iter().chain(py_kwarg(right, b, "url_prefix")).next();
                if let Some(p) = p {
                    prefixes.insert(l.to_string(), p);
                }
            }
        }
    }
    let public = |name: &str| match &all {
        Some(a) => a.contains(name),
        None => !name.starts_with('_'),
    };
    for n in named(root) {
        let (def, decorators) = match n.kind() {
            "decorated_definition" => (field(n, "definition"), named(n).into_iter().filter(|x| x.kind() == "decorator").collect::<Vec<_>>()),
            "function_definition" | "class_definition" => (Some(n), vec![]),
            "type_alias_statement" => {
                f.exports.insert(whole(n, b));
                continue;
            }
            "expression_statement" => {
                // module constants: X: int = 1 with its type, LIMIT = 10 by name
                for a in named(n).into_iter().filter(|x| x.kind() == "assignment") {
                    let Some(l) = field(a, "left").filter(|l| l.kind() == "identifier") else { continue };
                    let name = text(l, b);
                    if !public(name) || name == "__all__" {
                        continue;
                    }
                    match field(a, "type") {
                        Some(t) => f.exports.insert(format!("{name}: {}", whole(t, b))),
                        None if constant(name) || all.is_some() => f.exports.insert(name.to_string()),
                        None => continue,
                    };
                }
                continue;
            }
            _ => continue,
        };
        let Some(def) = def else { continue };
        let name = field(def, "name").map(|x| text(x, b)).unwrap_or("");
        for d in &decorators {
            py_route(*d, def, b, &prefixes, f);
        }
        if !public(name) {
            continue;
        }
        match def.kind() {
            "function_definition" => {
                f.exports.insert(head(def, b));
            }
            "class_definition" => {
                f.exports.insert(head(def, b));
                if let Some(body) = field(def, "body") {
                    for m in named(body) {
                        let mark = if m.kind() == "decorated_definition" && named(m).iter().any(|d| d.kind() == "decorator" && text(*d, b).ends_with("abstractmethod")) { "@abstractmethod " } else { "" };
                        let Some(m) = (if m.kind() == "decorated_definition" { field(m, "definition") } else { Some(m) }) else { continue };
                        match m.kind() {
                            "function_definition" => {
                                let mn = field(m, "name").map(|x| text(x, b)).unwrap_or("");
                                if !mn.starts_with('_') || matches!(mn, "__init__" | "__call__") {
                                    f.exports.insert(format!("class {name}.{mark}{}", head(m, b)));
                                }
                            }
                            // dataclass / pydantic / TypedDict fields: the shape of a request or record
                            "expression_statement" => {
                                for a in named(m).into_iter().filter(|x| x.kind() == "assignment") {
                                    if let (Some(l), Some(t)) = (field(a, "left"), field(a, "type")) {
                                        let fname = text(l, b);
                                        if !fname.starts_with('_') {
                                            let default = if field(a, "right").is_some_and(|v| py_default(v, b)) { " = ..." } else { "" };
                                            f.exports.insert(format!("class {name}.{fname}: {}{default}", whole(t, b)));
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let mut members: Members = HashMap::new();
    let mut imported: Vec<Node> = Vec::new();
    let mut mounts: Vec<Node> = Vec::new();
    each(root, |n| match n.kind() {
        "import_from_statement" | "import_statement" => imported.push(n),
        "attribute" => {
            if let (Some(o), Some(a)) = (field(n, "object").filter(|o| matches!(o.kind(), "identifier" | "attribute")), field(n, "attribute")) {
                members.entry(text(o, b).to_string()).or_default().insert(text(a, b).to_string());
            }
        }
        "call" => {
            let Some(func) = field(n, "function").filter(|x| x.kind() == "attribute") else { return };
            let (Some(obj), Some(attr)) = (field(func, "object"), field(func, "attribute")) else { return };
            let (o, a) = (text(obj, b), text(attr, b));
            if matches!(a, "include_router" | "register_blueprint") {
                mounts.push(n);
            }
            let client = matches!(o, "requests" | "httpx" | "client" | "session" | "async_client" | "http" | "aiohttp" | "s") || o.ends_with("client") || o.ends_with("session");
            if !client {
                return;
            }
            let url = match a {
                "get" | "post" | "put" | "patch" | "delete" | "head" => arg_string(n, b, 0),
                "request" => arg_string(n, b, 1),
                _ => None,
            };
            if let Some(u) = url {
                f.api_used.push(u);
            }
        }
        _ => {}
    });
    for n in imported {
        py_import(n, b, &members, f);
    }
    for n in mounts {
        let Some(router) = field(n, "arguments").and_then(|a| named(a).into_iter().find(|x| matches!(x.kind(), "identifier" | "attribute"))) else { continue };
        let (name, member) = text(router, b).split_once('.').unwrap_or((text(router, b), ""));
        let prefix = py_kwarg(n, b, "prefix").into_iter().chain(py_kwarg(n, b, "url_prefix")).next().unwrap_or_default();
        let there = |i: &Import| i.passes.get(name).cloned().or_else(|| i.names.contains_key(name).then(|| name.to_string()));
        let import = f.imports.iter().enumerate().find_map(|(i, m)| Some((i, there(m)?)));
        if import.is_some() || routers.contains(name) {
            let (import, name) = import.map(|(i, n)| (Some(i), n)).unwrap_or((None, name.to_string()));
            f.mounts.push(Mount { prefix, import, name, member: member.to_string() });
        }
    }
}

fn py_import(n: Node, b: &[u8], members: &Members, f: &mut Facts) {
    let mut c = n.walk();
    let taken: Vec<(String, String)> = n
        .children_by_field_name("name", &mut c)
        .map(|x| {
            let name = if x.kind() == "aliased_import" { field(x, "name").unwrap_or(x) } else { x };
            (text(name, b).to_string(), field(x, "alias").map(|a| text(a, b)).unwrap_or(text(name, b)).to_string())
        })
        .collect();
    let seen = |local: &str| members.get(local).cloned().unwrap_or_default();
    if n.kind() == "import_statement" {
        for (module, local) in taken {
            let names = seen(&local).into_iter().map(|m| (m, BTreeSet::new())).collect();
            f.imports.push(Import { from: Module::Py { dots: String::new(), module, whole: true }, names, passes: BTreeMap::new() });
        }
        return;
    }
    let Some(m) = field(n, "module_name") else { return };
    let t = text(m, b);
    let dots: String = t.chars().take_while(|c| *c == '.').collect();
    let mut imp = Import::of(Module::Py { module: t[dots.len()..].to_string(), dots, whole: false }, []);
    // a name imported at the top of a module is a name others can take from it
    let top = n.parent().map(|p| p.kind() == "module" || p.parent().map(|g| matches!(g.kind(), "try_statement" | "if_statement")).unwrap_or(false)).unwrap_or(false);
    let star = named(n).iter().any(|k| k.kind() == "wildcard_import");
    for (name, local) in taken.into_iter().chain(star.then(|| ("*".to_string(), "*".to_string()))) {
        imp.names.insert(name.clone(), seen(&local));
        if top {
            imp.passes.insert(local, name);
        }
    }
    f.imports.push(imp);
}

/// Whether what a field of a record is set to lets it be left out: not `Field(...)`, nor
/// `field(repr=False)`.
fn py_default(v: Node, b: &[u8]) -> bool {
    let called = field(v, "function").map(|f| text(f, b)).unwrap_or("");
    if !matches!(called.rsplit('.').next(), Some("field" | "Field")) {
        return text(v, b) != "...";
    }
    let args = field(v, "arguments").map(named).unwrap_or_default();
    args.iter().any(|a| match a.kind() {
        "keyword_argument" => field(*a, "name").is_some_and(|n| matches!(text(n, b), "default" | "default_factory")),
        _ => text(*a, b) != "...",
    })
}

/// What a request handler returns. A local name stands for what it was set to, with the keys put
/// in later; errors (`return {…}, 404`) are left out.
fn py_answer(def: Node, b: &[u8]) -> Option<String> {
    let body = field(def, "body")?;
    let mut values: HashMap<&str, Vec<String>> = HashMap::new();
    let mut returned: Vec<Node> = Vec::new();
    let mut todo = vec![body];
    while let Some(n) = todo.pop() {
        match n.kind() {
            "function_definition" | "class_definition" | "lambda" => continue,
            "return_statement" => returned.extend(named(n).first()),
            "assignment" => {
                if let (Some(l), Some(v)) = (field(n, "left"), field(n, "right")) {
                    match l.kind() {
                        "identifier" => values.entry(text(l, b)).or_default().push(whole(v, b)),
                        "subscript" => values.entry(field(l, "value").map(|x| text(x, b)).unwrap_or("")).or_default().push(whole(l, b)),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        todo.extend(named(n).into_iter().rev());
    }
    let show = |n: Node| match values.get(text(n, b)).filter(|_| n.kind() == "identifier") {
        Some(v) => v.join(", "),
        None => whole(n, b),
    };
    let error = |n: &Node| {
        let parts = if n.kind() == "call" { field(*n, "arguments").map(named).unwrap_or_default() } else { named(*n) };
        matches!(n.kind(), "call" | "expression_list" | "tuple") && parts.iter().any(|x| error_status(if x.kind() == "keyword_argument" { field(*x, "value").unwrap_or(*x) } else { *x }, b))
    };
    let answer = |n: &Node| match n.kind() {
        "none" => String::new(),
        // 200, orders
        "expression_list" | "tuple" => named(*n).into_iter().map(show).collect::<Vec<_>>().join(", "),
        // jsonify(orders), JSONResponse(orders)
        "call" => match field(*n, "arguments").map(named).unwrap_or_default().as_slice() {
            [one] if one.kind() == "identifier" => format!("{}({})", field(*n, "function").map(|f| text(f, b)).unwrap_or(""), show(*one)),
            _ => show(*n),
        },
        _ => show(*n),
    };
    one_answer(returned.iter().filter(|n| !error(n)).map(answer).collect())
}

fn py_route(d: Node, def: Node, b: &[u8], prefixes: &BTreeMap<String, String>, f: &mut Facts) {
    let Some(call) = named(d).into_iter().find(|x| x.kind() == "call") else { return };
    let Some(func) = field(call, "function").filter(|x| x.kind() == "attribute") else { return };
    let (Some(obj), Some(attr)) = (field(func, "object"), field(func, "attribute")) else { return };
    let method = text(attr, b).to_ascii_lowercase();
    let Some(path) = arg_string(call, b, 0) else { return };
    if !path.starts_with('/') && !path.is_empty() && !prefixes.contains_key(text(obj, b)) {
        return;
    }
    let full = join_route(prefixes.get(text(obj, b)).map(|s| s.as_str()).unwrap_or(""), &path);
    let full = if full.starts_with('/') { full } else { format!("/{full}") };
    let methods = match method.as_str() {
        "get" | "post" | "put" | "patch" | "delete" | "head" | "options" => vec![method.to_uppercase()],
        "websocket" => vec!["WS".into()],
        "route" | "api_route" => match py_kwarg(call, b, "methods") {
            m if m.is_empty() => vec!["GET".into()],
            m => m.iter().map(|m| m.to_uppercase()).collect(),
        },
        _ => return,
    };
    let answer = py_answer(def, b);
    for m in methods {
        f.answers.extend(answer.clone().map(|a| (m.clone(), full.clone(), a)));
        f.routes.push((m, full.clone()));
    }
}

// ---------------------------------------------------------------- Rust

fn rs_vis(n: Node, b: &[u8]) -> Option<String> {
    named(n).into_iter().find(|k| k.kind() == "visibility_modifier").map(|k| text(k, b).to_string())
}

/// The paths of every `use` (each leaf of the tree) and what names stand for in this file.
/// `depth`: how many inline modules it is in, where that many `super::` lead back to the file.
fn rs_uses(container: Node, b: &[u8], depth: usize, f: &mut Facts) {
    for n in named(container) {
        match n.kind() {
            "mod_item" => match (field(n, "body"), field(n, "name")) {
                (Some(body), _) => {
                    f.inline_mods.push((n.start_byte(), n.end_byte()));
                    rs_uses(body, b, depth + 1, f);
                }
                (None, Some(name)) if depth == 0 => {
                    f.local.insert(text(name, b).to_string(), vec!["self".into(), text(name, b).to_string()]);
                }
                _ => {}
            },
            "use_declaration" => {
                let mut leaves = Vec::new();
                if let Some(tree) = field(n, "argument") {
                    rs_use_tree(tree, b, &[], &mut leaves);
                }
                let public = rs_vis(n, b).is_some();
                for (path, name) in leaves {
                    let Some(path) = rs_outside(&path, depth) else { continue };
                    let last = path.last().cloned().unwrap_or_default();
                    let mut imp = Import::of(Module::Rs(path.clone()), []);
                    if public && depth == 0 {
                        imp = imp.passing(&name, &last);
                    }
                    if name != "*" {
                        f.local.entry(name).or_insert(path);
                    }
                    f.imports.push(imp);
                }
            }
            // `use` inside a function
            _ if n.named_child_count() > 0 && matches!(n.kind(), "function_item" | "impl_item" | "trait_item" | "block" | "declaration_list") => {
                if let Some(body) = field(n, "body") {
                    rs_uses(body, b, depth, f);
                }
            }
            _ => {}
        }
    }
}

/// A path written `depth` inline modules deep, as the file itself would write it; None when it
/// stays inside the file.
pub fn rs_outside(path: &[String], depth: usize) -> Option<Vec<String>> {
    let supers = path.iter().take_while(|s| *s == "super").count();
    match supers {
        0 if depth > 0 && path.first().map(|s| s == "self").unwrap_or(false) => None,
        0 => Some(path.to_vec()),
        _ if supers < depth => None,
        // that many `super`s are the file itself
        _ if supers == depth => Some(std::iter::once("self".to_string()).chain(path[supers..].iter().cloned()).collect()),
        _ => Some(path[depth..].to_vec()),
    }
}

/// `crate::{a::{b as c}, d::*}` → ([crate, a, b], c), ([crate, d, *], *).
fn rs_use_tree(n: Node, b: &[u8], before: &[String], out: &mut Vec<(Vec<String>, String)>) {
    let join = |n: Node| -> Vec<String> { before.iter().cloned().chain(text(n, b).split("::").map(|s| s.trim().to_string()).filter(|s| !s.is_empty())).collect() };
    let mut leaf = |mut path: Vec<String>, name: Option<String>| {
        // use a::b::{self}
        if path.len() > 1 && path.last().map(|l| l == "self").unwrap_or(false) {
            path.pop();
        }
        let name = name.or_else(|| path.last().cloned()).unwrap_or_default();
        out.push((path, name));
    };
    match n.kind() {
        "use_list" => named(n).into_iter().for_each(|x| rs_use_tree(x, b, before, out)),
        "scoped_use_list" => {
            let path = field(n, "path").map(join).unwrap_or(before.to_vec());
            if let Some(list) = field(n, "list") {
                rs_use_tree(list, b, &path, out);
            }
        }
        "use_as_clause" => leaf(field(n, "path").map(join).unwrap_or_default(), field(n, "alias").map(|a| text(a, b).to_string())),
        "use_wildcard" => {
            let mut path = named(n).first().map(|x| join(*x)).unwrap_or(before.to_vec());
            path.push("*".into());
            leaf(path, Some("*".into()));
        }
        k if is_comment(k) => {}
        _ => leaf(join(n), None),
    }
}

/// Items visible outside their module (`pub`, `pub(crate)`, `pub(super)`): within a crate the
/// latter are just as much a contract between the files that use them.
fn rs_items(container: Node, b: &[u8], path: &str, f: &mut Facts) {
    for n in named(container) {
        let vis = rs_vis(n, b);
        match n.kind() {
            "function_item" | "function_signature_item" if vis.is_some() => {
                f.exports.insert(format!("{path}{}", head(n, b)));
            }
            "struct_item" | "union_item" if vis.is_some() => {
                let name = field(n, "name").map(|x| text(x, b)).unwrap_or("");
                match field(n, "body") {
                    Some(body) if body.kind() == "field_declaration_list" => {
                        // who cannot see all of its fields cannot build one
                        let private = named(body).into_iter().any(|x| x.kind() == "field_declaration" && rs_vis(x, b).is_none());
                        f.exports.insert(format!("{path}{}{}", sig_until(n, b, body.start_byte()), if private { " { .. }" } else { "" }));
                        for fd in named(body).into_iter().filter(|x| x.kind() == "field_declaration") {
                            if rs_vis(fd, b).is_some() {
                                let fname = field(fd, "name").map(|x| text(x, b)).unwrap_or("");
                                let ty = field(fd, "type").map(|x| whole(x, b)).unwrap_or_default();
                                f.exports.insert(format!("{path}struct {name}.{fname}: {ty}"));
                            }
                        }
                    }
                    _ => {
                        f.exports.insert(format!("{path}{}", whole(n, b)));
                    }
                }
            }
            "enum_item" | "type_item" | "const_item" | "static_item" if vis.is_some() => {
                // a const's value is not its contract
                let line = match (n.kind(), field(n, "value")) {
                    ("const_item" | "static_item", Some(v)) => sig_until(n, b, v.start_byte()).trim_end_matches('=').trim().to_string(),
                    _ => whole(n, b),
                };
                f.exports.insert(format!("{path}{line}"));
            }
            "trait_item" if vis.is_some() => {
                f.exports.insert(format!("{path}{}", head(n, b)));
                let tname = field(n, "name").map(|x| text(x, b)).unwrap_or("");
                if let Some(body) = field(n, "body") {
                    for m in named(body) {
                        if matches!(m.kind(), "function_item" | "function_signature_item" | "associated_type" | "const_item") {
                            // a function with a body need not be implemented
                            f.exports.insert(format!("{path}trait {tname}: {}{}", head(m, b), if field(m, "body").is_some() { " { .. }" } else { "" }));
                        }
                    }
                }
            }
            "impl_item" => {
                let ty = field(n, "type").map(|x| whole(x, b)).unwrap_or_default();
                match field(n, "trait") {
                    // which traits a type implements is part of what callers may rely on
                    Some(t) => {
                        f.exports.insert(format!("{path}impl {} for {ty}", whole(t, b)));
                    }
                    None => {
                        if let Some(body) = field(n, "body") {
                            for m in named(body) {
                                if m.kind() == "function_item" && rs_vis(m, b).is_some() {
                                    f.exports.insert(format!("{path}impl {ty}: {}", head(m, b)));
                                }
                            }
                        }
                    }
                }
            }
            "mod_item" if vis.is_some() => {
                if let (Some(body), Some(name)) = (field(n, "body"), field(n, "name")) {
                    rs_items(body, b, &format!("{path}{}::", text(name, b)), f);
                }
            }
            "use_declaration" if vis.as_deref() == Some("pub") => {
                f.exports.insert(format!("{path}{}", whole(n, b)));
            }
            "macro_definition" => {
                // #[macro_export] makes a macro_rules! public
                let exported = n.prev_named_sibling().map(|p| p.kind() == "attribute_item" && text(p, b).contains("macro_export")).unwrap_or(false);
                if exported {
                    f.exports.insert(format!("{path}macro {}!", field(n, "name").map(|x| text(x, b)).unwrap_or("")));
                }
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------- Go

fn exported(name: &str) -> bool {
    name.chars().next().map(|c| c.is_uppercase()).unwrap_or(false)
}

fn go(root: Node, b: &[u8], f: &mut Facts) {
    for n in named(root) {
        match n.kind() {
            "function_declaration" => {
                if field(n, "name").map(|x| exported(text(x, b))).unwrap_or(false) {
                    f.exports.insert(head(n, b));
                }
            }
            "method_declaration" => {
                let name_ok = field(n, "name").map(|x| exported(text(x, b))).unwrap_or(false);
                // methods of unexported types are reachable only through interfaces: keep them too
                if name_ok {
                    f.exports.insert(head(n, b));
                }
            }
            "type_declaration" => {
                for spec in named(n).into_iter().filter(|x| matches!(x.kind(), "type_spec" | "type_alias")) {
                    let name = field(spec, "name").map(|x| text(x, b)).unwrap_or("");
                    if !exported(name) {
                        continue;
                    }
                    match field(spec, "type") {
                        Some(t) if t.kind() == "struct_type" => {
                            f.exports.insert(format!("type {name} struct"));
                            let list = named(t).into_iter().find(|x| x.kind() == "field_declaration_list");
                            for fd in list.map(named).unwrap_or_default().into_iter().filter(|x| x.kind() == "field_declaration") {
                                let ty = field(fd, "type").map(|x| whole(x, b)).unwrap_or_default();
                                let tag = field(fd, "tag").map(|x| format!(" {}", text(x, b))).unwrap_or_default();
                                let mut c = fd.walk();
                                let names: Vec<String> = fd.children_by_field_name("name", &mut c).map(|x| text(x, b).to_string()).collect();
                                if names.is_empty() {
                                    // embedded field
                                    f.exports.insert(format!("type {name} struct.{ty}"));
                                }
                                for fname in names.into_iter().filter(|x| exported(x)) {
                                    f.exports.insert(format!("type {name} struct.{fname} {ty}{tag}"));
                                }
                            }
                        }
                        _ => {
                            f.exports.insert(format!("type {}", whole(spec, b)));
                        }
                    }
                }
            }
            "const_declaration" | "var_declaration" => {
                let kw = if n.kind() == "const_declaration" { "const" } else { "var" };
                let mut specs = Vec::new();
                each(n, |x| {
                    if matches!(x.kind(), "const_spec" | "var_spec") {
                        specs.push(x);
                    }
                });
                for spec in specs {
                    let ty = field(spec, "type").map(|x| format!(" {}", whole(x, b))).unwrap_or_default();
                    let mut c = spec.walk();
                    for name in spec.children_by_field_name("name", &mut c) {
                        if exported(text(name, b)) {
                            f.exports.insert(format!("{kw} {}{ty}", text(name, b)));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    go_imports(root, b, f);
    each(root, |n| {
        if n.kind() != "call_expression" {
            return;
        }
        let Some(func) = field(n, "function") else { return };
        let (obj, name) = match func.kind() {
            "selector_expression" => (field(func, "operand").map(|x| text(x, b)).unwrap_or(""), field(func, "field").map(|x| text(x, b)).unwrap_or("")),
            _ => return,
        };
        let client = obj == "http" || obj.to_ascii_lowercase().ends_with("client");
        match name {
            "Get" | "Post" | "Head" | "PostForm" if client => {
                if let Some(u) = arg_string(n, b, 0) {
                    f.api_used.push(u);
                }
            }
            "NewRequest" | "NewRequestWithContext" if obj == "http" => {
                let idx = if name == "NewRequest" { 1 } else { 2 };
                if let Some(u) = arg_string(n, b, idx) {
                    f.api_used.push(u);
                }
            }
            "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "Get" | "Post" | "Put" | "Patch" | "Delete" | "HandleFunc" | "Handle" | "Any" | "Group" => {
                let Some(p) = arg_string(n, b, 0) else { return };
                if name == "Group" {
                    return;
                }
                // Go 1.22 patterns: "POST /users/{id}"
                let (m, p) = match p.split_once(' ') {
                    Some((m, rest)) if m.chars().all(|c| c.is_ascii_uppercase()) && rest.starts_with('/') => (m.to_string(), rest.to_string()),
                    _ => (if matches!(name, "HandleFunc" | "Handle" | "Any") { "ANY".to_string() } else { name.to_ascii_uppercase() }, p),
                };
                if p.starts_with('/') {
                    f.routes.push((m, p));
                }
            }
            _ => {}
        }
    });
}

/// The packages a Go file imports, with the names it takes from each, and its own package, whose
/// other files it uses without an import.
fn go_imports(root: Node, b: &[u8], f: &mut Facts) {
    let mut members: Members = HashMap::new();
    let mut own: BTreeSet<&str> = BTreeSet::new();
    let mut specs = Vec::new();
    each(root, |n| match n.kind() {
        "import_spec" => specs.push(n),
        "selector_expression" | "qualified_type" => {
            let (o, m) = (field(n, "operand").or(field(n, "package")), field(n, "field").or(field(n, "name")));
            if let (Some(o), Some(m)) = (o, m) {
                members.entry(text(o, b).to_string()).or_default().insert(text(m, b).to_string());
            }
        }
        "identifier" | "type_identifier" if exported(text(n, b)) && n.parent().is_none_or(|p| p.kind() != "qualified_type") => {
            own.insert(text(n, b));
        }
        _ => {}
    });
    for s in specs {
        let Some(path) = field(s, "path").and_then(|p| string_value(p, b)) else { continue };
        let version = |p: &&str| p.strip_prefix('v').is_some_and(|v| v.parse::<u32>().is_ok());
        let local = field(s, "name").map(|n| text(n, b)).or(path.rsplit('/').find(|p| !version(p))).unwrap_or("");
        // (a package may have another name than its folder)
        let any = || BTreeSet::from(["*".to_string()]);
        let names = if local == "_" { BTreeSet::new() } else { members.get(local).cloned().unwrap_or_else(any) };
        f.imports.push(Import::of(Module::Go(path.clone()), names.iter().map(|n| n.as_str())));
    }
    let here: BTreeSet<&str> = f.exports.iter().filter_map(|l| crate::analyze::exported_name(l)).collect();
    let own = Import::of(Module::Go(String::new()), own.into_iter().filter(|n| !here.contains(n)));
    f.imports.push(own);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ex(ext: &str, src: &str) -> Vec<String> {
        facts(ext, src).unwrap().exports.into_iter().collect()
    }

    #[test]
    fn ts_surface_is_exact() {
        let src = r#"
// export function commented(): void {}
const s = "export function inString() {}";
export interface LoginRequest {
  email: string; // who
  /** tenant */ tenantId?: string;
}
export async function login(
  req: LoginRequest,
  opts = { retry: 2 },
): Promise<Token> {
  return api.post('/api/auth/login', req);
}
export const logout = async (id: string): Promise<void> => { await fetch(`${BASE}/api/auth/logout/${id}`) };
export const VERSION = 3;
export class Session extends Base {
  private secret = 1;
  #hidden = 2;
  readonly user: User;
  refresh(token: string): Promise<void> { return x; }
}
export { helper as h, other } from './util';
export * from './types';
export default function Page({ id }: Props) { return null }
"#;
        let f = facts("tsx", src).unwrap();
        let e: Vec<&str> = f.exports.iter().map(|s| s.as_str()).collect();
        assert!(e.contains(&"export interface LoginRequest { email: string; tenantId?: string }"), "{e:#?}");
        assert!(e.contains(&"export async function login(req: LoginRequest, opts = { retry: 2 }): Promise<Token>"), "{e:#?}");
        assert!(e.contains(&"export const logout = async (id: string): Promise<void>"), "{e:#?}");
        assert!(e.contains(&"export const VERSION"), "{e:#?}");
        assert!(e.contains(&"export class Session extends Base"), "{e:#?}");
        assert!(e.contains(&"export class Session.readonly user: User"), "{e:#?}");
        assert!(e.contains(&"export class Session.refresh(token: string): Promise<void>"), "{e:#?}");
        assert!(e.contains(&"export h (= helper)") && e.contains(&"export other"), "{e:#?}");
        assert!(e.contains(&"export * from ./types"), "{e:#?}");
        assert!(e.contains(&"export default function Page({ id }: Props)"), "{e:#?}");
        assert!(!e.iter().any(|x| x.contains("commented") || x.contains("inString") || x.contains("secret") || x.contains("hidden")), "{e:#?}");
        let from = |s: &str| f.imports.iter().find(|i| i.from == Module::Js(s.into())).unwrap();
        assert_eq!(from("./util").passes, [("h", "helper"), ("other", "other")].map(|(a, b)| (a.to_string(), b.to_string())).into());
        assert_eq!(from("./types").passes, [("*".to_string(), "*".to_string())].into());
        assert!(f.api_used.contains(&"/api/auth/login".to_string()) && f.api_used.iter().any(|u| u.contains("/api/auth/logout/")), "{:?}", f.api_used);
    }

    #[test]
    fn a_name_exported_apart_from_its_declaration_keeps_its_signature() {
        assert_eq!(ex("ts", "function load(id: string): User { return x }\nexport { load };"), ["export function load(id: string): User"]);
        assert_eq!(ex("ts", "const load = (id: string) => 1;\nexport { load as get };"), ["export get (= const load = (id: string))"]);
        assert_eq!(ex("ts", "function load(id: string): User { return x }\nexport default load;"), ["export default function load(id: string): User"]);
        assert_eq!(ex("ts", "export const users = { load(id: string) { return 1 }, find: (q: Query) => 2, max: 10 };"), ["export const users", "export const users.find = (q: Query)", "export const users.load(id: string)", "export const users.max"]);
        assert_eq!(ex("ts", "export const User = z.object({ id: z.string(), name: z.string().optional() }).strict();"), ["export const User", "export const User.id: z.string()", "export const User.name: z.string().optional()"]);
        assert_eq!(ex("js", "function load(id) {}\nmodule.exports = { load, get: load, max: 1, find: (q) => q };"), ["module.exports.find = (q)", "module.exports.get = function load(id)", "module.exports.load = function load(id)", "module.exports.max"]);
        assert_eq!(ex("py", "LIMIT = 10\n_HIDDEN = 1\nlogger = get()\nT: int = 1\n"), ["LIMIT", "T: int"]);
        // a table of data is not an API
        let words: String = (0..50).map(|i| format!("k{i}: '{i}', ")).collect();
        assert_eq!(ex("ts", &format!("export const en = {{ {words} }};")), ["export const en"]);
    }

    #[test]
    fn formatting_alone_never_changes_a_contract() {
        let a = ex("ts", "export function f(a: number, b: string): void {\n}\n");
        let b = ex("ts", "export function f(\n  a: number,\n  b: string,\n): void { return }\n");
        let c = ex("ts", "/** docs */\nexport function f(a: number, /* the name */ b: string): void {}\n");
        assert_eq!(a, b);
        assert_eq!(a, c);
    }

    #[test]
    fn js_routes_and_clients() {
        let src = r#"
router.post('/api/auth/login', handler);
app.get(`/api/users/:id`, h);
router.route('/api/items').get(list);
const r = await axios.get('/api/users/' + id);
const m = new Map(); m.get('/not/a/route');
@Controller('orders')
export class OrdersController {
  @Get(':id') find() {}
  @Post() create(@Body() dto: CreateOrder) {}
}
const x = require('./lib/db');
"#;
        let f = facts("ts", src).unwrap();
        let routes: Vec<String> = f.routes.iter().map(|(m, p)| format!("{m} {p}")).collect();
        assert!(routes.contains(&"POST /api/auth/login".into()), "{routes:?}");
        assert!(routes.contains(&"GET /api/users/:id".into()), "{routes:?}");
        assert!(routes.contains(&"GET /api/items".into()), "{routes:?}");
        assert!(routes.contains(&"GET /orders/:id".into()) && routes.contains(&"POST /orders".into()), "{routes:?}");
        assert!(f.api_used.contains(&"/api/users/${}".to_string()), "{:?}", f.api_used);
        assert!(f.imports.iter().any(|i| i.from == Module::Js("./lib/db".into())));
    }

    #[test]
    fn what_a_route_answers() {
        let answers = |ext: &str, src: &str| facts(ext, src).unwrap().answers.into_iter().map(|(m, p, a)| format!("{m} {p}: {a}")).collect::<Vec<_>>();
        let flask = "@app.route('/api/orders')\ndef orders():\n    if bad:\n        return {'error': 'no'}, 404\n    out = {'items': []}\n    out['count'] = 1\n    def inner():\n        return 7\n    return jsonify(out)\n";
        assert_eq!(answers("py", flask), ["GET /api/orders: jsonify({\"items\": []}, out[\"count\"])"]);
        assert_eq!(answers("py", "@app.get('/x')\ndef x(q):\n    return 200, [one(o) for o in all(q)]\n"), ["GET /x: 200, [one(o) for o in all(q)]"]);
        let express = "app.get('/api/orders', auth, async (req, res) => {\n  if (!req.user) return res.status(401).json({ error: 'no' });\n  const orders = await store.list();\n  res.json({ items: orders });\n});\nrouter.post('/login', login);\nasync function login(req, res) { const user = find(); res.status(201).send(user); }\n";
        assert_eq!(answers("ts", express), ["GET /api/orders: { items: orders }", "POST /login: find()"]);
        assert_eq!(answers("ts", "app.get('/a', (c) => c.json(rows));\nfastify.get('/b', async () => ({ ok: true }));\nfastify.get('/c', async () => { rows.map((r) => { return r.id }); return { n: 1 } });"), ["GET /a: rows", "GET /b: { ok: true }", "GET /c: { n: 1 }"]);
        assert_eq!(answers("ts", "@Controller('orders')\nexport class O {\n  @Get(':id') find() { return { id: 1 } }\n}"), ["GET /orders/:id: { id: 1 }"]);
        assert_eq!(answers("ts", "export async function GET(req) { return NextResponse.json({ ok: 1 }) }"), ["GET : { ok: 1 }"]);
        assert_eq!(answers("ts", "app.get('/x', imported);"), Vec::<String>::new());
    }

    #[test]
    fn python_surface_routes_and_imports() {
        let src = r#"
from fastapi import APIRouter
from ..models import User, Token as T
import app.db
router = APIRouter(prefix="/auth")
__all__ = ["login", "LoginRequest"]

class LoginRequest(BaseModel):
    email: str
    tenant_id: str | None = None
    _secret: str = ""

@router.post("/login")
async def login(req: LoginRequest,
                db = Depends(get_db)) -> Token:
    r = httpx.get(f"{BASE}/api/users/{req.email}")
    return r

def helper(): pass

@app.route('/legacy', methods=['GET', 'POST'])
def legacy(): pass
"#;
        let f = facts("py", src).unwrap();
        let e: Vec<&str> = f.exports.iter().map(|s| s.as_str()).collect();
        assert!(e.contains(&"async def login(req: LoginRequest, db = Depends(get_db)) -> Token"), "{e:#?}");
        assert!(e.contains(&"class LoginRequest(BaseModel)") && e.contains(&"class LoginRequest.tenant_id: str | None = ..."), "{e:#?}");
        assert!(!e.iter().any(|x| x.contains("helper") || x.contains("_secret") || x.contains("legacy")), "{e:#?}");
        let routes: Vec<String> = f.routes.iter().map(|(m, p)| format!("{m} {p}")).collect();
        assert!(routes.contains(&"POST /auth/login".into()), "{routes:?}");
        assert!(routes.contains(&"GET /legacy".into()) && routes.contains(&"POST /legacy".into()), "{routes:?}");
        let models = f.imports.iter().find(|i| i.from == Module::Py { dots: "..".into(), module: "models".into(), whole: false }).unwrap();
        assert!(models.names.keys().eq(["Token", "User"]), "{:?}", f.imports);
        assert!(f.imports.iter().any(|i| i.from == Module::Py { dots: "".into(), module: "app.db".into(), whole: true }));
        assert!(f.api_used.iter().any(|u| u.contains("/api/users/")), "{:?}", f.api_used);
    }

    #[test]
    fn rust_surface_includes_impl_methods_and_pub_fields() {
        let src = r#"
/// docs
pub fn open(path: &Path,
            cfg: &Cfg) -> Result<Engine> { todo!() }
fn private() {}
pub struct Claim { pub id: String, secret: u8 }
pub(crate) enum Mode { A, B }
impl Engine {
    pub fn commit(&self, x: u32) -> u32 { x }
    fn inner(&self) {}
}
impl Drop for Engine { fn drop(&mut self) {} }
pub const LIMIT: usize = 5;
// pub fn commented() {}
"#;
        let e = ex("rs", src);
        let e: Vec<&str> = e.iter().map(|s| s.as_str()).collect();
        assert!(e.contains(&"pub fn open(path: &Path, cfg: &Cfg) -> Result<Engine>"), "{e:#?}");
        assert!(e.contains(&"pub struct Claim { .. }") && e.contains(&"struct Claim.id: String"), "{e:#?}");
        assert!(e.contains(&"pub(crate) enum Mode { A, B }"), "{e:#?}");
        assert!(e.contains(&"impl Engine: pub fn commit(&self, x: u32) -> u32"), "{e:#?}");
        assert!(e.contains(&"impl Drop for Engine"), "{e:#?}");
        assert!(e.contains(&"pub const LIMIT: usize"), "{e:#?}");
        assert!(!e.iter().any(|x| x.contains("private") || x.contains("secret") || x.contains("inner") || x.contains("commented")), "{e:#?}");
    }

    #[test]
    fn go_surface_and_routes() {
        let src = r#"
package auth
import "net/http"
type LoginRequest struct {
	Email string `json:"email"`
	tenant string
}
func Login(w http.ResponseWriter,
	r *http.Request) error { return nil }
func helper() {}
func (s *Server) Serve() {}
const Version = "1"
func routes(mux *http.ServeMux, r *gin.Engine) {
	mux.HandleFunc("POST /api/login", Login)
	r.GET("/api/users/:id", h)
	resp, _ := http.Get("https://x.com/api/health")
}
"#;
        let f = facts("go", src).unwrap();
        let e: Vec<&str> = f.exports.iter().map(|s| s.as_str()).collect();
        assert!(e.contains(&"func Login(w http.ResponseWriter, r *http.Request) error"), "{e:#?}");
        assert!(e.contains(&"type LoginRequest struct.Email string `json:\"email\"`"), "{e:#?}");
        assert!(e.contains(&"func (s *Server) Serve()"), "{e:#?}");
        assert!(e.contains(&"const Version"), "{e:#?}");
        assert!(!e.iter().any(|x| x.contains("helper") || x.contains("tenant")), "{e:#?}");
        let routes: Vec<String> = f.routes.iter().map(|(m, p)| format!("{m} {p}")).collect();
        assert!(routes.contains(&"POST /api/login".into()) && routes.contains(&"GET /api/users/:id".into()), "{routes:?}");
        assert!(f.api_used.contains(&"https://x.com/api/health".to_string()));
    }

    #[test]
    fn vue_script_blocks() {
        let src = "<template><div>{{ x }}</div></template>\n<script setup lang=\"ts\">\nimport { api } from './api'\nexport function useX(a: number): string { return '' }\n</script>\n";
        let f = facts("vue", src).unwrap();
        assert!(f.exports.contains("export function useX(a: number): string"), "{:?}", f.exports);
        assert!(f.imports.iter().any(|i| i.from == Module::Js("./api".into())));
    }
}
