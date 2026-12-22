//! Rust: what is visible outside its module, and every path a `use` names.

use super::*;

pub fn read(root: Node, b: &[u8], f: &mut Facts) {
    rs_items(root, b, "", f);
    rs_uses(root, b, 0, f);
    f.code_only = Some(blank(root, b, &["line_comment", "block_comment", "string_literal", "raw_string_literal", "char_literal", "use_declaration"]));
}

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
        let name = field(n, "name").map(|x| text(x, b)).unwrap_or("");
        let lines = match n.kind() {
            "function_item" | "function_signature_item" if vis.is_some() => vec![head(n, b)],
            "struct_item" | "union_item" if vis.is_some() => rs_struct(n, name, b),
            // a const's value is not its contract
            "const_item" | "static_item" if vis.is_some() => match field(n, "value") {
                Some(v) => vec![sig_until(n, b, v.start_byte()).trim_end_matches('=').trim().to_string()],
                None => vec![whole(n, b)],
            },
            "enum_item" | "type_item" if vis.is_some() => vec![whole(n, b)],
            "trait_item" if vis.is_some() => rs_trait(n, name, b),
            "impl_item" => rs_impl(n, b),
            "mod_item" if vis.is_some() => {
                if let Some(body) = field(n, "body") {
                    rs_items(body, b, &format!("{path}{name}::"), f);
                }
                continue;
            }
            "use_declaration" if vis.as_deref() == Some("pub") => vec![whole(n, b)],
            // #[macro_export] makes a macro_rules! public
            "macro_definition" if n.prev_named_sibling().is_some_and(|p| p.kind() == "attribute_item" && text(p, b).contains("macro_export")) => vec![format!("macro {name}!")],
            _ => continue,
        };
        f.exports.extend(lines.into_iter().map(|line| format!("{path}{line}")));
    }
}

fn rs_struct(n: Node, name: &str, b: &[u8]) -> Vec<String> {
    let Some(body) = field(n, "body").filter(|body| body.kind() == "field_declaration_list") else { return vec![whole(n, b)] };
    let (public, private): (Vec<Node>, Vec<Node>) = named(body).into_iter().filter(|x| x.kind() == "field_declaration").partition(|x| rs_vis(*x, b).is_some());
    // who cannot see all of its fields cannot build one
    let mut out = vec![format!("{}{}", sig_until(n, b, body.start_byte()), if private.is_empty() { "" } else { " { .. }" })];
    let part = |x: Node, name: &str| field(x, name).map(|x| whole(x, b)).unwrap_or_default();
    out.extend(public.into_iter().map(|x| format!("struct {name}.{}: {}", part(x, "name"), part(x, "type"))));
    out
}

fn rs_trait(n: Node, name: &str, b: &[u8]) -> Vec<String> {
    let members = field(n, "body").map(named).unwrap_or_default().into_iter().filter(|m| matches!(m.kind(), "function_item" | "function_signature_item" | "associated_type" | "const_item"));
    // a function with a body need not be implemented
    let line = |m: Node| format!("trait {name}: {}{}", head(m, b), if field(m, "body").is_some() { " { .. }" } else { "" });
    std::iter::once(head(n, b)).chain(members.map(line)).collect()
}

fn rs_impl(n: Node, b: &[u8]) -> Vec<String> {
    let ty = field(n, "type").map(|x| whole(x, b)).unwrap_or_default();
    // which traits a type implements is part of what callers may rely on
    if let Some(t) = field(n, "trait") {
        return vec![format!("impl {} for {ty}", whole(t, b))];
    }
    let methods = field(n, "body").map(named).unwrap_or_default().into_iter().filter(|m| m.kind() == "function_item" && rs_vis(*m, b).is_some());
    methods.map(|m| format!("impl {ty}: {}", head(m, b))).collect()
}

#[cfg(test)]
mod tests {
    use crate::syntax::tests::ex;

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
}
