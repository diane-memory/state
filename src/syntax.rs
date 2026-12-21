//! Contracts from syntax trees (tree-sitter): what a file offers other code (its export surface),
//! what it imports, the HTTP routes it serves and the ones it calls. Exact where the regular
//! expressions it replaces guessed: comments and strings never count, multi-line signatures,
//! class and impl members, re-exports, `__all__`, router prefixes and decorators are understood.
//!
//! Each entry of the export surface is one normalised line (`export function login(req:
//! LoginRequest): Promise<Token>`, `class User.email: str`): the contract hash covers the set,
//! and a change lists the lines that went away and the ones that came.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use tree_sitter::{Language, Node, Parser, Tree};

/// What the index needs from one file, before import paths are resolved against the repository.
#[derive(Default, Debug)]
pub struct Facts {
    pub exports: BTreeSet<String>,
    pub imports: Vec<Import>,
    /// (METHOD, raw path)
    pub routes: Vec<(String, String)>,
    /// raw URLs or paths this file calls
    pub api_used: Vec<String>,
    /// the source with comments and string literals blanked (same byte offsets): for scans that
    /// must not match inside them
    pub code_only: Option<String>,
    /// the text does not parse as a whole: half-written, half-merged, or newer than the grammar
    pub broken: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Import {
    /// a JS/TS module specifier (`./db`, `@/lib/x`)
    Js(String),
    /// `from ..pkg.mod import a, b` → dots "..", module "pkg.mod", names [a, b]
    Py { dots: String, module: String, names: Vec<String> },
}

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
            f.code_only = Some(blank(root, b, &["line_comment", "block_comment", "string_literal", "raw_string_literal", "char_literal"]));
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

/// The first argument of a call, if it is a literal string.
fn arg_string(call: Node, b: &[u8], idx: usize) -> Option<String> {
    let args = field(call, "arguments")?;
    let mut a = named(args).into_iter().filter(|x| !is_comment(x.kind())).nth(idx)?;
    // '/api/users/' + id: the literal start is the path
    while a.kind() == "binary_expression" {
        a = field(a, "left")?;
    }
    string_value(a, b)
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

fn join_route(prefix: &str, path: &str) -> String {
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
    for n in named(root) {
        match n.kind() {
            "export_statement" => js_export(n, b, f),
            // CommonJS: module.exports = …, exports.x = …
            "expression_statement" => {
                if let Some(a) = named(n).into_iter().find(|x| x.kind() == "assignment_expression") {
                    js_commonjs(a, b, f);
                }
            }
            _ => {}
        }
    }
    // imports, requires, routes and calls anywhere in the file
    let mut controllers: Vec<(Node, String)> = Vec::new();
    each(root, |n| match n.kind() {
        "import_statement" => {
            if let Some(s) = field(n, "source").and_then(|s| string_value(s, b)) {
                f.imports.push(Import::Js(s));
            }
        }
        "call_expression" => js_call(n, b, f),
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
                        f.routes.push((method.to_uppercase(), path));
                    }
                }
            }
        }
    }
}

/// `app`, `router`, `authRouter`, `userRoutes`, `fastify`…: an object that declares routes (a
/// `Map`'s `get('/x')` does not).
fn is_router(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    matches!(l.as_str(), "app" | "router" | "routes" | "route" | "server" | "r" | "fastify" | "hono" | "api" | "express") || l.ends_with("router") || l.ends_with("routes") || l.ends_with("app") || l.ends_with("server")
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

fn js_call(n: Node, b: &[u8], f: &mut Facts) {
    let Some(func) = field(n, "function") else { return };
    match func.kind() {
        "identifier" | "import" => {
            let name = text(func, b);
            if name == "require" || name == "import" || func.kind() == "import" {
                if let Some(s) = arg_string(n, b, 0) {
                    f.imports.push(Import::Js(s));
                }
            } else if name == "fetch" || name == "$fetch" || name == "ofetch" || name == "useFetch" {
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
            if CLIENTS.contains(&last) || last.ends_with("Client") || last.ends_with("client") || path.contains("://") {
                f.api_used.push(path);
            } else if path.starts_with('/') && is_router(last) {
                f.routes.push((if method == "all" { "ANY".into() } else { method.to_uppercase() }, path));
            }
        }
        _ => {}
    }
}

fn js_export(n: Node, b: &[u8], f: &mut Facts) {
    let default = kids(n).iter().any(|k| k.kind() == "default");
    let prefix = if default { "export default " } else { "export " };
    if let Some(src) = field(n, "source").and_then(|s| string_value(s, b)) {
        f.imports.push(Import::Js(src.clone()));
        // export * from './x' / export * as ns from './x' / export { a } from './x'
        if !named(n).iter().any(|k| k.kind() == "export_clause") {
            f.exports.insert(format!("{} from {src}", sig_until(n, b, field(n, "source").map(|s| s.start_byte()).unwrap_or(n.end_byte())).trim_end_matches(" from")));
            return;
        }
    }
    if let Some(clause) = named(n).into_iter().find(|k| k.kind() == "export_clause") {
        for s in named(clause).into_iter().filter(|k| k.kind() == "export_specifier") {
            let name = field(s, "name").map(|x| text(x, b)).unwrap_or("");
            match field(s, "alias").map(|x| text(x, b)) {
                Some(a) => f.exports.insert(format!("export {a} (= {name})")),
                None => f.exports.insert(format!("export {name}")),
            };
        }
        return;
    }
    let Some(d) = field(n, "declaration").or_else(|| field(n, "value")) else {
        f.exports.insert(whole(n, b));
        return;
    };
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
            let kw = kids(d).first().map(|k| text(*k, b).to_string()).unwrap_or_else(|| "const".into());
            for v in named(d).into_iter().filter(|x| x.kind() == "variable_declarator") {
                let name = field(v, "name").map(|x| text(x, b)).unwrap_or("");
                let ty = field(v, "type").map(|t| whole(t, b)).unwrap_or_default();
                let value = field(v, "value");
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
        }
    }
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
    if private || name.starts_with('#') || name == "constructor" && false {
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

fn js_commonjs(a: Node, b: &[u8], f: &mut Facts) {
    let (Some(left), Some(right)) = (field(a, "left"), field(a, "right")) else { return };
    let l = text(left, b);
    let name = if l == "module.exports" {
        "module.exports".to_string()
    } else if let Some(x) = l.strip_prefix("exports.").or_else(|| l.strip_prefix("module.exports.")) {
        format!("exports.{x}")
    } else {
        return;
    };
    match right.kind() {
        "object" => {
            for p in named(right) {
                let key = match p.kind() {
                    "shorthand_property_identifier" => text(p, b).to_string(),
                    "pair" => field(p, "key").map(|k| text(k, b).to_string()).unwrap_or_default(),
                    "method_definition" => head(p, b),
                    _ => continue,
                };
                f.exports.insert(format!("{name}.{key}"));
            }
        }
        "arrow_function" | "function_expression" | "function" => {
            f.exports.insert(format!("{name} = {}", arrow_head(right, b)));
        }
        _ => {
            f.exports.insert(name);
        }
    }
}

// ---------------------------------------------------------------- Python

fn py(root: Node, b: &[u8], f: &mut Facts) {
    // `__all__` names the public surface when present
    let mut all: Option<BTreeSet<String>> = None;
    // router variables with their prefixes: router = APIRouter(prefix="/users")
    let mut prefixes: BTreeMap<String, String> = BTreeMap::new();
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
                // module constants with a type: X: int = 1
                for a in named(n).into_iter().filter(|x| x.kind() == "assignment") {
                    if let (Some(l), Some(t)) = (field(a, "left"), field(a, "type")) {
                        let name = text(l, b);
                        if l.kind() == "identifier" && public(name) && name != "__all__" {
                            f.exports.insert(format!("{name}: {}", whole(t, b)));
                        }
                    }
                }
                continue;
            }
            _ => continue,
        };
        let Some(def) = def else { continue };
        let name = field(def, "name").map(|x| text(x, b)).unwrap_or("");
        for d in &decorators {
            py_route(*d, b, &prefixes, f);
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
    each(root, |n| match n.kind() {
        "import_from_statement" => {
            let Some(m) = field(n, "module_name") else { return };
            let (dots, module) = if m.kind() == "relative_import" {
                let t = text(m, b);
                let dots: String = t.chars().take_while(|c| *c == '.').collect();
                (dots.clone(), t[dots.len()..].to_string())
            } else {
                (String::new(), text(m, b).to_string())
            };
            let mut names = Vec::new();
            let mut c = n.walk();
            for x in n.children_by_field_name("name", &mut c) {
                let x = if x.kind() == "aliased_import" { field(x, "name").unwrap_or(x) } else { x };
                names.push(text(x, b).to_string());
            }
            f.imports.push(Import::Py { dots, module, names });
        }
        "import_statement" => {
            let mut c = n.walk();
            for x in n.children_by_field_name("name", &mut c) {
                let x = if x.kind() == "aliased_import" { field(x, "name").unwrap_or(x) } else { x };
                f.imports.push(Import::Py { dots: String::new(), module: text(x, b).to_string(), names: vec![] });
            }
        }
        "call" => {
            let Some(func) = field(n, "function").filter(|x| x.kind() == "attribute") else { return };
            let (Some(obj), Some(attr)) = (field(func, "object"), field(func, "attribute")) else { return };
            let (o, a) = (text(obj, b), text(attr, b));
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

fn py_route(d: Node, b: &[u8], prefixes: &BTreeMap<String, String>, f: &mut Facts) {
    let Some(call) = named(d).into_iter().find(|x| x.kind() == "call") else { return };
    let Some(func) = field(call, "function").filter(|x| x.kind() == "attribute") else { return };
    let (Some(obj), Some(attr)) = (field(func, "object"), field(func, "attribute")) else { return };
    let method = text(attr, b).to_ascii_lowercase();
    let Some(path) = arg_string(call, b, 0) else { return };
    if !path.starts_with('/') && !prefixes.contains_key(text(obj, b)) {
        return;
    }
    let full = join_route(prefixes.get(text(obj, b)).map(|s| s.as_str()).unwrap_or(""), &path);
    let full = if full.starts_with('/') { full } else { format!("/{full}") };
    match method.as_str() {
        "get" | "post" | "put" | "patch" | "delete" | "head" | "options" => f.routes.push((method.to_uppercase(), full)),
        "websocket" => f.routes.push(("WS".into(), full)),
        "route" | "api_route" => {
            let methods = py_kwarg(call, b, "methods");
            if methods.is_empty() {
                f.routes.push(("GET".into(), full.clone()));
            }
            for m in methods {
                f.routes.push((m.to_uppercase(), full.clone()));
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------- Rust

fn rs_vis(n: Node, b: &[u8]) -> Option<String> {
    named(n).into_iter().find(|k| k.kind() == "visibility_modifier").map(|k| text(k, b).to_string())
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
        assert!(f.imports.contains(&Import::Js("./util".into())) && f.imports.contains(&Import::Js("./types".into())));
        assert!(f.api_used.contains(&"/api/auth/login".to_string()) && f.api_used.iter().any(|u| u.contains("/api/auth/logout/")), "{:?}", f.api_used);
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
        assert!(f.api_used.contains(&"/api/users/".to_string()), "{:?}", f.api_used);
        assert!(f.imports.contains(&Import::Js("./lib/db".into())));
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
        assert!(f.imports.contains(&Import::Py { dots: "..".into(), module: "models".into(), names: vec!["User".into(), "Token".into()] }), "{:?}", f.imports);
        assert!(f.imports.contains(&Import::Py { dots: "".into(), module: "app.db".into(), names: vec![] }));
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
        assert!(f.imports.contains(&Import::Js("./api".into())));
    }
}
