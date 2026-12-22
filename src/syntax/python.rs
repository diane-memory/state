//! Python: the public surface (`__all__`, dataclass and pydantic fields), imports, the routes of
//! FastAPI and Flask, and the HTTP clients.

use super::*;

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

/// `MAX_USERS`: a name Python code writes for a constant others read.
fn constant(name: &str) -> bool {
    name.chars().any(|c| c.is_ascii_uppercase()) && name.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

pub fn read(root: Node, b: &[u8], f: &mut Facts) {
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
