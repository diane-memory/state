//! The older scan of a file, line by line with regular expressions: `STATE_INDEX=regex` asks for it
//! where the syntax trees do badly.

use crate::analyze::{next_methods, next_route, norm_api, FileInfo};
use crate::imports::{resolve_js, resolve_py, resolve_rs, rs_crate_root, Configs};
use crate::index::hash_hex;
use regex::Regex;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::OnceLock;

struct Rx {
    js_import: Regex,
    js_require: Regex,
    py_from: Regex,
    py_import: Regex,
    route: Regex,
    py_route: Regex,
    used: Regex,
    py_used: Regex,
    ws: Regex,
    rs_path: Regex,
    rs_group: Regex,
}

fn rx() -> &'static Rx {
    static R: OnceLock<Rx> = OnceLock::new();
    R.get_or_init(|| Rx {
        js_import: Regex::new(r#"(?m)(?:^|\s|;)(?:import|export)\s[^'";]*?from\s*['"]([^'"]+)['"]|(?:^|\s)import\s*\(?\s*['"]([^'"]+)['"]"#).unwrap(),
        js_require: Regex::new(r#"require\(\s*['"]([^'"]+)['"]\s*\)"#).unwrap(),
        py_from: Regex::new(r"(?m)^\s*from\s+(\.*)([\w\.]*)\s+import\s+([\w, \*]+)").unwrap(),
        py_import: Regex::new(r"(?m)^\s*import\s+([\w\.]+)").unwrap(),
        route: Regex::new(r#"\b(?:app|router|routes|server|r)\.(get|post|put|patch|delete)\(\s*['"`]([^'"`]+)['"`]"#).unwrap(),
        py_route: Regex::new(r#"@(?:app|router|bp|api)\.(get|post|put|patch|delete|route)\(\s*['"]([^'"]+)['"]"#).unwrap(),
        used: Regex::new(r#"(?:\bfetch|\b(?:axios|api|client|http|ky)\.(?:get|post|put|patch|delete))\(\s*['"`]([^'"`]+)['"`]"#).unwrap(),
        py_used: Regex::new(r#"\b(?:requests|httpx|client|session)\.(?:get|post|put|patch|delete)\(\s*f?['"]([^'"]+)['"]"#).unwrap(),
        ws: Regex::new(r"\s+").unwrap(),
        rs_path: Regex::new(r"\b(crate|super|self)::((?:[a-z_][a-z0-9_]*::)*[A-Za-z_][A-Za-z0-9_]*)").unwrap(),
        rs_group: Regex::new(r"\b(crate|super|self)::\{([^}]*)\}").unwrap(),
    })
}

fn clean(line: &str) -> String {
    let l = match line.find("//") {
        Some(i) if !line[..i].contains("://") => &line[..i],
        _ => line,
    };
    rx().ws.replace_all(l.trim(), " ").trim_end_matches([';', ',']).trim().to_string()
}

fn brace_delta(s: &str) -> i32 {
    s.chars().fold(0, |d, c| match c {
        '{' => d + 1,
        '}' => d - 1,
        _ => d,
    })
}

/// Export surface of JS/TS: exported functions (signature only), types/interfaces/enums (whole
/// block), constants (name only), classes (header only).
fn js_exports(content: &str) -> BTreeSet<String> {
    let lines: Vec<&str> = content.lines().collect();
    let mut out = BTreeSet::new();
    let mut i = 0;
    while i < lines.len() {
        let t = lines[i].trim_start();
        if !t.starts_with("export ") {
            i += 1;
            continue;
        }
        let is_block = ["export interface ", "export type ", "export enum ", "export declare ", "export const enum "]
            .iter()
            .any(|p| t.starts_with(p));
        if is_block {
            let mut acc = String::new();
            let mut depth = 0;
            let mut j = i;
            loop {
                let l = clean(lines[j]);
                depth += brace_delta(&l);
                if !acc.is_empty() && !l.is_empty() {
                    // keep member separators so field-level diffs stay readable
                    if acc.ends_with('{') || l.starts_with('}') || acc.ends_with(['|', '&', '=', '(', '<']) {
                        acc.push(' ');
                    } else {
                        acc.push_str("; ");
                    }
                }
                acc.push_str(&l);
                j += 1;
                let done = depth <= 0 && (acc.contains('{') || acc.ends_with(';') || !lines[j - 1].trim_end().ends_with(['=', '|', '&', '<', ',']));
                if done || j >= lines.len() || j - i > 80 {
                    break;
                }
            }
            out.insert(rx().ws.replace_all(&acc, " ").to_string());
            i = j;
            continue;
        }
        if t.starts_with("export class ") || t.starts_with("export abstract class ") || t.starts_with("export default class") {
            let head = clean(t);
            out.insert(head.split('{').next().unwrap_or("").trim().to_string());
            i += 1;
            continue;
        }
        if t.contains("function") || t.contains("=>") || (t.starts_with("export const ") && t.contains("= (")) || t.contains("= async") {
            // signature: accumulate until the body starts
            let mut acc = String::new();
            let mut j = i;
            loop {
                let l = clean(lines[j]);
                if !acc.is_empty() {
                    acc.push(' ');
                }
                acc.push_str(&l);
                j += 1;
                if acc.contains("=>") || acc.contains(") {") || acc.ends_with('{') || acc.contains("): ") && acc.contains('{') || j >= lines.len() || j - i > 20 {
                    break;
                }
            }
            let sig = if let Some(k) = acc.find("=>") {
                acc[..k].to_string()
            } else {
                // cut at the body brace that follows the parameter list
                let close = acc.rfind(')').unwrap_or(0);
                match acc[close..].find('{') {
                    Some(k) => acc[..close + k].to_string(),
                    None => acc.clone(),
                }
            };
            out.insert(rx().ws.replace_all(sig.trim(), " ").trim().to_string());
            i = j;
            continue;
        }
        // export const X = ... / export default ... / export { a, b }
        let l = clean(t);
        let name = l.split('=').next().unwrap_or(&l).trim().to_string();
        out.insert(name);
        i += 1;
    }
    out
}

fn py_exports(content: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let lines: Vec<&str> = content.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let l = lines[i];
        if l.starts_with("def ") || l.starts_with("async def ") || l.starts_with("class ") {
            let mut acc = String::new();
            let mut j = i;
            loop {
                if !acc.is_empty() {
                    acc.push(' ');
                }
                acc.push_str(lines[j].trim());
                j += 1;
                if acc.trim_end().ends_with(':') || j >= lines.len() || j - i > 15 {
                    break;
                }
            }
            if !acc.contains(" _") {
                out.insert(rx().ws.replace_all(acc.trim_end_matches(':'), " ").to_string());
            }
            i = j;
        } else {
            i += 1;
        }
    }
    out
}

fn rs_exports(content: &str) -> BTreeSet<String> {
    content
        .lines()
        .map(|l| l.trim())
        .filter(|l| l.starts_with("pub fn ") || l.starts_with("pub async fn ") || l.starts_with("pub struct ") || l.starts_with("pub enum ") || l.starts_with("pub trait "))
        .map(|l| clean(l.split('{').next().unwrap_or(l)))
        .collect()
}

fn go_exports(content: &str) -> BTreeSet<String> {
    content
        .lines()
        .filter(|l| {
            l.starts_with("func ") && {
                let rest = l.trim_start_matches("func ");
                let rest = if rest.starts_with('(') { rest.split(") ").nth(1).unwrap_or("") } else { rest };
                rest.chars().next().map(|c| c.is_uppercase()).unwrap_or(false)
            }
        })
        .map(|l| clean(l.split('{').next().unwrap_or(l)))
        .collect()
}

pub fn analyze_lines(rel: &str, content: &str, exists: &dyn Fn(&str) -> bool, cfg: Option<&Configs>) -> FileInfo {
    let r = rx();
    let ext = Path::new(rel).extension().and_then(|e| e.to_str()).unwrap_or("");
    let mut info = FileInfo { hash: hash_hex(content.as_bytes()), ..Default::default() };
    let mut contract: BTreeSet<String> = BTreeSet::new();
    match ext {
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "vue" | "svelte" => {
            contract.extend(js_exports(content));
            for c in r.js_import.captures_iter(content) {
                if let Some(m) = c.get(1).or_else(|| c.get(2)) {
                    if let Some(p) = resolve_js(rel, m.as_str(), exists, cfg) {
                        info.imports.insert(p);
                    }
                }
            }
            for c in r.js_require.captures_iter(content) {
                if let Some(p) = resolve_js(rel, &c[1], exists, cfg) {
                    info.imports.insert(p);
                }
            }
            for c in r.route.captures_iter(content) {
                if let Some(p) = norm_api(&c[2]) {
                    contract.insert(format!("route {} {}", c[1].to_uppercase(), p));
                    info.api_provided.insert(p);
                }
            }
            if let Some(p) = next_route(rel) {
                contract.extend(next_methods(content).map(|m| format!("route {m} {p}")));
                info.api_provided.insert(p);
            }
            for c in r.used.captures_iter(content) {
                if let Some(p) = norm_api(&c[1]) {
                    if !info.api_provided.contains(&p) {
                        info.api_used.insert(p);
                    }
                }
            }
        }
        "py" => {
            contract.extend(py_exports(content));
            for c in r.py_from.captures_iter(content) {
                let names: Vec<&str> = c[3].split(',').map(|n| n.trim()).filter(|n| !n.is_empty()).collect();
                info.imports.extend(resolve_py(rel, &c[1], &c[2], &names, exists, cfg).into_iter().map(|x| x.0));
            }
            for c in r.py_import.captures_iter(content) {
                info.imports.extend(resolve_py(rel, "", &c[1], &[], exists, cfg).into_iter().map(|x| x.0));
            }
            for c in r.py_route.captures_iter(content) {
                if let Some(p) = norm_api(&c[2]) {
                    contract.insert(format!("route {} {}", c[1].to_uppercase(), p));
                    info.api_provided.insert(p);
                }
            }
            for c in r.py_used.captures_iter(content) {
                if let Some(p) = norm_api(&c[1]) {
                    info.api_used.insert(p);
                }
            }
        }
        "rs" => {
            contract.extend(rs_exports(content));
            if let Some(root) = rs_crate_root(rel, exists) {
                let find = |base: &str, path: &str| {
                    let path: Vec<String> = std::iter::once(base).chain(path.split("::").map(|x| x.trim())).filter(|x| !x.is_empty() && !x.starts_with('{')).map(String::from).collect();
                    resolve_rs(rel, &root, &path, exists).map(|x| x.0)
                };
                info.imports.extend(r.rs_path.captures_iter(content).filter_map(|c| find(&c[1], &c[2])));
                for c in r.rs_group.captures_iter(content) {
                    info.imports.extend(c[2].split(',').filter_map(|item| find(&c[1], item)));
                }
            }
        }
        "go" => contract.extend(go_exports(content)),
        _ => {}
    }
    info.imports.remove(rel);
    if !contract.is_empty() {
        let joined: Vec<&str> = contract.iter().map(|s| s.as_str()).collect();
        info.contract = Some(hash_hex(joined.join("\n").as_bytes()));
    }
    // (the contract above tells a changed value from the same one, without showing it)
    info.exports = contract.iter().map(|l| crate::secrets::redact_signature(l)).collect();
    info
}
