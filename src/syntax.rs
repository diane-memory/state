//! Contracts from syntax trees (tree-sitter): what a file offers other code (its export surface),
//! what it imports, the HTTP routes it serves and the ones it calls. Exact where the regular
//! expressions it replaces guessed: comments and strings never count, multi-line signatures,
//! class and impl members, re-exports, `__all__`, router prefixes and decorators are understood.
//!
//! Each entry of the export surface is one normalised line (`export function login(req:
//! LoginRequest): Promise<Token>`, `class User.email: str`): the contract hash covers the set,
//! and a change lists the lines that went away and the ones that came.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use tree_sitter::{Language, Node, Parser, Tree};

pub mod functions;
mod go;
mod js;
pub mod parts;
mod python;
mod rust;

pub use js::base_url;
pub use rust::rs_outside;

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
    /// (raw path, the types its handler names); the path is empty as in `answers`
    pub speaks: Vec<(String, Speaks)>,
    /// raw URLs or paths this file calls
    pub api_used: Vec<String>,
    /// the method of each of them, empty where the code does not say
    pub api_method: Vec<String>,
    /// the same through a client made in another file: (index in `imports`, its name there, method, path)
    pub api_through: Vec<(usize, String, String, String)>,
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
    pub functions: functions::Functions,
}

/// The types a route's handler names: of what it takes from a request, and of what it sends back.
/// A type it names for anything else is no business of the callers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Speaks {
    pub takes: BTreeSet<String>,
    pub gives: BTreeSet<String>,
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

impl Facts {
    /// The code calls `url`, if that can be told, with this method.
    fn called(&mut self, method: &str, url: Option<String>) {
        self.api_method.extend(url.iter().map(|_| method.to_uppercase()));
        self.api_used.extend(url);
    }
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

#[derive(Clone, Copy, Debug, PartialEq)]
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

/// The grammar for a file's extension, and the text it reads: of a single-file component the
/// `<script>` blocks, at their own offsets. None: a language without a grammar here.
fn reads_as(ext: &str, src: &str) -> Option<(Lang, String)> {
    Some(match ext {
        "ts" | "mts" | "cts" => (Lang::Ts, src.to_string()),
        "tsx" | "js" | "jsx" | "mjs" | "cjs" => (Lang::Tsx, src.to_string()),
        "vue" | "svelte" => (Lang::Tsx, js::script_blocks(src)),
        "py" | "pyi" => (Lang::Py, src.to_string()),
        "rs" => (Lang::Rs, src.to_string()),
        "go" => (Lang::Go, src.to_string()),
        _ => return None,
    })
}

/// None: a language without a grammar here (the caller falls back to its own scan).
pub fn facts(ext: &str, src: &str) -> Option<Facts> {
    let (lang, code) = reads_as(ext, src)?;
    let tree = parse(lang, &code)?;
    let mut f = facts_of(tree.root_node(), code.as_bytes(), lang, ext);
    // (a stub has no bodies)
    if ext == "pyi" {
        f.functions = Default::default();
    }
    Some(f)
}

/// Top-level definitions in `src` whose duplication in the same file is an error:
/// `(namespace, name) -> count`, keeping distinct type (`'t'`) and value (`'v'`) namespaces in
/// Rust and TypeScript (where `struct Foo { .. }` + `fn Foo` or `const Schema` + `type Schema` coexist;
/// a unit or tuple struct, a class and an enum are in both), and skipping `#[cfg(...)]`-gated items,
/// TS interfaces (which merge legally), and Go `init`.
pub fn top_level_defs(ext: &str, src: &str) -> BTreeMap<(char, String), usize> {
    let Some((lang, code)) = reads_as(ext, src) else { return BTreeMap::new() };
    if matches!(lang, Lang::Py) {
        return BTreeMap::new();
    }
    let Some(tree) = parse(lang, &code) else { return BTreeMap::new() };
    let root = tree.root_node();
    if root.has_error() {
        return BTreeMap::new();
    }
    let b = code.as_bytes();
    let mut out = BTreeMap::new();
    let mut bump = |ns: char, name: &str| {
        if !name.is_empty() && name != "_" {
            *out.entry((ns, name.to_string())).or_insert(0) += 1;
        }
    };
    match lang {
        Lang::Rs => {
            let mut gated = false;
            for n in named(root) {
                if n.kind() == "attribute_item" {
                    let t = text(n, b);
                    if t.contains("cfg(") || t.contains("cfg_attr(") {
                        gated = true;
                    }
                    continue;
                }
                if is_comment(n.kind()) {
                    continue;
                }
                if std::mem::take(&mut gated) {
                    continue;
                }
                let ns = match n.kind() {
                    "function_item" | "const_item" | "static_item" => Some('v'),
                    "struct_item" | "enum_item" | "trait_item" | "type_item" | "union_item" | "mod_item" => Some('t'),
                    _ => None,
                };
                if let (Some(ns), Some(id)) = (ns, field(n, "name")) {
                    bump(ns, text(id, b));
                    // (`struct Foo;` and `struct Foo(u8);` are values, too)
                    if n.kind() == "struct_item" && field(n, "body").is_none_or(|x| x.kind() == "ordered_field_declaration_list") {
                        bump('v', text(id, b));
                    }
                }
            }
        }
        Lang::Go => {
            for n in named(root) {
                match n.kind() {
                    "function_declaration" => {
                        if let Some(id) = field(n, "name") {
                            let name = text(id, b);
                            if name != "init" {
                                bump('v', name);
                            }
                        }
                    }
                    "type_declaration" => {
                        for spec in named(n) {
                            if matches!(spec.kind(), "type_spec" | "type_alias") {
                                if let Some(id) = field(spec, "name") {
                                    bump('v', text(id, b));
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        Lang::Ts | Lang::Tsx => {
            for n in named(root) {
                let item = if n.kind() == "export_statement" { field(n, "declaration").unwrap_or(n) } else { n };
                match item.kind() {
                    "function_declaration" | "generator_function_declaration" | "class_declaration" | "enum_declaration" => {
                        if let Some(id) = field(item, "name") {
                            bump('v', text(id, b));
                            if matches!(item.kind(), "class_declaration" | "enum_declaration") {
                                bump('t', text(id, b));
                            }
                        }
                    }
                    "type_alias_declaration" => {
                        if let Some(id) = field(item, "name") {
                            bump('t', text(id, b));
                        }
                    }
                    "lexical_declaration" => {
                        for decl in named(item) {
                            if decl.kind() == "variable_declarator" {
                                if let Some(id) = field(decl, "name").filter(|x| x.kind() == "identifier") {
                                    bump('v', text(id, b));
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        Lang::Py => {}
    }
    out
}

fn facts_of(root: Node, b: &[u8], lang: Lang, ext: &str) -> Facts {
    let mut f = Facts { broken: root.has_error(), ..Default::default() };
    match lang {
        Lang::Ts | Lang::Tsx => js::read(root, b, ext == "vue", &mut f),
        Lang::Py => python::read(root, b, &mut f),
        Lang::Rs => rust::read(root, b, &mut f),
        Lang::Go => go::read(root, b, &mut f),
    }
    f.functions = functions::read(root, b, lang);
    f
}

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
    sig_without(n, b, end, &|_| false)
}

/// The same without the parts that `drop` picks.
fn sig_without(n: Node, b: &[u8], end: usize, drop: &dyn Fn(Node) -> bool) -> String {
    let (start, end) = (n.start_byte(), end.min(n.end_byte()).max(n.start_byte()));
    let mut cuts: Vec<(usize, usize, &str)> = Vec::new();
    let mut stack = vec![n];
    while let Some(x) = stack.pop() {
        if x.start_byte() >= end || x.end_byte() <= start {
            continue;
        }
        if is_comment(x.kind()) || drop(x) {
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

/// The source with the given node kinds replaced by spaces (newlines kept).
fn blank(root: Node, b: &[u8], kinds: &[&str]) -> String {
    let of = root.language();
    let kinds: Vec<u16> = (0..of.node_kind_count() as u16).filter(|id| of.node_kind_for_id(*id).is_some_and(|k| kinds.contains(&k))).collect();
    let mut out = b.to_vec();
    each(root, |n| {
        if kinds.contains(&n.kind_id()) {
            for x in &mut out[n.start_byte()..n.end_byte()] {
                if *x != b'\n' {
                    *x = b' ';
                }
            }
        }
    });
    String::from_utf8_lossy(&out).to_string()
}

/// Every node of the tree, depth first.
fn each<'t>(root: Node<'t>, mut f: impl FnMut(Node<'t>)) {
    let mut c = root.walk();
    loop {
        f(c.node());
        if c.goto_first_child() {
            continue;
        }
        while !c.goto_next_sibling() {
            if !c.goto_parent() {
                return;
            }
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    pub fn ex(ext: &str, src: &str) -> Vec<String> {
        facts(ext, src).unwrap().exports.into_iter().collect()
    }

    #[test]
    fn what_types_a_route_speaks() {
        let speaks = |ext: &str, src: &str| {
            let all = facts(ext, src).unwrap().speaks;
            let of = |s: &BTreeSet<String>| s.iter().map(String::as_str).collect::<Vec<_>>().join(" ");
            all.iter().map(|(p, s)| format!("{p} {} -> {}", of(&s.takes), of(&s.gives))).collect::<Vec<_>>().join(", ")
        };
        let post = |body: &str| speaks("ts", &format!("app.post('/x', async (req, res) => {{ {body} }});\nasync function login(l: Login, now: Clock): Promise<Token> {{}}"));
        for body in ["const l: Login = req.body; res.json(1)", "save(req.body as Login)", "const { email, pw } = req.body as Login;", "login(req.body)", "const b = req.body; login(b)", "const b = await req.json() as Login"] {
            assert_eq!(post(body).split(" ->").next(), Some("/x Login"), "{body}");
        }
        for body in ["res.json(await login(x))", "const t = await login(x); res.json(t)", "const t: Token = make(); res.json(t)", "res.json(make() as Token)", "res.json({ ok: 1 } satisfies Token)"] {
            assert_eq!(post(body), "/x  -> Token", "{body}");
        }
        // what it names for its own use, or while it answers an error
        for body in ["const u: User = await users.find(req.user.id); res.json({ ok: true })", "const u: User = load(req.params.id)", "return res.status(400).json({ no: 1 } as Problem)", "const l: Partial<Login> = req.body"] {
            assert_eq!(post(body), "/x  -> ", "{body}");
        }
        assert_eq!(speaks("ts", "app.post('/x', (req: Request<Path, Token, Login>, res: Response<Token>) => {});"), "/x Login Path -> Token");
        assert_eq!(speaks("ts", "app.post('/x', login);\nasync function login(c: Context): Promise<Token> { const l = await c.req.json<Login>(); }"), "/x Login -> Token");
        assert_eq!(speaks("ts", "@Controller('orders')\nexport class O {\n  @Post() add(@Body() o: NewOrder, @Me() me: User): Order {}\n}"), "/orders NewOrder -> Order");
        assert_eq!(speaks("ts", "export async function POST(req: Request) { const l: Login = await req.json(); return Response.json(l) }"), " Login -> ");
        assert_eq!(speaks("py", "@app.post('/x', response_model=Token)\ndef x(l: Login, me: User = Depends(me)) -> dict:\n    pass\n"), "/x Login -> Token dict");
        assert_eq!(speaks("py", "@app.route('/x', methods=['POST'])\ndef x():\n    l = Login(**request.get_json())\n    u = User(1)\n    return Token(u)\n"), "/x Login -> Token");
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
}
