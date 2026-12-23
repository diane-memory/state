//! Go: exported names, the packages a file imports and what it takes from each, routes and requests.

use super::*;

fn exported(name: &str) -> bool {
    name.chars().next().map(|c| c.is_uppercase()).unwrap_or(false)
}

/// Whether other files are offered a name. Nothing imports a `package main`: what its files offer is for
/// each other, and there nearly nothing begins with a capital.
fn offered(name: &str, main: bool) -> bool {
    exported(name) || main && !matches!(name, "main" | "init" | "_" | "")
}

pub fn read(root: Node, b: &[u8], f: &mut Facts) {
    let main = named(root).into_iter().any(|n| n.kind() == "package_clause" && named(n).first().is_some_and(|p| text(*p, b) == "main"));
    for n in named(root) {
        match n.kind() {
            // (methods of unexported types, too: they are reachable through interfaces)
            "function_declaration" | "method_declaration" if field(n, "name").is_some_and(|x| offered(text(x, b), main)) => {
                f.exports.insert(head(n, b));
            }
            "type_declaration" => named(n).into_iter().filter(|x| matches!(x.kind(), "type_spec" | "type_alias")).for_each(|spec| go_type(spec, main, b, f)),
            "const_declaration" => go_values(n, "const", main, b, f),
            "var_declaration" => go_values(n, "var", main, b, f),
            _ => {}
        }
    }
    go_imports(root, main, b, f);
    each(root, |n| {
        if n.kind() == "call_expression" {
            go_call(n, b, f);
        }
    });
}

/// A type; of a struct each field it offers is a line of its own.
fn go_type(spec: Node, main: bool, b: &[u8], f: &mut Facts) {
    let name = field(spec, "name").map(|x| text(x, b)).unwrap_or("");
    if !offered(name, main) {
        return;
    }
    let Some(fields) = field(spec, "type").filter(|t| t.kind() == "struct_type") else {
        f.exports.insert(format!("type {}", whole(spec, b)));
        return;
    };
    f.exports.insert(format!("type {name} struct"));
    let list = named(fields).into_iter().find(|x| x.kind() == "field_declaration_list");
    for fd in list.map(named).unwrap_or_default().into_iter().filter(|x| x.kind() == "field_declaration") {
        let ty = field(fd, "type").map(|x| whole(x, b)).unwrap_or_default();
        let tag = field(fd, "tag").map(|x| format!(" {}", text(x, b))).unwrap_or_default();
        let mut c = fd.walk();
        let names: Vec<&str> = fd.children_by_field_name("name", &mut c).map(|x| text(x, b)).collect();
        if names.is_empty() {
            // embedded field
            f.exports.insert(format!("type {name} struct.{ty}"));
        }
        f.exports.extend(names.into_iter().filter(|x| offered(x, main)).map(|fname| format!("type {name} struct.{fname} {ty}{tag}")));
    }
}

/// The names that others are offered of a `const` or `var` declaration, with their types.
fn go_values(declaration: Node, kw: &str, main: bool, b: &[u8], f: &mut Facts) {
    each(declaration, |spec| {
        if !matches!(spec.kind(), "const_spec" | "var_spec") {
            return;
        }
        let ty = field(spec, "type").map(|x| format!(" {}", whole(x, b))).unwrap_or_default();
        let mut c = spec.walk();
        f.exports.extend(spec.children_by_field_name("name", &mut c).map(|x| text(x, b)).filter(|x| offered(x, main)).map(|name| format!("{kw} {name}{ty}")));
    });
}

/// The method that argument `idx` of a call names: `"PUT"`, `http.MethodPut`; empty when it cannot be told.
fn go_method(call: Node, b: &[u8], idx: usize) -> String {
    let named = || text(named(field(call, "arguments")?).into_iter().nth(idx)?, b).strip_prefix("http.Method").map(String::from);
    arg_string(call, b, idx).or_else(named).unwrap_or_default()
}

/// What stands in front of the routes of the router `name` at the node `at`: `v1 := r.Group("/api/v1")`,
/// `r.Route("/api/v1", func(r chi.Router) {…})`, one in the other. Empty where it cannot be told.
fn go_prefix(name: &str, at: Node, b: &[u8]) -> String {
    // of the call that made it: where that router is, and one part more
    let made = |call: Node| {
        let func = field(call, "function").filter(|f| f.kind() == "selector_expression")?;
        let part = arg_string(call, b, 0).filter(|_| matches!(field(func, "field").map(|x| text(x, b)), Some("Group" | "Route")))?;
        Some(join_route(&go_prefix(text(field(func, "operand")?, b), call, b), &part))
    };
    let mut n = at;
    while let Some(up) = n.parent() {
        if up.kind() == "func_literal" && field(up, "parameters").is_some_and(|p| named(p).iter().any(|p| field(*p, "name").is_some_and(|x| text(x, b) == name))) {
            return up.parent().and_then(|args| args.parent()).and_then(made).unwrap_or_default();
        }
        // the last time it was set before this statement
        let mut before = n.prev_named_sibling();
        while let Some(s) = before {
            let set = matches!(s.kind(), "short_var_declaration" | "assignment_statement") && field(s, "left").is_some_and(|l| text(l, b) == name);
            if set {
                return field(s, "right").and_then(|r| named(r).first().copied()).and_then(made).unwrap_or_default();
            }
            before = s.prev_named_sibling();
        }
        n = up;
    }
    String::new()
}

/// A request (`http.Get`), or a route (`r.GET("/x", h)`, `mux.HandleFunc("POST /x", h)`).
fn go_call(n: Node, b: &[u8], f: &mut Facts) {
    let Some(func) = field(n, "function").filter(|x| x.kind() == "selector_expression") else { return };
    let (obj, name) = (field(func, "operand").map(|x| text(x, b)).unwrap_or(""), field(func, "field").map(|x| text(x, b)).unwrap_or(""));
    let client = obj == "http" || obj.to_ascii_lowercase().ends_with("client");
    match name {
        "Get" | "Post" | "Head" | "PostForm" if client => f.called(name.trim_end_matches("Form"), arg_string(n, b, 0)),
        "NewRequest" if obj == "http" => f.called(&go_method(n, b, 0), arg_string(n, b, 1)),
        "NewRequestWithContext" if obj == "http" => f.called(&go_method(n, b, 1), arg_string(n, b, 2)),
        "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "Get" | "Post" | "Put" | "Patch" | "Delete" | "HandleFunc" | "Handle" | "Any" => {
            let Some(p) = arg_string(n, b, 0) else { return };
            // Go 1.22 patterns: "POST /users/{id}"
            let (m, p) = match p.split_once(' ') {
                Some((m, rest)) if m.chars().all(|c| c.is_ascii_uppercase()) && rest.starts_with('/') => (m.to_string(), rest.to_string()),
                _ => (if matches!(name, "HandleFunc" | "Handle" | "Any") { "ANY".to_string() } else { name.to_ascii_uppercase() }, p),
            };
            if p.starts_with('/') {
                f.routes.push((m, join_route(&go_prefix(obj, n, b), &p)));
            }
        }
        _ => {}
    }
}

/// The packages a Go file imports, with the names it takes from each, and its own package, whose
/// other files it uses without an import.
fn go_imports(root: Node, main: bool, b: &[u8], f: &mut Facts) {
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
        // (another word that is not exported may be anything of the function it is in)
        "identifier" if main && n.parent().is_some_and(|p| p.kind() == "call_expression" && field(p, "function") == Some(n)) => {
            own.insert(text(n, b));
        }
        "type_identifier" if main => {
            own.insert(text(n, b));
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
    use crate::syntax::{facts, tests::ex};

    #[test]
    fn the_files_of_a_main_package_offer_each_other_everything() {
        let src = "package main\ntype user struct { name string }\nconst limit = 1\nfunc load(id string) user { return user{} }\nfunc (u *user) show() {}\nfunc main() {}\nfunc init() {}\n";
        assert_eq!(ex("go", src), ["const limit", "func (u *user) show()", "func load(id string) user", "type user struct", "type user struct.name string"]);
        assert_eq!(ex("go", &src.replace("package main", "package store")), Vec::<String>::new());
    }

    #[test]
    fn a_router_has_the_paths_of_those_it_is_in() {
        let routes = |body: &str| facts("go", &format!("package api\nfunc f(r Router) {{\n{body}\n}}\n")).unwrap().routes.into_iter().map(|(m, p)| format!("{m} {p}")).collect::<Vec<_>>().join(", ");
        assert_eq!(routes("api := r.Group(\"/api\")\nv1 := api.Group(\"/v1\", auth)\n{\n v1.GET(\"/users\", h)\n api.GET(\"/x\", h)\n}\nr.GET(\"/\", h)"), "GET /api/v1/users, GET /api/x, GET /");
        assert_eq!(routes("r.Route(\"/api\", func(r chi.Router) {\n r.Get(\"/x\", h)\n r.Route(\"/v1\", func(q chi.Router) { q.Post(\"/y\", h); r.Get(\"/z\", h) })\n})\nr.Get(\"/w\", h)"), "GET /api/x, POST /api/v1/y, GET /api/z, GET /w");
        // what cannot be told is noted as it is written
        assert_eq!(routes("v1 := r.Group(prefix)\nv1.GET(\"/users\", h)\nr.Group(func(r chi.Router) { r.Get(\"/x\", h) })"), "GET /users, GET /x");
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
}
