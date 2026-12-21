//! What a change to a file's public API asks of the code that uses it.

/// The part of an export that says which one it is: `export interface User { … }` → `interface User`.
fn name(line: &str) -> &str {
    line.split(['(', '{', '<', '=', ':']).next().unwrap_or(line).trim()
}

/// The fields of a shape (`interface`, `type`), as written; None for anything else.
fn shape(line: &str) -> Option<Vec<&str>> {
    let l = line.trim_start_matches("export ").trim_start_matches("default ").trim_start_matches("declare ");
    if !l.starts_with("interface ") && !l.starts_with("type ") {
        return None;
    }
    let inner = l.split_once('{')?.1.trim_end().strip_suffix('}')?;
    // a nested shape is not taken apart
    (!inner.contains(['{', '}', '('])).then(|| inner.split([';', ',']).map(|f| f.trim()).filter(|f| !f.is_empty()).collect())
}

fn optional(field: &str) -> bool {
    field.split(':').next().unwrap_or("").trim_end().ends_with('?')
}

/// A field a record of a Python class now has (`class User.tenant: str`), on a class that was there
/// before: whoever builds one must give it, unless it may be left out.
fn required_field(line: &str, added: &[String]) -> bool {
    let Some((class, field)) = line.strip_prefix("class ").and_then(|l| l.split_once('.')) else { return false };
    let Some((attr, ty)) = field.split_once(':') else { return false };
    if attr.contains('(') || ty.contains("None") || ty.contains("Optional") {
        return false;
    }
    !added.iter().any(|a| a.strip_prefix("class ").map(|a| !a.contains('.') && name(a) == class).unwrap_or(false))
}

/// Whether code that worked with the old API works with the new one as it is: exports, routes and
/// members were only added, and a type gained only fields that may be left out. When in doubt, no.
pub fn asks_nothing(removed: &[String], added: &[String]) -> bool {
    if added.is_empty() || added.iter().any(|a| required_field(a, added)) {
        return false;
    }
    removed.iter().all(|r| {
        let mut after = added.iter().filter(|a| name(a) == name(r));
        let (Some(a), None) = (after.next(), after.next()) else { return false };
        match (shape(r), shape(a)) {
            (Some(before), Some(after)) => before.iter().all(|f| after.contains(f)) && after.iter().all(|f| before.contains(f) || optional(f)),
            _ => false,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::asks_nothing;

    fn nothing(removed: &[&str], added: &[&str]) -> bool {
        let v = |x: &[&str]| x.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        asks_nothing(&v(removed), &v(added))
    }

    #[test]
    fn an_addition_asks_nothing_and_anything_else_may() {
        // more to use, nothing to change
        assert!(nothing(&[], &["export function sub(a, b)"]));
        assert!(nothing(&[], &["route GET /api/users", "export const VERSION"]));
        assert!(nothing(&[], &["export class Session.refresh(token: string): Promise<void>"]));
        assert!(nothing(&["export interface Login { email: string; password: string }"], &["export interface Login { email: string; password: string; otp?: string }"]));
        assert!(nothing(&[], &["class User(BaseModel)", "class User.name: str"]), "a new class with its fields");
        assert!(nothing(&[], &["class User.nick: str | None"]));
        // removed, renamed, or changed in place
        assert!(!nothing(&["export function add(a, b)"], &[]));
        assert!(!nothing(&["export function add(a, b)"], &["export function plus(a, b)"]));
        assert!(!nothing(&["export function add(a, b)"], &["export function add(a, b, c)"]));
        assert!(!nothing(&["export function add(a, b)"], &["export function add(a, b, c)", "export function sub(a, b)"]));
        assert!(!nothing(&["route GET /api/users"], &["route GET /api/v2/users"]));
        // a type gained a field that must be given, lost one, or changed one
        assert!(!nothing(&["export interface Login { email: string }"], &["export interface Login { email: string; tenant: string }"]));
        assert!(!nothing(&["export interface Login { email: string; otp?: string }"], &["export interface Login { email: string }"]));
        assert!(!nothing(&["export interface Login { email: string }"], &["export interface Login { email?: string }"]));
        assert!(!nothing(&["export type Id = string"], &["export type Id = number"]));
        assert!(!nothing(&["pub struct Login { pub email: String }"], &["pub struct Login { pub email: String, pub otp: Option<String> }"]), "every literal of it must name the field");
        assert!(!nothing(&[], &["class Login.tenant: str"]), "a required field of a Python record");
        // a change State cannot spell out
        assert!(!nothing(&[], &[]));
    }
}
