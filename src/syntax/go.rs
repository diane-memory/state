//! Go: exported names, the packages a file imports and what it takes from each, routes and requests.

use super::*;

fn exported(name: &str) -> bool {
    name.chars().next().map(|c| c.is_uppercase()).unwrap_or(false)
}

pub fn read(root: Node, b: &[u8], f: &mut Facts) {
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
    use crate::syntax::facts;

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
