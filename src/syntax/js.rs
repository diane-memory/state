//! JavaScript and TypeScript, also the scripts of Vue and Svelte files: ES modules and CommonJS,
//! Express and its like, NestJS, Next.js, and the HTTP clients.

use super::*;
use regex::Regex;
use std::sync::OnceLock;

/// Objects whose `.get('/x')` calls an API rather than declaring a route.
const CLIENTS: &[&str] = &["axios", "api", "client", "http", "ky", "$http", "request", "superagent", "got", "ofetch", "$fetch", "httpClient", "apiClient"];

/// `<script>` blocks of a .vue/.svelte file, everything else blanked (offsets kept).
pub fn script_blocks(src: &str) -> String {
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

/// A file as its parts are read: the text, what it declares at the top, and what it imports.
struct Scope<'t> {
    b: &'t [u8],
    decls: HashMap<String, Node<'t>>,
    locals: Locals,
}

pub fn read(root: Node, b: &[u8], vue: bool, f: &mut Facts) {
    // imports, requires, routes and calls anywhere in the file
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
            let on = decorators_of(n).into_iter().filter_map(|d| decorator_call(d, b)).filter(|(name, _)| name == "Controller");
            controllers.extend(on.map(|(_, arg)| (n, arg.unwrap_or_default())));
        }
        _ => {}
    });
    let at = &Scope { b, decls: js_decls(root, b), locals: js_imports(imported, &members, b, f) };
    for n in calls {
        js_call(n, at, f);
        js_mount(n, at, f);
    }
    for (name, d) in at.decls.iter().filter(|(n, _)| HTTP.contains(&n.to_ascii_lowercase().as_str()) && n.chars().all(|c| c.is_ascii_uppercase())) {
        f.answers.extend(js_answer(*d, at).map(|a| (name.clone(), String::new(), a)));
        f.speaks.push((String::new(), js_speaks(*d, at)));
    }
    for n in named(root) {
        match n.kind() {
            "export_statement" => js_export(n, at, f),
            // CommonJS: module.exports = …, exports.x = …
            "expression_statement" => {
                if let Some(a) = named(n).into_iter().find(|x| x.kind() == "assignment_expression") {
                    js_commonjs(a, at, f);
                }
            }
            _ => {}
        }
    }
    for (class, prefix) in controllers {
        controller_routes(class, &prefix, at, f);
    }
    if vue {
        vue_props(root, at, f);
    }
    local_types(at, f);
}

fn is_exported(n: Node) -> bool {
    n.parent().is_some_and(|p| p.kind() == "export_statement")
}

/// The types of the file that it does not export, and that what it exports names: `props: Props`. Who
/// uses the one depends on the other.
fn local_types(at: &Scope, f: &mut Facts) {
    let own = |d: &Node| matches!(d.kind(), "interface_declaration" | "type_alias_declaration" | "enum_declaration") && !is_exported(*d);
    let mut own: Vec<(&String, String)> = at.decls.iter().filter(|(_, d)| own(d)).map(|(name, d)| (name, whole(*d, at.b))).collect();
    own.retain(|(_, line)| !f.exports.contains(&format!("export {line}")));
    loop {
        let (named, rest): (Vec<_>, Vec<_>) = own.into_iter().partition(|(name, _)| f.exports.iter().any(|l| crate::contracts::words(l).any(|w| w == *name)));
        if named.is_empty() {
            return;
        }
        f.exports.extend(named.into_iter().map(|(_, line)| line));
        own = rest;
    }
}

/// The props of a Vue component, `defineProps<{…}>()`, `defineProps({…})` or `props: {…}`, as the type
/// that its default export takes.
fn vue_props(root: Node, at: &Scope, f: &mut Facts) {
    let b = at.b;
    let mut found: Option<String> = None;
    each(root, |n| {
        let given = match n.kind() {
            "call_expression" if field(n, "function").is_some_and(|x| text(x, b) == "defineProps") => {
                field(n, "type_arguments").and_then(|t| named(t).first().copied()).or_else(|| field(n, "arguments").and_then(|a| named(a).first().copied()))
            }
            "pair" if field(n, "key").is_some_and(|k| text(k, b) == "props") => {
                // (of the component, which is the default export, maybe in `defineComponent(…)`)
                let component = n.parent().filter(|o| is_exported(*o) || o.parent().and_then(|a| a.parent()).is_some_and(|c| c.kind() == "call_expression" && is_exported(c)));
                component.and_then(|_| field(n, "value"))
            }
            _ => None,
        };
        found = found.take().or_else(|| vue_fields(given?, at));
    });
    f.exports.extend(found.map(|props| format!("export default interface props {props}")));
}

/// `{ title: string }` of a type, of `{ title: String }` or of `['title']`: at run time a prop may be
/// left out, but where it says `required: true`.
fn vue_fields(v: Node, at: &Scope) -> Option<String> {
    let b = at.b;
    let fields: Vec<String> = match v.kind() {
        "type_identifier" => {
            let d = at.decls.get(text(v, b))?;
            return field(*d, "body").or_else(|| field(*d, "value").filter(|v| v.kind() == "object_type")).map(|t| whole(t, b));
        }
        "object_type" => return Some(whole(v, b)),
        "array" => named(v).into_iter().filter_map(|x| string_value(x, b)).map(|name| format!("{name}?: any")).collect(),
        "object" => {
            let one = |p: Node| {
                let (key, value) = (field(p, "key").map(|k| text(k, b).trim_matches(['"', '\'']))?, whole(field(p, "value")?, b));
                let (name, must) = (key, value.contains("required: true"));
                let ty = value.strip_prefix('{').and_then(|v| v.split("type: ").nth(1)).map_or(value.as_str(), |t| t.split([',', '}']).next().unwrap_or(t).trim());
                Some(format!("{name}{}: {ty}", if must { "" } else { "?" }))
            };
            named(v).into_iter().filter_map(one).collect()
        }
        _ => return None,
    };
    Some(format!("{{ {} }}", fields.join("; ")))
}

/// The routes of a NestJS controller: its methods with `@Get(':id')` and the like.
fn controller_routes(class: Node, prefix: &str, at: &Scope, f: &mut Facts) {
    let b = at.b;
    let mut pending: Vec<Node> = Vec::new();
    for m in field(class, "body").map(named).unwrap_or_default() {
        if m.kind() == "decorator" {
            pending.push(m);
            continue;
        }
        let own = named(m).into_iter().filter(|x| x.kind() == "decorator");
        for (name, arg) in std::mem::take(&mut pending).into_iter().chain(own).filter_map(|d| decorator_call(d, b)) {
            if !HTTP.contains(&name.to_ascii_lowercase().as_str()) {
                continue;
            }
            let path = join_route(&format!("/{}", prefix.trim_start_matches('/')), &arg.unwrap_or_default());
            f.answers.extend(js_answer(m, at).map(|a| (name.to_uppercase(), path.clone(), a)));
            f.speaks.push((path.clone(), js_speaks(m, at)));
            f.routes.push((name.to_uppercase(), path));
        }
    }
}

/// What a call calls. (The grammar takes `await f<T>()` for a call of `await f`.)
fn js_function<'t>(call: Node<'t>) -> Option<Node<'t>> {
    let f = field(call, "function")?;
    if f.kind() == "await_expression" { named(f).first().copied() } else { Some(f) }
}

/// The module a `require('./x')` or `import('./x')` names.
fn js_required(call: Node, b: &[u8]) -> Option<String> {
    let func = js_function(call)?;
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

/// The function that handles a request: `listOrders`, `async (req, res) => {…}`,
/// `wrap(async (req, res) => {…})`.
fn js_handler<'t>(mut h: Node<'t>, at: &Scope<'t>) -> Option<Node<'t>> {
    for _ in 0..4 {
        h = match h.kind() {
            "identifier" => *at.decls.get(text(h, at.b))?,
            "variable_declarator" => field(h, "value")?,
            "call_expression" => named(field(h, "arguments")?).into_iter().find(|a| matches!(a.kind(), "arrow_function" | "function_expression" | "identifier"))?,
            _ => break,
        };
    }
    Some(h)
}

/// What `res.json(x)`, `c.json(x)`, `Response.json(x)` sends. None: the call sends nothing, or an
/// error: `res.status(404).json(…)`, `c.json(…, 404)`, `Response.json(…, { status: 404 })`.
fn js_sent<'t>(call: Node<'t>, b: &[u8]) -> Option<Node<'t>> {
    let func = field(call, "function").filter(|f| f.kind() == "member_expression")?;
    let (obj, prop) = (field(func, "object")?, field(func, "property")?);
    let who = text(obj, b).split(['.', '(']).next().unwrap_or("");
    if !matches!(text(prop, b), "json" | "send" | "jsonp") || !matches!(who, "res" | "response" | "reply" | "rep" | "c" | "ctx" | "context" | "Response" | "NextResponse") {
        return None;
    }
    let args = field(call, "arguments").map(named).unwrap_or_default();
    let mut error = false;
    for x in std::iter::once(obj).chain(args.iter().skip(1).copied()) {
        each(x, |y| error |= error_status(y, b));
    }
    args.first().copied().filter(|_| !error)
}

/// What a handler sends back, else what it returns, and the values it gave to local names. Errors are
/// left out.
fn js_sends<'t>(h: Node<'t>, b: &'t [u8]) -> Option<(Vec<Node<'t>>, HashMap<&'t str, Node<'t>>)> {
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
        "call_expression" => sent.extend(js_sent(n, b)),
        "return_statement" => {
            // (not that of a function inside the handler)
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
    if sent.is_empty() {
        sent = returned.into_iter().filter(|r| !text(*r, b).starts_with("res.")).collect();
    }
    Some((sent, values))
}

/// What a request handler answers. A local name stands for the value it was given.
fn js_answer(h: Node, at: &Scope) -> Option<String> {
    let b = at.b;
    let (sent, values) = js_sends(js_handler(h, at)?, b)?;
    let show = |n: &Node| -> String {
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
    one_answer(sent.iter().map(show).collect())
}

/// The names of the types in a type as it is written. (Of `Partial<User>` and its like a field of
/// `User` may be left out.)
fn js_types(n: Node, b: &[u8]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut todo = vec![n];
    while let Some(n) = todo.pop() {
        match n.kind() {
            "type_identifier" if text(n, b) == "Promise" => {}
            "type_identifier" => {
                out.insert(text(n, b).to_string());
            }
            "generic_type" if field(n, "name").is_some_and(|x| matches!(text(x, b), "Partial" | "Pick" | "Omit" | "Record")) => {}
            _ => todo.extend(named(n)),
        }
    }
    out
}

/// What an expression is about, without `await`, brackets and `as T`; and the types it is said to have.
fn js_bare<'t>(mut n: Node<'t>, b: &[u8], types: &mut BTreeSet<String>) -> Node<'t> {
    while matches!(n.kind(), "await_expression" | "parenthesized_expression" | "as_expression" | "satisfies_expression" | "non_null_expression") {
        let parts = named(n);
        types.extend(parts.iter().skip(1).flat_map(|t| js_types(*t, b)));
        let Some(inner) = parts.first() else { break };
        n = *inner;
    }
    n
}

/// Whether an expression reads the body or the query of a request: `req.body`, `await c.req.json()`,
/// or a name in `from`, which holds one.
fn js_received(mut n: Node, b: &[u8], params: &BTreeSet<&str>, from: &BTreeSet<&str>) -> bool {
    let mut read = false;
    loop {
        n = js_bare(n, b, &mut BTreeSet::new());
        n = match n.kind() {
            "identifier" => return from.contains(text(n, b)) || params.contains(text(n, b)) && (read || matches!(text(n, b), "body" | "query")),
            "shorthand_property_identifier" => return from.contains(text(n, b)),
            "member_expression" => {
                read |= field(n, "property").is_some_and(|p| matches!(text(p, b), "body" | "json" | "valid" | "query"));
                let Some(o) = field(n, "object") else { return false };
                o
            }
            "call_expression" => match js_function(n) {
                Some(f) => f,
                None => return false,
            },
            _ => return false,
        }
    }
}

fn js_parameters(f: Node) -> Vec<Node> {
    field(f, "parameters").map(named).unwrap_or_default().into_iter().filter(|p| !is_comment(p.kind())).collect()
}

/// The function of this file that a call calls.
fn js_called<'t>(call: Node<'t>, at: &Scope<'t>) -> Option<Node<'t>> {
    js_function(call).filter(|f| f.kind() == "identifier").and_then(|f| js_handler(f, at))
}

/// The types a handler takes from a request and sends back, as far as its text ties them to either:
/// written at its parameters or its result, at what it reads from the request or sends, or in the
/// signature of a function of this file that it hands the one to, or sends the result of.
fn js_speaks(h: Node, at: &Scope) -> Speaks {
    let b = at.b;
    let mut out = Speaks::default();
    let Some(h) = js_handler(h, at) else { return out };
    let mut params: BTreeSet<&str> = field(h, "parameter").map(|p| text(p, b)).into_iter().collect();
    for p in js_parameters(h) {
        each(field(p, "pattern").unwrap_or(p), |n| {
            if matches!(n.kind(), "identifier" | "shorthand_property_identifier_pattern") {
                params.insert(text(n, b));
            }
        });
        let Some(t) = field(p, "type") else { continue };
        // NestJS: `@Body() order: NewOrder`
        if decorators_of(p).into_iter().filter_map(|d| decorator_call(d, b)).any(|(name, _)| matches!(name.as_str(), "Body" | "Query")) {
            out.takes.extend(js_types(t, b));
        }
        let Some(g) = named(t).into_iter().find(|t| t.kind() == "generic_type") else { continue };
        let of = field(g, "name").map(|n| text(n, b)).unwrap_or("");
        for (i, a) in field(g, "type_arguments").map(named).unwrap_or_default().into_iter().enumerate() {
            // (Express: `Request<the path's parameters, the answer, the body>`)
            let gives = of.contains("Response") || of.contains("Reply") || of == "Request" && i == 1;
            if gives { &mut out.gives } else { &mut out.takes }.extend(js_types(a, b));
        }
    }
    out.gives.extend(field(h, "return_type").map(|t| js_types(t, b)).unwrap_or_default());
    let Some(body) = field(h, "body") else { return out };
    let mut from: BTreeSet<&str> = BTreeSet::new();
    let mut said: HashMap<&str, BTreeSet<String>> = HashMap::new();
    each(body, |n| match n.kind() {
        "variable_declarator" => {
            let (Some(name), Some(value)) = (field(n, "name"), field(n, "value")) else { return };
            let types = field(n, "type").map(|t| js_types(t, b)).unwrap_or_default();
            if js_received(value, b, &params, &from) {
                from.insert(text(name, b));
                out.takes.extend(types);
            } else {
                said.insert(text(name, b), types);
            }
        }
        "as_expression" | "satisfies_expression" if js_received(n, b, &params, &from) => {
            js_bare(n, b, &mut out.takes);
        }
        "call_expression" => {
            // `c.req.json<Login>()`
            if let Some(t) = field(n, "type_arguments").filter(|_| js_received(n, b, &params, &from)) {
                out.takes.extend(js_types(t, b));
            }
            let args = field(n, "arguments").map(named).unwrap_or_default();
            let taken = js_called(n, at).map(js_parameters).unwrap_or_default().into_iter().zip(args).filter(|(_, a)| js_received(*a, b, &params, &from));
            out.takes.extend(taken.filter_map(|(p, _)| field(p, "type")).flat_map(|t| js_types(t, b)));
        }
        _ => {}
    });
    let (sent, values) = js_sends(h, b).unwrap_or_default();
    for s in sent {
        let mut n = js_bare(s, b, &mut out.gives);
        if n.kind() == "identifier" {
            out.gives.extend(said.remove(text(n, b)).unwrap_or_default());
            n = values.get(text(n, b)).map(|v| js_bare(*v, b, &mut out.gives)).unwrap_or(n);
        }
        out.gives.extend(js_called(n, at).and_then(|f| field(f, "return_type")).map(|t| js_types(t, b)).unwrap_or_default());
    }
    out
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
fn makes_router(name: &str, at: &Scope) -> bool {
    let b = at.b;
    at.decls.get(name).is_some_and(|d| ["Router(", "Hono(", "Hono<", "express("].iter().any(|m| text(*d, b).contains(m)))
}

/// Express and Koa `use`, Hono `route`, Fastify `register`: routers imported or made here, and the
/// path they are put at. A function in between (`app.use('/api', auth, users)`) serves nothing,
/// which shows when its file has no routes.
fn js_mount(n: Node, at: &Scope, f: &mut Facts) {
    let b = at.b;
    let Some(func) = js_function(n).filter(|x| x.kind() == "member_expression") else { return };
    let (Some(on), Some(how)) = (field(func, "object"), field(func, "property")) else { return };
    if !matches!(text(how, b), "use" | "route" | "register") || !makes_router(text(on, b), at) && !is_router(text(on, b).rsplit('.').next().unwrap_or("")) {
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
        match at.locals.get(name) {
            Some((i, there)) => f.mounts.push(Mount { prefix: prefix.clone(), import: Some(*i), name: there.clone(), member: member.to_string() }),
            None if makes_router(name, at) => f.mounts.push(Mount { prefix: prefix.clone(), import: None, name: name.to_string(), member: String::new() }),
            None => {}
        }
    }
}

/// The method of `fetch('/x', { method: 'POST' })`: GET without a second argument or without that key,
/// empty when it cannot be told.
fn js_method(call: Node, b: &[u8]) -> String {
    let Some(options) = field(call, "arguments").and_then(|a| named(a).into_iter().filter(|x| !is_comment(x.kind())).nth(1)) else { return "GET".into() };
    if options.kind() != "object" || named(options).iter().any(|p| p.kind() == "spread_element" || text(*p, b) == "method") {
        return String::new();
    }
    let method = named(options).into_iter().find(|p| field(*p, "key").is_some_and(|k| text(k, b).trim_matches(['"', '\'']) == "method"));
    method.map_or(Some("GET".into()), |p| string_value(field(p, "value")?, b)).unwrap_or_default()
}

fn js_call(n: Node, at: &Scope, f: &mut Facts) {
    let b = at.b;
    let Some(func) = js_function(n) else { return };
    match func.kind() {
        "identifier" | "import" => {
            let name = text(func, b);
            if name == "fetch" || name == "$fetch" || name == "ofetch" || name == "useFetch" {
                f.called(&js_method(n, b), arg_string(n, b, 0));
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
            let router = makes_router(&obj_name, at);
            if !router && (CLIENTS.contains(&last) || last.ends_with("Client") || last.ends_with("client") || path.contains("://")) {
                match (at.locals.get(&obj_name), at.decls.get(&obj_name).and_then(|d| client_base(text(*d, b)))) {
                    _ if path.contains("://") => f.called(&method, Some(path)),
                    (Some((i, there)), _) => f.api_through.push((*i, there.clone(), method.to_uppercase(), path)),
                    (_, base) => f.called(&method, Some(join_route(&base.unwrap_or_default(), &path))),
                }
            } else if path.starts_with('/') && (router || is_router(last)) {
                let method = if method == "all" { "ANY".into() } else { method.to_uppercase() };
                // the last argument handles the request, what stands before it is middleware
                let handler = field(n, "arguments").and_then(|a| named(a).into_iter().rfind(|x| !is_comment(x.kind())));
                f.answers.extend(handler.and_then(|h| js_answer(h, at)).map(|a| (method.clone(), path.clone(), a)));
                f.speaks.extend(handler.map(|h| (path.clone(), js_speaks(h, at))));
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
fn js_local(name: &str, as_name: &str, prefix: &str, at: &Scope, f: &mut Facts) -> bool {
    let Some(d) = at.decls.get(name) else { return false };
    let mut one = Facts::default();
    js_declaration(*d, at, prefix, &mut one);
    for l in one.exports {
        f.exports.insert(if name == as_name { l } else { format!("{prefix}{as_name} (= {})", l.trim_start_matches(prefix)) });
    }
    true
}

/// `name` was imported here and is offered to others as `as_name`.
fn pass_on(name: &str, as_name: &str, at: &Scope, f: &mut Facts) {
    if let Some((i, there)) = at.locals.get(name) {
        f.imports[*i].passes.insert(as_name.to_string(), there.clone());
    }
}

fn js_export(n: Node, at: &Scope, f: &mut Facts) {
    let b = at.b;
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
                None if js_local(name, alias, prefix, at, f) => continue,
                None => pass_on(name, alias, at, f),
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
        pass_on(name, "default", at, f);
        if js_local(name, name, prefix, at, f) {
            return;
        }
    }
    // `export default memo(Button)`
    f.exports.extend(js_wrapped(d, at, 0).filter(|_| default).map(|l| format!("{prefix}{l}")));
    js_declaration(d, at, prefix, f);
}

/// A call around a function, which is what others use: `memo((props: Props))`, `withAuth(async (req))`,
/// `forwardRef<Ref, Props>((props, ref))`, `memo(forwardRef(Button))`.
fn js_wrapped(call: Node, at: &Scope, deep: u8) -> Option<String> {
    let b = at.b;
    let args = field(call, "arguments").filter(|_| call.kind() == "call_expression" && deep < 4).map(named)?;
    let inner = |a: Node| {
        let made = match a.kind() {
            "identifier" => *at.decls.get(text(a, b))?,
            _ => a,
        };
        let made = field(made, "value").filter(|_| made.kind() == "variable_declarator").unwrap_or(made);
        match made.kind() {
            "arrow_function" => Some(arrow_head(made, b)),
            "function_expression" | "function_declaration" => Some(head(made, b)),
            _ => js_wrapped(made, at, deep + 1),
        }
    };
    let types = field(call, "type_arguments").map(|t| whole(t, b)).unwrap_or_default();
    Some(format!("{}{types}({})", whole(field(call, "function")?, b), args.into_iter().find_map(inner)?))
}

/// A namespace as others see it: without the bodies of its functions.
fn outline(n: Node, b: &[u8]) -> String {
    let body = |x: Node| x.kind() == "statement_block" && x.parent().is_some_and(|p| !matches!(p.kind(), "internal_module" | "module"));
    sig_without(n, b, n.end_byte(), &body)
}

/// The names that `const { a, b: c } = …` or `const [a, b] = …` declares.
fn js_names<'a>(pattern: Node, b: &'a [u8]) -> Vec<&'a str> {
    match pattern.kind() {
        "identifier" | "shorthand_property_identifier_pattern" => vec![text(pattern, b)],
        "pair_pattern" => field(pattern, "value").map(|v| js_names(v, b)).unwrap_or_default(),
        "object_assignment_pattern" | "assignment_pattern" => field(pattern, "left").map(|v| js_names(v, b)).unwrap_or_default(),
        "object_pattern" | "array_pattern" | "rest_pattern" => named(pattern).into_iter().flat_map(|x| js_names(x, b)).collect(),
        _ => vec![],
    }
}

fn js_declaration(d: Node, at: &Scope, prefix: &str, f: &mut Facts) {
    let b = at.b;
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
        "internal_module" | "module" => {
            f.exports.insert(format!("{prefix}{}", outline(d, b)));
        }
        "interface_declaration" | "type_alias_declaration" | "enum_declaration" | "ambient_declaration" => {
            f.exports.insert(format!("{prefix}{}", whole(d, b)));
        }
        "lexical_declaration" | "variable_declaration" => {
            for v in named(d).into_iter().filter(|x| x.kind() == "variable_declarator") {
                js_declaration(v, at, prefix, f);
            }
        }
        "variable_declarator" => {
            let kw = d.parent().and_then(|p| kids(p).first().map(|k| text(*k, b).to_string())).unwrap_or_else(|| "const".into());
            // `export const { useGetUsersQuery, … } = api`
            if let Some(taken) = field(d, "name").filter(|n| n.kind() != "identifier") {
                f.exports.extend(js_names(taken, b).iter().map(|name| format!("{prefix}{kw} {name}")));
                return;
            }
            let name = field(d, "name").map(|x| text(x, b)).unwrap_or("");
            let ty = field(d, "type").map(|t| whole(t, b)).unwrap_or_default();
            let value = field(d, "value");
            // a typed constant says its shape in its type
            let shape = value.filter(|_| ty.is_empty()).map(|v| js_shape(v, b)).unwrap_or_default();
            let line = match value.map(|x| (x.kind(), x)) {
                Some(("arrow_function" | "function_expression" | "function", fv)) => format!("{prefix}{kw} {name}{ty} = {}", arrow_head(fv, b)),
                // a wrapped component or handler: memo(…), forwardRef(…), withAuth(async (req) => …)
                // (not the check of a schema: z.object({…}).refine((v) => …) is its fields)
                Some(("call_expression", c)) if shape.is_empty() => match js_wrapped(c, at, 0) {
                    Some(inner) => format!("{prefix}{kw} {name}{ty} = {inner}"),
                    None => format!("{prefix}{kw} {name}{ty}"),
                },
                _ => format!("{prefix}{kw} {name}{ty}"),
            };
            f.exports.insert(line);
            f.exports.extend(shape.iter().map(|m| format!("{prefix}{kw} {name}.{m}")));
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
    if keys.len() > SHAPE_KEYS && !schema {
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
            // `login = async (email: string) => {…}` is called as a method is
            let arrow = field(m, "value").filter(|v| v.kind() == "arrow_function" && ty.is_empty()).map(|v| format!(" = {}", arrow_head(v, b))).unwrap_or_default();
            Some(format!("{marks}{name}{}{ty}{arrow}", if has("?") { "?" } else { "" }))
        }
        "index_signature" => Some(whole(m, b)),
        _ => None,
    }
}

fn js_commonjs(a: Node, at: &Scope, f: &mut Facts) {
    let b = at.b;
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
        if js_local(value, value, "", at, &mut one) {
            f.exports.extend(one.exports.into_iter().map(|l| format!("{name} = {l}")));
        } else {
            pass_on(value, name.trim_start_matches("exports.").trim_start_matches("module.exports."), at, f);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::syntax::tests::ex;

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
    fn vue_script_blocks() {
        let src = "<template><div>{{ x }}</div></template>\n<script setup lang=\"ts\">\nimport { api } from './api'\nexport function useX(a: number): string { return '' }\n</script>\n";
        let f = facts("vue", src).unwrap();
        assert!(f.exports.contains("export function useX(a: number): string"), "{:?}", f.exports);
        assert!(f.imports.iter().any(|i| i.from == Module::Js("./api".into())));
    }
}
