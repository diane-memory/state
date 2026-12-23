//! Python: the public surface (`__all__`, dataclass and pydantic fields), imports, the routes of
//! FastAPI and Flask, and the HTTP clients.

use super::*;
use crate::contracts::PATCHED;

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

/// Whether a value is one of a class: `Settings()`, `celery.Celery("shop")`.
fn made(value: Option<Node>, b: &[u8]) -> bool {
    let called = value.filter(|v| v.kind() == "call").and_then(|v| field(v, "function")).map(|f| text(f, b)).unwrap_or("");
    called.rsplit('.').next().is_some_and(|c| c.starts_with(char::is_uppercase))
}

/// What the assignments at the top of a module say of the rest.
#[derive(Default)]
struct Top<'t> {
    /// `__all__` names the public surface when present
    all: Option<BTreeSet<String>>,
    /// variables that hold a router
    routers: BTreeSet<&'t str>,
    /// and their prefixes: router = APIRouter(prefix="/users")
    prefixes: BTreeMap<String, String>,
}

impl Top<'_> {
    fn of<'t>(root: Node, b: &'t [u8]) -> Top<'t> {
        let mut m = Top::default();
        for a in named(root).into_iter().filter(|n| n.kind() == "expression_statement").flat_map(assignments) {
            let (Some(left), Some(right)) = (field(a, "left"), field(a, "right")) else { continue };
            let name = text(left, b);
            if name == "__all__" && matches!(right.kind(), "list" | "tuple") {
                m.all = Some(named(right).into_iter().filter_map(|x| string_value(x, b)).collect());
            } else if right.kind() == "call" && left.kind() == "identifier" {
                if field(right, "function").is_some_and(|f| text(f, b).ends_with("Router") || text(f, b).ends_with("Blueprint")) {
                    m.routers.insert(name);
                }
                m.prefixes.extend(py_prefix(right, b).map(|p| (name.to_string(), p)));
            }
        }
        m
    }

    fn public(&self, name: &str) -> bool {
        match &self.all {
            Some(all) => all.contains(name),
            None => !name.starts_with('_'),
        }
    }
}

fn assignments(statement: Node) -> impl Iterator<Item = Node> {
    named(statement).into_iter().filter(|x| x.kind() == "assignment")
}

/// The path FastAPI and Flask put a router at.
fn py_prefix(call: Node, b: &[u8]) -> Option<String> {
    py_kwarg(call, b, "prefix").into_iter().chain(py_kwarg(call, b, "url_prefix")).next()
}

pub fn read(root: Node, b: &[u8], f: &mut Facts) {
    let module = Top::of(root, b);
    for n in named(root) {
        match n.kind() {
            "decorated_definition" => {
                let Some(def) = field(n, "definition") else { continue };
                for d in named(n).into_iter().filter(|x| x.kind() == "decorator") {
                    py_route(d, def, b, &module.prefixes, f);
                }
                py_definition(def, b, &module, f);
            }
            "function_definition" | "class_definition" => py_definition(n, b, &module, f),
            "type_alias_statement" => {
                f.exports.insert(whole(n, b));
            }
            // module constants: X: int = 1 with its type, LIMIT = 10 by name, and what else others
            // import: settings = Settings(), UserId = NewType(…); not every variable of a script
            "expression_statement" => {
                for a in assignments(n) {
                    let Some(name) = field(a, "left").filter(|l| l.kind() == "identifier").map(|l| text(l, b)).filter(|n| module.public(n) && *n != "__all__") else { continue };
                    match field(a, "type") {
                        Some(t) => f.exports.insert(format!("{name}: {}", whole(t, b))),
                        None if constant(name) || module.all.is_some() || name.starts_with(char::is_uppercase) || made(field(a, "right"), b) => f.exports.insert(name.to_string()),
                        None => continue,
                    };
                }
            }
            _ => {}
        }
    }
    let mut members: Members = HashMap::new();
    let (mut imported, mut calls): (Vec<Node>, Vec<Node>) = (vec![], vec![]);
    each(root, |n| match n.kind() {
        "import_from_statement" | "import_statement" => imported.push(n),
        "attribute" => {
            if let (Some(o), Some(a)) = (field(n, "object").filter(|o| matches!(o.kind(), "identifier" | "attribute")), field(n, "attribute")) {
                members.entry(text(o, b).to_string()).or_default().insert(text(a, b).to_string());
            }
        }
        "call" => {
            // (a test names what it replaces in a text)
            if let Some((object, name)) = py_named_in(n, b) {
                members.entry(object).or_default().insert(name);
            }
            f.imports.extend(py_patched(n, b));
            calls.push(n);
        }
        _ => {}
    });
    for n in imported {
        py_import(n, b, &members, f);
    }
    for n in calls {
        let Some(func) = field(n, "function").filter(|x| x.kind() == "attribute") else { continue };
        let (Some(object), Some(method)) = (field(func, "object"), field(func, "attribute")) else { continue };
        match text(method, b) {
            "include_router" | "register_blueprint" => py_mount(n, b, &module, f),
            m @ ("get" | "post" | "put" | "patch" | "delete" | "head") if is_client(text(object, b)) => f.called(m, arg_string(n, b, 0)),
            "request" if is_client(text(object, b)) => f.called(&arg_string(n, b, 0).unwrap_or_default(), arg_string(n, b, 1)),
            _ => {}
        }
    }
}

/// `patch.object(mail, "send")`, `monkeypatch.setattr(mail, "send", …)`: the name is wanted in `mail`
/// (`contracts::PATCHED`); `getattr(mail, "send")` is as good as `mail.send`.
fn py_named_in(call: Node, b: &[u8]) -> Option<(String, String)> {
    field(call, "function").map(|f| text(f, b)).filter(|f| ["patch.object", ".setattr", ".delattr", ".spy"].iter().any(|e| f.ends_with(e)) || *f == "getattr")?;
    let mark = if text(field(call, "function")?, b) == "getattr" { String::new() } else { PATCHED.to_string() };
    let object = *named(field(call, "arguments")?).first()?;
    let name = arg_string(call, b, 1).filter(|_| matches!(object.kind(), "identifier" | "attribute"))?;
    Some((text(object, b).to_string(), format!("{mark}{name}")))
}

/// `patch("shop.mail.send")`, `monkeypatch.setattr("shop.mail.send", …)`: wants a `send` in `shop.mail`, and
/// with `shop.mail.Box.send` a `Box`.
fn py_patched(call: Node, b: &[u8]) -> Option<Import> {
    let called = field(call, "function").map(|f| text(f, b))?;
    let path = arg_string(call, b, 0).filter(|_| called == "patch" || [".patch", ".setattr", ".delattr"].iter().any(|e| called.ends_with(e)))?;
    let parts: Vec<&str> = path.split('.').collect();
    let word = |p: &&str| !p.is_empty() && !p.starts_with(|c: char| c.is_ascii_digit()) && p.chars().all(|c| c.is_alphanumeric() || c == '_');
    let at = parts.iter().position(|p| p.starts_with(char::is_uppercase)).unwrap_or(parts.len() - 1);
    (at > 0 && parts.iter().all(word)).then(|| Import::of(Module::Py { dots: String::new(), module: parts[..at].join("."), whole: false }, [format!("{PATCHED}{}", parts[at]).as_str()]))
}

/// `requests`, `httpx`, `self.client`: its `.get("/x")` calls an API.
fn is_client(name: &str) -> bool {
    matches!(name, "requests" | "httpx" | "client" | "session" | "async_client" | "http" | "aiohttp" | "s") || name.ends_with("client") || name.ends_with("session")
}

/// `app.include_router(users.router, prefix="/api")`
fn py_mount(call: Node, b: &[u8], module: &Top, f: &mut Facts) {
    let Some(router) = field(call, "arguments").and_then(|a| named(a).into_iter().find(|x| matches!(x.kind(), "identifier" | "attribute"))) else { return };
    let (name, member) = text(router, b).split_once('.').unwrap_or((text(router, b), ""));
    let prefix = py_prefix(call, b).unwrap_or_default();
    let there = |i: &Import| i.passes.get(name).cloned().or_else(|| i.names.contains_key(name).then(|| name.to_string()));
    let import = f.imports.iter().enumerate().find_map(|(i, m)| Some((i, there(m)?)));
    if import.is_some() || module.routers.contains(name) {
        let (import, name) = import.map(|(i, n)| (Some(i), n)).unwrap_or((None, name.to_string()));
        f.mounts.push(Mount { prefix, import, name, member: member.to_string() });
    }
}

/// A function's signature, or a class with its public members.
fn py_definition(def: Node, b: &[u8], module: &Top, f: &mut Facts) {
    let name = field(def, "name").map(|x| text(x, b)).unwrap_or("");
    if !module.public(name) || !matches!(def.kind(), "function_definition" | "class_definition") {
        return;
    }
    f.exports.insert(head(def, b));
    if def.kind() == "class_definition" {
        for m in field(def, "body").map(named).unwrap_or_default() {
            f.exports.extend(py_members(m, b).into_iter().map(|line| format!("class {name}.{line}")));
        }
    }
}

/// What one statement in the body of a class offers.
fn py_members(m: Node, b: &[u8]) -> Vec<String> {
    let decorated = m.kind() == "decorated_definition";
    let mark = if decorated && named(m).iter().any(|d| d.kind() == "decorator" && text(*d, b).ends_with("abstractmethod")) { "@abstractmethod " } else { "" };
    let Some(m) = (if decorated { field(m, "definition") } else { Some(m) }) else { return vec![] };
    match m.kind() {
        "function_definition" => {
            let name = field(m, "name").map(|x| text(x, b)).unwrap_or("");
            let public = !name.starts_with('_') || matches!(name, "__init__" | "__call__");
            public.then(|| format!("{mark}{}", head(m, b))).into_iter().collect()
        }
        // dataclass / pydantic / TypedDict fields: the shape of a request or record. Without a type, by
        // name: the fields of Django and SQLAlchemy, the members of an enum
        "expression_statement" => {
            let line = |a: Node| {
                let name = text(field(a, "left").filter(|l| l.kind() == "identifier")?, b);
                let Some(ty) = field(a, "type") else { return (!name.starts_with('_')).then(|| name.to_string()) };
                let default = if field(a, "right").is_some_and(|v| py_default(v, b)) { " = ..." } else { "" };
                (!name.starts_with('_')).then(|| format!("{name}: {}{default}", whole(ty, b)))
            };
            assignments(m).filter_map(line).collect()
        }
        _ => vec![],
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

/// The types that the handler `def`, decorated with the route `call`, takes from a request and sends
/// back: its parameters (not what `Depends` gives it), `Login(**request.json)`, its result,
/// `response_model=User`, `return User(…)`.
fn py_speaks(call: Node, def: Node, b: &[u8]) -> Speaks {
    let types = |n: Node| {
        let mut out = BTreeSet::new();
        each(n, |x| {
            if x.kind() == "identifier" {
                out.insert(text(x, b).to_string());
            }
        });
        out
    };
    let mut out = Speaks::default();
    for p in field(def, "parameters").map(named).unwrap_or_default() {
        let given = ["Depends(", "Security("].iter().any(|d| text(p, b).contains(d));
        out.takes.extend(field(p, "type").filter(|_| !given).map(types).unwrap_or_default());
    }
    out.gives.extend(field(def, "return_type").map(types).unwrap_or_default());
    let model = field(call, "arguments").map(named).unwrap_or_default().into_iter().find(|a| field(*a, "name").is_some_and(|n| text(n, b) == "response_model"));
    out.gives.extend(model.and_then(|m| field(m, "value")).map(types).unwrap_or_default());
    // `Login(…)`, `Login.model_validate(…)`
    let class = |call: Node| field(call, "function").map(|f| text(f, b).split('.').next().unwrap_or("").to_string()).filter(|c| c.starts_with(|c: char| c.is_ascii_uppercase()));
    each(field(def, "body").unwrap_or(def), |n| match n.kind() {
        "call" if field(n, "arguments").is_some_and(|a| text(a, b).contains("request.")) => out.takes.extend(class(n)),
        "return_statement" => out.gives.extend(named(n).first().filter(|v| v.kind() == "call").and_then(|v| class(*v))),
        _ => {}
    });
    out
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
    f.speaks.push((full.clone(), py_speaks(call, def, b)));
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
