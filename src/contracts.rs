//! What a change to a file's public API asks of the code that uses it.
//!
//! The lines are the export lines of `syntax.rs`, taken apart just far enough to compare them;
//! what a dependent file uses is read off the names in its text. Nothing is compiled: a change
//! that cannot be told apart asks something.

use std::collections::{BTreeMap, BTreeSet};

/// Words before a name that say what kind of thing it is.
const KINDS: &[&str] = &[
    "export", "default", "declare", "async", "abstract", "@abstractmethod", "static", "readonly", "public", "override", "get", "set", "pub", "unsafe", "def", "fn", "func", "function", "function*", "class", "struct", "union", "enum", "trait", "type", "interface", "namespace",
    "module", "const", "let", "var", "macro",
];
const TYPES: &[&str] = &["class", "struct", "union", "enum", "trait", "type", "interface", "namespace", "module"];
/// Stands among the users of a change for the names that came through an `export *` that is gone.
pub const STAR: &str = "*";
/// Stands before a name that a file only puts something in the place of, among those it takes of another:
/// `patch("shop.mail.send")` asks that `send` is there, and nothing of how it is called.
pub const PATCHED: char = '=';
/// Written after a struct that has private fields, and after a trait function that has a body.
const MORE: &str = " { .. }";
/// Written after a Python field that has a default.
const DEFAULT: &str = " = ...";

/// An export line taken apart: `export class Db.open(url: string): Db`.
struct Line<'a> {
    /// what it is a member of: (`class`, `Db`)
    owner: Option<(&'a str, &'a str)>,
    /// the words before the name
    kind: Vec<&'a str>,
    /// `open`
    name: &'a str,
    /// `(url: string): Db`
    rest: &'a str,
    /// importers name it `default`: `export default function load()`
    default: bool,
    /// the line does not say which names it stands for (`module.exports = …`), or only the file it names
    /// does (`export * from …`)
    unnamed: bool,
    /// it is in a module inside the file (`inner::pub fn f`), and that module is what others import
    inner: bool,
    /// a field of a Python class
    record: bool,
}

fn word(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// The words of a piece of a line.
pub fn words(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c| !word(c)).filter(|w| !w.is_empty())
}

/// `store::Page<T>` → `Page`.
fn base(ty: &str) -> &str {
    let t = ty.split('<').next().unwrap_or(ty);
    t.rsplit("::").next().unwrap_or(t).trim()
}

/// A name at the start of `s`, and what follows it.
fn named(s: &str) -> (&str, &str) {
    s.split_at(s.find(|c| !word(c)).unwrap_or(s.len()))
}

fn parse(line: &str) -> Line<'_> {
    let (mut l, mut owner, mut kind) = (line, None, Vec::new());
    // `inner::pub fn f`, `a::b::pub struct S`
    let mut inner = false;
    while let Some((_, rest)) = l.split_once("::").filter(|(m, _)| m.chars().all(word)) {
        (l, inner) = (rest, true);
    }
    // `impl Engine: pub fn commit(…)`, `trait Store: fn get(…)`
    if let Some((of, m)) = l.split_once(": ") {
        if let Some((k @ ("impl" | "trait"), t)) = of.split_once(' ') {
            (owner, l) = (Some((k, base(t))), m);
        }
    }
    while let Some((w, rest)) = l.split_once(' ') {
        let (t, after) = named(rest);
        if let Some(m) = after.strip_prefix('.').or_else(|| after.strip_prefix(" struct.")).filter(|_| matches!(w, "class" | "struct" | "type" | "const" | "let" | "var")) {
            // `class Db.open(…)`, `struct Login.email: …`, Go: `type Login struct.Email …`, the
            // key of an exported object: `const users.load(…)`
            (owner, l) = (Some((w, t)), m);
        } else if let Some((receiver, m)) = rest.strip_prefix('(').and_then(|r| r.split_once(") ")).filter(|_| w == "func") {
            (owner, l) = (Some(("func", base(receiver.rsplit([' ', '*']).next().unwrap_or("")))), m);
        } else if KINDS.contains(&w) || w.starts_with("pub(") {
            kind.push(w);
            l = rest;
        } else {
            break;
        }
    }
    // `export default.load(id)`: a key of the object that is exported
    if let Some(key) = l.strip_prefix("default.").filter(|_| kind == ["export"]) {
        (owner, l) = (Some(("const", "default")), key);
    }
    // `export * as ui from ./ui`
    l = l.strip_prefix("* as ").map_or(l, |ns| named(ns).0);
    let whole = l == "module.exports" || l.starts_with("module.exports =");
    l = l.strip_prefix("module.exports.").or_else(|| l.strip_prefix("exports.")).unwrap_or(l);
    let (mut name, mut rest) = named(l);
    let variable = |k: &str| matches!(k, "const" | "let" | "var");
    if let Some(value) = rest.strip_prefix(" = ").filter(|_| kind.last().is_some_and(|k| variable(k)) || owner.is_some_and(|(k, _)| k == "class" || variable(k))) {
        // `const f = async (a) => …` is `async function f(a)`, and in a class a method
        let (is_async, function) = value.strip_prefix("async ").map_or((false, value), |f| (true, f));
        if function.starts_with(['(', '<']) {
            let of_its_own = owner.is_none().then(|| kind.pop()).is_some();
            kind.extend(is_async.then_some("async").into_iter().chain(of_its_own.then_some("function")));
            rest = function;
        }
    } else if kind.last() == Some(&"type") && rest.starts_with(" = {") && bracket(rest, '{').is_some_and(|(_, _, tail)| tail.is_empty()) {
        // `type L = { … }` is `interface L { … }`
        kind.pop();
        kind.push("interface");
        rest = &rest[2..];
    }
    let default = owner.is_none() && (name == "default" || kind.contains(&"default"));
    if default && !kind.iter().any(|k| TYPES.contains(k)) {
        // (`export default load`, imported here: which one it is)
        (name, rest) = ("default", if rest.is_empty() && name != "default" { l } else { rest });
    }
    let unnamed = whole || name.is_empty() || line.starts_with("api#");
    let record = line.starts_with("class ") && rest.starts_with(':');
    Line { owner, kind, name, rest, default, unnamed, inner, record }
}

impl Line<'_> {
    fn is_type(&self) -> bool {
        self.kind.iter().any(|k| TYPES.contains(k))
    }

    /// Whether who uses it has imported it by its name.
    fn exported(&self) -> bool {
        self.owner.is_none() && !self.inner
    }

    fn constructor(&self) -> bool {
        self.owner.is_some() && matches!(self.name, "constructor" | "__init__")
    }

    fn callable(&self) -> bool {
        let typed = self.kind.contains(&"pub") || self.owner.is_some_and(|(k, _)| !matches!(k, "class" | "const" | "let" | "var"));
        self.kind.iter().any(|k| matches!(*k, "def" | "fn" | "func" | "function" | "function*")) || !typed && self.rest.contains('(') && !self.rest.starts_with(" (=")
    }

    fn is_abstract(&self) -> bool {
        self.kind.iter().any(|k| matches!(*k, "abstract" | "@abstractmethod"))
    }

    fn same_thing(&self, o: &Line) -> bool {
        self.owner == o.owner && self.name == o.name && self.is_type() == o.is_type()
    }

    /// What shows in a text that it uses this, or in its imports.
    fn users(&self) -> Vec<String> {
        if self.unnamed { vec![] } else { vec![if self.default { "default" } else { self.name }.to_string()] }
    }

    /// Whether the words before the name promise all that those of `old` did: the same words, but
    /// that `pub(crate)` became `pub`, `abstract` went, or a function of Rust is `const` now.
    fn as_open_as(&self, old: &Line) -> bool {
        let public = self.kind.contains(&"pub");
        let promised = |k: &&&str| self.kind.contains(*k) || !matches!(**k, "abstract" | "@abstractmethod");
        let more = |k: &str| k == "const" && self.kind.contains(&"fn") && !old.kind.contains(&"const");
        old.kind.iter().filter(promised).map(|k| if public && k.starts_with("pub") { "pub" } else { k }).eq(self.kind.iter().copied().filter(|k| !more(k)))
    }
}

/// The characters of `s` outside quotes, each with how many brackets it stands in (a bracket
/// itself stands outside).
fn outside(s: &str) -> impl Iterator<Item = (usize, char, usize)> + '_ {
    let (mut depth, mut quote, mut prev) = (0usize, None, ' ');
    s.char_indices().filter_map(move |(i, c)| {
        let before = std::mem::replace(&mut prev, c);
        if let Some(q) = quote {
            if c == q && before != '\\' {
                quote = None;
            }
            return None;
        }
        if matches!(c, '"' | '`') || c == '\'' && !matches!(before, '&' | '<' | '+') {
            // (not the apostrophe of a Rust lifetime)
            quote = Some(c);
            return None;
        }
        let closes = matches!(c, ')' | ']' | '}') || c == '>' && !matches!(before, '=' | '-');
        depth -= (closes && depth > 0) as usize;
        let at = depth;
        depth += matches!(c, '(' | '[' | '{' | '<') as usize;
        Some((i, c, at))
    })
}

/// `s` cut at the separators that stand outside brackets and quotes.
fn split<'a>(s: &'a str, at: &[char]) -> Vec<&'a str> {
    let (mut out, mut from) = (Vec::new(), 0);
    for (i, c, depth) in outside(s) {
        if depth == 0 && at.contains(&c) {
            out.push(s[from..i].trim());
            from = i + 1;
        }
    }
    out.push(s[from..].trim());
    out.retain(|p| !p.is_empty());
    out
}

/// The first `(…)` or `{…}` of `s`: what is before it, inside it, after it.
fn bracket(s: &str, open: char) -> Option<(&str, &str, &str)> {
    let mut chars = outside(s).skip_while(|(_, c, _)| *c != open);
    let (from, _, at) = chars.next()?;
    let (to, ..) = chars.find(|(_, c, depth)| *depth == at && matches!(c, ')' | '}' | ']'))?;
    Some((&s[..from], &s[from + 1..to], &s[to + 1..]))
}

/// A field of a shape or a parameter: its name, its type (empty if not given), and whether it may
/// be left out.
struct Part<'a> {
    name: &'a str,
    ty: &'a str,
    optional: bool,
}

fn part(mut p: &str) -> Part<'_> {
    // `#[serde(default)] Gone { at: u64 }`: an attribute is not part of it
    while let Some((_, rest)) = p.strip_prefix("#[").and_then(|p| p.split_once("] ")) {
        p = rest;
    }
    let sees: Vec<_> = outside(p).collect();
    let default = sees.iter().find(|(i, c, d)| *d == 0 && *c == '=' && !p[i + 1..].starts_with('>')).map(|(i, ..)| *i);
    let p = p[..default.unwrap_or(p.len())].trim();
    // a type starts at `:`, a method's at its parameters, an enum variant's at its fields
    let cut = sees.iter().find(|(i, c, d)| *d == 0 && *i > 0 && matches!(c, ':' | '(' | '{')).map(|(i, ..)| *i).unwrap_or(p.len()).min(p.len());
    let (name, ty) = p.split_at(cut);
    let name = ["private ", "protected ", "public ", "readonly ", "mut "].iter().fold(name.trim(), |n, w| n.strip_prefix(w).unwrap_or(n));
    let optional = default.is_some() || name.ends_with('?') || name.starts_with("...") || name.starts_with('*') || name == "/" || name.contains(" ...");
    Part { name: name.trim_end_matches('?'), ty: ty.trim_start_matches(':').trim(), optional }
}

/// The pieces of a type as it is written: names, each with the path in front of it, and what stands
/// between them.
fn pieces(mut s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    while let Some(c) = s.chars().next() {
        let mut end = named(s).0.len().max(c.len_utf8());
        while let Some(more) = s[end..].strip_prefix("::").filter(|r| word(c) && r.starts_with(char::is_alphabetic)) {
            end = s.len() - more.len() + named(more).0.len();
        }
        out.push(&s[..end]);
        s = &s[end..];
    }
    out
}

/// A Python type as it is written since 3.10: `Optional[X]` → `X | None`, `typing.List[X]` → `list[X]`.
fn modern(ty: &str) -> String {
    let mut s = ty.replace("typing.", "");
    let mut at = 0;
    while let Some(i) = s[at..].find('[').map(|i| at + i) {
        let from = s[..i].rfind(|c| !word(c) && c != '.').map_or(0, |b| b + s[b..].chars().next().map_or(1, char::len_utf8));
        let inner = bracket(&s[i..], '[').map(|(_, inner, _)| inner);
        let new = match (&s[from..i], inner) {
            (w @ ("List" | "Dict" | "Set" | "Tuple" | "FrozenSet" | "Type"), _) => Some((i, w.to_lowercase())),
            ("Optional", Some(x)) => Some((i + x.len() + 2, format!("{x} | None"))),
            ("Union", Some(x)) => Some((i + x.len() + 2, split(x, &[',']).join(" | "))),
            _ => None,
        };
        match new {
            Some((to, new)) => {
                s.replace_range(from..to, &new);
                at = from;
            }
            None => at = i + 1,
        }
    }
    s
}

/// Whether two types are written the same, or one with the path in front of a name that the other
/// has imported: `serde_json::Value`, `Value`. (Of `Error` and `Result` every other module has its own.
/// And a dot says less: `time.Duration` and `Duration` are two types in Go, `React.MouseEvent` and
/// `MouseEvent` in TypeScript, `'user.created'` and `'created'` two texts.)
fn same_type(old: &str, new: &str) -> bool {
    let longer = |a: &str, b: &str| a.strip_suffix(b).is_some_and(|path| path.ends_with("::")) && !matches!(b, "Error" | "Result");
    if old == new || old.contains('[') && modern(old) == modern(new) {
        return true;
    }
    let (o, n) = (pieces(old), pieces(new));
    o.len() == n.len() && o.iter().zip(&n).all(|(o, n)| o == n || longer(o, n) || longer(n, o))
}

/// Whether what fitted the type `old` fits `new`: the same, or a shape that gained optional fields.
fn widened(old: &str, new: &str) -> bool {
    same_type(old, new) || matches!((bracket(old, '{'), bracket(new, '{')), (Some(("", o, x)), Some(("", n, y))) if x == y && fields(o, n).is_empty())
}

/// Whether a parameter of the type `new` takes what one of the type `old` took: as wide a type, one more
/// of several (`string`, now `string | null`), a record with another optional field or one that may be
/// left out now, more keys of `Partial<Pick<Song, 'title'>>`.
fn takes_all(old: &str, new: &str) -> bool {
    if widened(old, new) {
        return true;
    }
    let (o, n) = (split(old, &['|']), split(new, &['|']));
    if n.len() > 1 {
        return o.iter().all(|o| n.iter().any(|n| takes_all(o, n)));
    }
    let (o, n) = (split(old, &['&']), split(new, &['&']));
    if n.len() > 1 {
        return o.len() == n.len() && o.iter().zip(&n).all(|(o, n)| takes_all(o, n));
    }
    if let (Some(o), Some(n)) = (within(old, "Partial<Pick<", ">>"), within(new, "Partial<Pick<", ">>")) {
        return matches!((&split(o, &[','])[..], &split(n, &[','])[..]), ([t0, k0], [t1, k1]) if t0 == t1 && takes_all(k0, k1));
    }
    let (Some(("", o, "")), Some(("", n, ""))) = (bracket(old, '{'), bracket(new, '{')) else { return false };
    let parts = |s| -> Vec<Part> { split(s, &[';', ',']).into_iter().map(part).collect() };
    let (o, n) = (parts(o), parts(n));
    let there = |o: &Part| n.iter().any(|n| n.name == o.name && (n.optional || !o.optional) && takes_all(o.ty, n.ty));
    o.iter().all(there) && n.iter().all(|n| n.optional || o.iter().any(|o| o.name == n.name))
}

/// What stands between these two in `s`.
fn within<'a>(s: &'a str, before: &str, after: &str) -> Option<&'a str> {
    s.strip_prefix(before)?.strip_suffix(after)
}

/// Whether who took the result `old` can take `new`: the same, a record that has more, or something where
/// there was nothing.
fn gives_all(old: &str, new: &str) -> bool {
    let (old, new) = (old.trim_start_matches([':', ' ']).trim_start_matches("-> ").trim(), new.trim_start_matches([':', ' ']).trim_start_matches("-> ").trim());
    if let (Some(o), Some(n)) = (within(old, "Promise<", ">"), within(new, "Promise<", ">")) {
        return gives_all(o, n);
    }
    let (o, n) = (split(old, &['|']), split(new, &['|']));
    if o.len() > 1 {
        return n.iter().all(|n| o.iter().any(|o| gives_all(o, n)));
    }
    let more = |(_, what): &(String, What)| matches!(what, What::Give(_));
    matches!(old, "void" | "None") || same_type(old, new) || matches!((bracket(old, '{'), bracket(new, '{')), (Some(("", o, "")), Some(("", n, ""))) if fields(o, n).iter().all(more))
}

/// Whether a type that is one of several may be one more: `'a' | 'b'`, now `'a' | 'b' | 'c'`.
fn one_more(old: &str, new: &str) -> bool {
    let (old, new) = (split(old, &['|']), split(new, &['|']));
    new.len() > old.len() && old.len() > 1 && old.iter().all(|o| new.contains(o))
}

/// The same of what a schema takes: `z.enum(['a', 'b'])`, `z.union([…])`.
fn one_more_of(old: &str, new: &str) -> bool {
    fn list(s: &str) -> Option<(&str, Vec<&str>, &str)> {
        let (before, rest) = s.split_once("([").filter(|(b, _)| matches!(b.trim_start_matches([':', ' ']), "z.enum" | "z.union"))?;
        let (inner, after) = rest.split_once("])")?;
        Some((before, split(inner, &[',']), after))
    }
    matches!((list(old), list(new)), (Some((b0, o, a0)), Some((b1, n, a1))) if (b0, a0) == (b1, a1) && n.len() > o.len() && o.iter().all(|o| n.contains(o)))
}

/// How the fields of a shape changed: (name, what it asks).
fn fields(old: &str, new: &str) -> Vec<(String, What)> {
    let parts = |s| -> Vec<Part> { split(s, &[';', ',']).into_iter().map(part).collect() };
    let (old, new) = (parts(old), parts(new));
    let mut out = Vec::new();
    for o in &old {
        // (of the overloads of a method, the one that is as it was)
        let same = |n: &&Part| n.name == o.name && n.optional == o.optional && widened(o.ty, n.ty);
        match new.iter().find(same).or_else(|| new.iter().find(|n| n.name == o.name)) {
            None => out.push((o.name.to_string(), What::Drop(o.name.to_string()))),
            Some(n) if o.optional && !n.optional => out.push((o.name.to_string(), What::Give(o.name.to_string()))),
            Some(n) if o.optional != n.optional || !widened(o.ty, n.ty) => out.push((o.name.to_string(), What::Fit)),
            _ => {}
        }
    }
    out.extend(new.iter().filter(|n| !n.optional && !old.iter().any(|o| o.name == n.name)).map(|n| (n.name.to_string(), What::Give(n.name.to_string()))));
    out
}

/// Whether a destructured parameter `{ id }` still takes what it took: every key is there, and new
/// ones have a default.
fn same_keys(old: &str, new: &str) -> bool {
    matches!((bracket(old, '{'), bracket(new, '{')), (Some(("", o, "")), Some(("", n, ""))) if fields(o, n).is_empty())
}

/// How many arguments a call of `f(params)` must give, and may give.
fn arity(params: &[&str]) -> What {
    let own = |p: &str| matches!(p, "*" | "/" | "cls") || words(p.split(':').next().unwrap_or("")).last() == Some("self");
    let given: Vec<Part> = params.iter().filter(|p| !own(p)).map(|p| part(p)).collect();
    let open = given.iter().any(|p| p.name.contains("...") || p.name.starts_with('*'));
    What::Call(given.iter().filter(|p| !p.optional).count(), if open { usize::MAX } else { given.len() })
}

/// The parameters of a Go function as `name: type`: of `a, b string` each has the type, and one
/// without a name is its type.
fn go_parameters(params: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    let mut last = "";
    for p in params.iter().rev() {
        let (name, ty) = p.split_once(' ').unwrap_or(if last.is_empty() { ("_", *p) } else { (*p, last) });
        last = if p.contains(' ') { ty } else { last };
        out.push(format!("{}{name}: {ty}", if ty.starts_with("...") { "..." } else { "" }));
    }
    out.reverse();
    out
}

/// What stands around the parameters of a Rust function without the bounds of its type parameters,
/// and those bounds, which it may have here or there: `<T: Clone>`, `where T: Clone`.
fn bounds<'a>(before: &'a str, after: &'a str) -> (Vec<&'a str>, &'a str, BTreeSet<(&'a str, &'a str)>) {
    let (after, last) = after.split_once(" where ").unwrap_or((after, ""));
    let given = split(before.strip_prefix('<').and_then(|b| b.strip_suffix('>')).unwrap_or(before), &[',']);
    let of = |p: &&'a str| p.split_once(": ").map(|(t, b)| split(b, &['+']).into_iter().map(move |b| (t, b)));
    let all = given.iter().filter_map(of).flatten().chain(split(last, &[',']).iter().filter_map(of).flatten()).collect();
    (given.iter().map(|p| p.split(": ").next().unwrap_or(p)).collect(), after, all)
}

/// What a changed parameter list asks of a call: nothing, or something.
fn call(old: &Line, new: &Line) -> Option<What> {
    let (Some((b0, p0, a0)), Some((b1, p1, a1))) = (bracket(old.rest, '('), bracket(new.rest, '(')) else { return Some(What::Fit) };
    let has = |k: &str| old.kind.contains(&k);
    let ((t0, a0, w0), (t1, a1, w1)) = if has("fn") { (bounds(b0, a0), bounds(b1, a1)) } else { ((vec![b0], a0, BTreeSet::new()), (vec![b1], a1, BTreeSet::new())) };
    // a return type written down where there was none, or left to be inferred, changes nothing
    // (and `impl Iterator` that is `Clone`, too, is one still)
    let more = has("fn") && a0.starts_with(" -> impl ") && a1.strip_prefix(a0).is_some_and(|m| m.starts_with(" + "));
    if t0 != t1 || !w1.is_subset(&w0) || !more && !same_type(a0, a1) && (has("fn") || has("func") || !gives_all(a0, a1)) && (has("fn") || has("func") || !a0.trim().is_empty() && !a1.trim().is_empty()) {
        return Some(What::Fit);
    }
    let (mut before, mut after) = (split(p0, &[',']), split(p1, &[',']));
    let go = has("func").then(|| (go_parameters(&before), go_parameters(&after)));
    if let Some((o, n)) = &go {
        (before, after) = (o.iter().map(String::as_str).collect(), n.iter().map(String::as_str).collect());
    }
    if before.last().is_some_and(|l| l.starts_with("**")) && before.last() == after.last() {
        before.pop();
        after.pop();
    }
    // after `*` a caller gives the names: their order says nothing
    let star = |of: &[&str]| of.iter().position(|p| p.starts_with('*')).filter(|_| has("def"));
    if let (Some(i), Some(j)) = (star(&before), star(&after)) {
        let place = |p: &&str| before[i..].iter().position(|o| part(o).name == part(p).name).unwrap_or(usize::MAX);
        let mut named = after.split_off(j);
        named.sort_by_key(place);
        after.append(&mut named);
    }
    let there = |of: &[&str], name: &str| of.iter().any(|p| part(p).name == name);
    let fits = |o: &&str, n: &&str| {
        let (o, n) = (part(o), part(n));
        // the name of a parameter matters where callers may give it, where it says all there is, and
        // where it now stands at another place
        let renamed = !has("def") && !o.ty.is_empty() && !there(&after, o.name) && !there(&before, n.name);
        // (which keys a function takes out of a parameter with a type is its own affair)
        let taken = [&o, &n].iter().all(|p| p.name.starts_with('{') && !p.ty.is_empty());
        let same = o.name == n.name || renamed || taken || same_keys(o.name, n.name);
        same && (o.ty.is_empty() || n.ty.is_empty() || if has("fn") || has("func") { widened(o.ty, n.ty) } else { takes_all(o.ty, n.ty) }) && (n.optional || !o.optional)
    };
    if !before.iter().zip(&after).all(|(o, n)| fits(o, n)) {
        return Some(What::Fit);
    }
    let more = after.get(before.len()..).unwrap_or_default();
    (after.len() < before.len() || more.iter().any(|p| !part(p).optional)).then(|| arity(&after))
}

/// The type a line is about: it declares it, or a member of it.
pub fn type_of(line: &str) -> Option<&str> {
    let l = parse(line);
    l.owner.map(|(_, t)| t).or(l.is_type().then_some(l.name)).filter(|_| route_path(line).is_none())
}

/// Whether two lines are about the same thing: the old and the new version of it.
pub fn same_thing(a: &str, b: &str) -> bool {
    match (route_path(a), route_path(b)) {
        (None, None) => parse(a).same_thing(&parse(b)),
        _ => a.split(':').next() == b.split(':').next(),
    }
}

/// The name of a type written out with its fields, what is written around them, and the fields.
pub fn shape(line: &str) -> Option<(&str, String, Vec<&str>)> {
    let l = parse(line);
    let (head, fields, tail) = bracket(l.rest, '{').filter(|_| l.is_type() && !l.rest.ends_with(MORE))?;
    Some((l.name, format!("{}{head}{{}}{tail}", l.kind.join(" ")), split(fields, &[';', ','])))
}

/// Something a change asks.
#[derive(Clone, Debug, PartialEq)]
pub struct Ask {
    /// Whom: a file with any of these among its `names`. None here: whoever uses the file.
    pub users: Vec<String>,
    pub what: What,
    /// they are exports, which a file has to import; else members, which any object may have, or in a
    /// module inside the file, which is what importers name
    pub exports: bool,
    /// the type it is about: the changed one, or whose member changed
    pub of: Option<String>,
    /// of a route: the method it is about, unless it is served for all of them
    pub method: Option<String>,
    /// what else shows in the text of who has something to do
    pub record: Option<Record>,
    /// for a member of a type: the exports that lead to that type. That a word of a text is the name of
    /// the member says little where the file imports none of these; `.name` does
    pub leads: Vec<String>,
    /// a field or a method of a type, which is not used by the word alone: that stands in a comment, a
    /// text or a name of the file's own
    pub member: Member,
}

/// How a file uses a member of a type, if this is about one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Member {
    No,
    /// `.f`, `T::f` or `T { f }`
    Rust,
    /// these, and where a class has one of its own: `f(`
    Other,
}

/// A field to give to a record, or a variant more of an enum.
#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    /// the exports among `Ask::users`, which an importer names
    pub exports: Vec<String>,
    /// the other fields that the record must have: who only calls something the type leads to has
    /// written the record if it names these, too; else it has it from elsewhere. Of an enum, the
    /// variants there were: who has a branch for each needs one more
    pub others: Vec<String>,
    /// who names the type itself is asked only if it names the others, too
    pub all: bool,
}

impl Ask {
    /// Something asked of whoever has one of these names, wherever from.
    fn of(users: Vec<String>, what: What) -> Ask {
        Ask { users, what, exports: false, of: None, method: None, record: None, leads: vec![], member: Member::No }
    }

    /// No longer to use this export.
    fn dropped(export: &str) -> Ask {
        Ask { exports: true, ..Ask::of(vec![export.to_string()], What::Drop(export.to_string())) }
    }

    /// The route it is about, for `Uses::has`: `/api/users`, or `DELETE /api/users`.
    pub fn route(&self) -> String {
        let path = self.users.first().map(String::as_str).unwrap_or("");
        self.method.as_ref().map(|m| format!("{m} {path}")).unwrap_or(path.to_string())
    }

    /// The path (`mount`) of a router that is not mounted there any more.
    pub fn mounted(&self) -> Option<&str> {
        self.users.first().map(|p| p.as_str()).filter(|p| mount(p).is_some())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum What {
    /// not to use this name any more
    Drop(String),
    /// to give this field or function
    Give(String),
    /// to call it with this many arguments, at least and at most
    Call(usize, usize),
    /// to fit a change that names do not show
    Fit,
}

/// The names that lead to a type: its own, and those of what takes or gives it; `far`: also a type
/// that has it, and what takes or gives that one (`createOrder(o: Order)` to `Order.items: Item[]`).
fn leading_to(ty: &str, now: &[Line], far: bool) -> Vec<String> {
    let mut out: Vec<String> = vec![ty.to_string()];
    let mut met = vec![ty];
    let mut i = 0;
    while let Some(t) = met.get(i).copied().filter(|_| i == 0 || far) {
        for l in now {
            let itself = l.name == t && l.is_type();
            if !itself && !words(l.rest).any(|w| w == t) || l.unnamed || itself && !l.default {
                continue;
            }
            let owner = l.owner.map(|(_, o)| o).filter(|_| far);
            out.extend(l.users().into_iter().chain(owner.map(String::from)));
            met.extend(owner.or(l.is_type().then_some(l.name)).filter(|t| !met.contains(t)));
        }
        i += 1;
    }
    let mut seen = BTreeSet::new();
    out.retain(|n| seen.insert(n.clone()));
    out
}

/// What a class asks of whoever builds one, or one of its subclasses here that has no constructor of
/// its own. A class of another file that extends it is built elsewhere: what that asks of it does
/// not show.
fn to_build(class: &str, now: &[Line], what: What) -> Vec<Ask> {
    let mut all = vec![class];
    let mut i = 0;
    let own = |c: &str| now.iter().any(|l| l.constructor() && l.owner.is_some_and(|(_, o)| o == c));
    while let Some(base) = all.get(i).copied() {
        let subs = now.iter().filter(|l| l.kind.contains(&"class") && words(l.rest).any(|w| w == base));
        let subs: Vec<&str> = subs.map(|l| l.name).filter(|n| !all.contains(n) && !own(n)).collect();
        all.extend(subs);
        i += 1;
    }
    let default = now.iter().any(|l| l.default && all.contains(&l.name));
    let exports = offers(now, class);
    let users = |f: &dyn Fn(&str) -> String| all.iter().map(|t| f(t)).collect();
    let mut asks = vec![Ask { exports, ..Ask::of(users(&|t| format!("{t}(")), what.clone()) }, Ask { exports, ..Ask::of(users(&|t| format!("impl {t}")), What::Fit) }];
    // (an importer gives it a name of its own, which does not show where it is built)
    asks.extend(default.then(|| Ask { exports: true, ..Ask::of(vec!["default".to_string()], what) }));
    asks
}

/// What a line that changed in place asks.
fn changed(old: &Line, new: &Line, now: &[Line]) -> Vec<Ask> {
    let ask = |users: Vec<String>, what: What| vec![Ask::of(users, what)];
    // (whoever names an export has imported it; a member may be another type's)
    let itself = |what: What| vec![Ask { exports: old.exported(), ..Ask::of(old.users(), what) }];
    let (t, fits) = (old.name, new.as_open_as(old));
    if old.is_type() {
        let has = |k: &str| old.kind.contains(&k);
        if fits && has("struct") && (old.rest.strip_suffix(MORE) == Some(new.rest) || new.rest.strip_suffix(MORE) == Some(old.rest)) {
            // its first private field: nobody else can build one now
            return if new.rest.ends_with(MORE) { vec![Ask { exports: old.exported(), ..Ask::of(vec![format!("{t}{{"), format!("{t}{{..")], What::Fit) }] } else { vec![] };
        }
        let shapes = (bracket(old.rest, '{'), bracket(new.rest, '{'));
        return match shapes {
            (Some((h0, o, t0)), Some((h1, n, t1))) if fits && h0 == h1 && t0 == t1 && (has("interface") || has("type") || has("enum")) => {
                let field = |(f, what): (String, What)| match what {
                    What::Drop(_) => ask(vec![f], what),
                    What::Give(_) if !has("enum") => {
                        // (of two that are new, who wrote the record so far names neither)
                        let before: Vec<&str> = split(o, &[';', ',']).into_iter().map(|p| part(p).name).collect();
                        let others: Vec<String> = split(n, &[';', ',']).into_iter().map(part).filter(|p| !p.optional && p.name != f && before.contains(&p.name)).map(|p| p.name.to_string()).collect();
                        let exports = now.iter().filter(|l| l.exported()).flat_map(|l| l.users()).chain([t.to_string()]).collect();
                        // (without another field nothing shows that a file writes the record)
                        let users = leading_to(t, now, !others.is_empty());
                        vec![Ask { record: Some(Record { exports, others, all: false }), ..Ask::of(users, what) }]
                    }
                    _ if has("enum") => {
                        let named = |s| split(s, &[';', ',']).into_iter().map(part);
                        let others = match (named(o).find(|p| p.name == f), named(n).find(|p| p.name == f)) {
                            // one that gained a field: `A { id, .. }` takes it as it is
                            (Some(o), Some(n)) if o.ty.starts_with('{') && matches!((bracket(o.ty, '{'), bracket(n.ty, '{')), (Some(o), Some(n)) if fields(o.1, n.1).iter().all(|(_, w)| matches!(w, What::Give(_)))) => vec![format!("{f}{{")],
                            (Some(_), _) => vec![f],
                            // another one: Rust wants it in a `match` that names them all
                            _ => named(o).map(|p| p.name.to_string()).chain(has("pub").then(|| "match".to_string())).collect(),
                        };
                        vec![Ask { exports: old.exported(), record: Some(Record { exports: vec![], others, all: true }), ..Ask::of(vec![t.to_string()], What::Fit) }]
                    }
                    _ => ask(vec![f], What::Fit),
                };
                fields(o, n).into_iter().flat_map(field).collect()
            }
            // `'a' | 'b'` that may be `'c'` now: who has something for each of them needs one more
            _ if fits && old.rest.starts_with(" = ") && new.rest.starts_with(" = ") && one_more(&old.rest[3..], &new.rest[3..]) => {
                let others = split(&old.rest[3..], &['|']).into_iter().flat_map(|m| words(m.split(['"', '\'']).nth(1).unwrap_or(m)).map(String::from)).collect();
                let exports = now.iter().filter(|l| l.exported()).flat_map(|l| l.users()).chain([t.to_string()]).collect();
                vec![Ask { record: Some(Record { exports, others, all: true }), ..Ask::of(leading_to(t, now, false), What::Fit) }]
            }
            _ => vec![Ask { exports: old.default, ..Ask::of(if old.default { old.users() } else { leading_to(t, now, false) }, What::Fit) }],
        };
    }
    if fits && (same_type(old.rest, new.rest) || new.rest.strip_suffix(MORE) == Some(old.rest) || new.rest.strip_suffix(DEFAULT) == Some(old.rest)) {
        return vec![];
    }
    match old.owner {
        Some(("trait", o)) => ask(vec![t.to_string(), format!("impl {o}")], What::Fit),
        Some((_, c)) if old.rest.strip_suffix(DEFAULT) == Some(new.rest) => to_build(c, now, What::Give(t.to_string())),
        Some((_, c)) if old.constructor() => call(old, new).map(|what| to_build(c, now, what)).unwrap_or_default(),
        _ if !fits => itself(What::Fit),
        // a schema that takes one more
        Some(("const", _)) if one_more_of(old.rest, new.rest) => vec![],
        // (calls of a function are counted; other types may have a method of the same name)
        _ if old.callable() && new.callable() => call(old, new).map(|what| itself(if old.owner.is_none() { what } else { What::Fit })).unwrap_or_default(),
        _ if old.rest.is_empty() || new.rest.is_empty() => vec![],
        _ => itself(What::Fit),
    }
}

/// The method of the route a surface line is about, unless it serves every one of them.
fn route_method(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("route ").or_else(|| line.strip_prefix("answer "))?;
    rest.split(' ').next().filter(|m| !matches!(*m, "ANY" | "*" | "MOUNT"))
}

/// The path of a route a surface line is about: `route GET /api/users/*`, `answer GET /x: …`.
pub fn route_path(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("route ").map(|l| l.split_once(' ')).or_else(|| line.strip_prefix("answer ").map(|l| l.split_once(' ')))??.1;
    Some(rest.split(": ").next().unwrap_or(rest))
}

/// Of the path of a route line, what it says of a router served under a prefix: `/api/users/** =
/// default from server/users.ts` → the prefix, the router's name and its file.
pub fn mount(path: &str) -> Option<(&str, &str, &str)> {
    let (at, (name, from)) = path.split_once("/** = ").and_then(|(at, r)| Some((at, r.split_once(" from ")?)))?;
    Some((at, name, from))
}

/// The names that `pub use model::{A, inner::B as C}` hands on, given what follows `use`: A, C.
fn handed_on(tree: &str) -> Vec<&str> {
    let leaves = tree.split(['{', '}', ',']).map(str::trim).filter(|l| !l.ends_with(['*', ':']));
    leaves.filter_map(|l| words(l).last()).filter(|n| *n != "self").collect()
}

fn lines(of: &[String]) -> Vec<Line<'_>> {
    of.iter().filter(|l| route_path(l).is_none()).map(|l| parse(l)).collect()
}

/// Whether importers name the type `t`: one of these lines declares it, and not in a module inside.
fn offers(of: &[Line], t: &str) -> bool {
    of.iter().any(|l| l.is_type() && l.exported() && l.name == t)
}

/// Whether one of these lines declares the type `t`.
fn declares(of: &[Line], t: &str) -> bool {
    of.iter().any(|l| l.is_type() && l.owner.is_none() && l.name == t)
}

/// Whether a record that zod describes must have this field: `: z.string()`, not `: z.string().optional()`.
fn required(field: &str) -> bool {
    field.starts_with(": z.") && ![".optional()", ".nullish()", ".default(", ".catch(", ".prefault("].iter().any(|o| field.contains(o))
}

/// The lines a change took out and put in, and all there are now.
struct Change<'a> {
    gone: Vec<Line<'a>>,
    new: Vec<Line<'a>>,
    all: Vec<Line<'a>>,
}

impl Change<'_> {
    /// What it asks that the line `old` went, or that another stands in its place.
    fn without(&self, old: &Line) -> Vec<Ask> {
        let mut same = self.new.iter().filter(|a| a.same_thing(old));
        match (same.next(), same.next()) {
            // `pub use model::{A, B}`: what it no longer re-exports
            _ if old.name == "use" => {
                let kept: Vec<&str> = self.new.iter().filter(|a| a.name == "use").flat_map(|a| handed_on(a.rest)).collect();
                handed_on(old.rest).into_iter().filter(|w| !kept.contains(w)).map(Ask::dropped).collect()
            }
            // `export * from './b'`, maybe with another file in its place: who took one of its names
            _ if old.unnamed && old.rest.starts_with("* from ") => vec![Ask { exports: true, ..Ask::of(vec![STAR.to_string()], What::Fit) }],
            (Some(a), None) => changed(old, a, &self.all),
            // the members of a type that is gone go with it
            _ if old.owner.is_some_and(|(_, t)| declares(&self.gone, t) && !declares(&self.new, t)) => vec![],
            // `impl Drop for Engine`
            _ if old.name == "impl" => vec![Ask::of(old.rest.rsplit(' ').take(1).map(|t| base(t).to_string()).collect(), What::Fit)],
            _ if old.constructor() => to_build(old.owner.unwrap_or_default().1, &self.all, What::Fit),
            _ if old.unnamed || old.default => vec![Ask { exports: old.default, ..Ask::of(old.users(), What::Fit) }],
            _ => vec![Ask { exports: old.exported(), ..Ask::dropped(old.name) }],
        }
    }

    /// What it asks that `a` is new: something when it is a member of a type that was there before, and
    /// whoever builds or implements the type must give it.
    fn with(&self, a: &Line) -> Vec<Ask> {
        let Some((of, t)) = a.owner.filter(|(_, t)| !declares(&self.new, t)) else { return vec![] };
        let of_t = |known: &dyn Fn(&Line) -> bool| self.all.iter().any(|l| (l.name == t || l.owner.is_some_and(|(_, o)| o == t)) && known(l));
        let give = What::Give(a.name.to_string());
        let whoever = |user: String, what| vec![Ask { exports: offers(&self.all, t), ..Ask::of(vec![user], what) }];
        match of {
            "struct" if !of_t(&|l| l.is_type() && l.rest.ends_with(MORE)) => whoever(format!("{t}{{"), give),
            "trait" if !a.rest.ends_with(MORE) && (a.callable() || !a.rest.contains(" = ")) => whoever(format!("impl {t}"), give),
            "class" if a.is_abstract() => whoever(format!("impl {t}"), give),
            "class" if a.constructor() => match arity(&split(bracket(a.rest, '(').map(|b| b.1).unwrap_or(""), &[','])) {
                What::Call(0, _) => vec![],
                call => to_build(t, &self.all, call),
            },
            // `export const UserSchema = z.object({ org: z.string() })`: who writes a `User`, the type of it
            "const" if required(a.rest) => {
                let come = |l: &Line| self.new.iter().any(|n| n.same_thing(l)) && !self.gone.iter().any(|g| g.same_thing(l));
                let others: Vec<String> = self.all.iter().filter(|l| l.owner == a.owner && !come(l) && required(l.rest)).map(|l| l.name.to_string()).collect();
                let exports = self.all.iter().filter(|l| l.exported()).flat_map(|l| l.users()).collect();
                let written = !others.is_empty();
                // (who has only the schema reads with it)
                let users = leading_to(t, &self.all, true).into_iter().filter(|u| u != t).collect();
                written.then(|| Ask { record: Some(Record { exports, others, all: true }), ..Ask::of(users, give) }).into_iter().collect()
            }
            // the field of a Python record
            "class" if a.record && !a.rest.ends_with(DEFAULT) && !a.rest.contains("NotRequired") && !of_t(&|l| l.constructor()) => to_build(t, &self.all, give),
            _ => vec![],
        }
    }
}

/// What the change of a file's API asks of code that worked with the old one; `now` is all of the
/// new one. Nothing: exports, routes and members were only added, and what was there takes all it
/// took.
pub fn asks(removed: &[String], added: &[String], now: &[String]) -> Vec<Ask> {
    let mut out: Vec<Ask> = Vec::new();
    for (l, p) in removed.iter().filter_map(|l| Some((l, route_path(l)?))) {
        // (who calls the path with this method is not concerned either when every method is served now)
        let there = || now.iter().chain(added).filter(|a| route_path(a) == Some(p));
        let method = route_method(l).map(String::from);
        let any = || there().any(|a| a.starts_with("route ANY "));
        out.extend(match there().next() {
            None => Some(Ask { method, ..Ask::of(vec![p.to_string()], What::Drop(p.to_string())) }),
            Some(_) if method.is_some() && l.starts_with("route ") && any() => None,
            Some(_) => Some(Ask { method, ..Ask::of(vec![p.to_string()], What::Fit) }),
        });
    }
    let c = Change { gone: lines(removed), new: lines(added), all: lines(now) };
    // each says which type it is about, the one declared in the line or whose member that is
    let about = |line: &Line, asks: Vec<Ask>| {
        let of = line.owner.map(|(_, t)| t).or(line.is_type().then_some(line.name)).map(String::from);
        let (member, name) = (line.owner.is_some_and(|(k, _)| matches!(k, "impl" | "struct")), line.name.to_string());
        asks.into_iter().map(move |a| Ask { of: of.clone(), member: if member && a.users.iter().eq([&name]) { Member::Rust } else { a.member }, ..a })
    };
    // `export { f } from './x'`, `pub use x::f`: it moved, and is here under the same name
    let moved = |n: &str| c.new.iter().any(|a| a.name == n && a.kind == ["export"] && a.rest.is_empty() || a.name == "use" && handed_on(a.rest).contains(&n));
    for old in c.gone.iter().filter(|o| o.owner.is_some() || o.unnamed || !moved(if o.default { "default" } else { o.name })) {
        out.extend(about(old, c.without(old)));
    }
    for a in c.new.iter().filter(|a| !c.gone.iter().any(|g| g.same_thing(a))) {
        out.extend(about(a, c.with(a)));
    }
    // an overload, or a member that another type has too: that a text names it says nothing
    let fields = c.all.iter().filter(|l| l.is_type()).filter_map(|l| bracket(l.rest, '{')).flat_map(|(_, f, _)| split(f, &[';', ','])).map(|f| part(f).name);
    let offered: BTreeSet<&str> = c.all.iter().map(|l| l.name).chain(fields).collect();
    let mut leads: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for a in &mut out {
        if let Some(t) = a.of.clone().filter(|t| !a.exports && a.record.is_none() && a.users.len() == 1 && a.users[0] != *t && a.users[0].chars().all(word) && (offers(&c.all, t) || offers(&c.gone, t))) {
            a.leads = leads.entry(t).or_insert_with_key(|t| leading_to(t, &c.all, true)).clone();
            a.member = if a.member == Member::No { Member::Other } else { a.member };
        }
        if matches!(&a.what, What::Drop(n) if offered.contains(n.as_str())) {
            a.what = What::Fit;
        }
    }
    out
}

/// Whether code that worked with the old API works with the new one as it is.
pub fn asks_nothing(removed: &[String], added: &[String], now: &[String]) -> bool {
    !(removed.is_empty() && added.is_empty()) && asks(removed, added, now).is_empty()
}

/// Whether the record of `t` that begins in `text` takes the fields it does not name from another
/// one (`T { id, ..Default::default() }`): a new field asks nothing of it.
fn takes_the_rest(t: &str, text: &str) -> bool {
    let near = text.char_indices().nth(2_000).map_or(text, |(i, _)| &text[..i]);
    t.starts_with(char::is_uppercase) && near.contains("..") && bracket(near, '{').is_some_and(|(_, fields, _)| split(fields, &[',']).iter().any(|f| f.starts_with("..")))
}

/// The names a file uses: its words, `f(` where one is called or built, `T{` where a record of it
/// is written out (`T{..` where only in part), `impl T` where a type names it as what it implements
/// or extends, and, to tell its own things from others' of the same name, `own f` where it declares
/// one, `.f` where it reaches into something for one (also `card["f"]`), and `{f` where it gives or takes the field of a
/// record, also by a name of its own: `login({ email, password })`, `Login { email, org: 1 }`,
/// `<Card title="a">`, `Card(title="a")`, `"title"`, and where a Python class has a method of the name.
pub fn names(text: &str, found: &mut dyn FnMut(&str)) {
    // the words since `impl` or `class`, and the last word
    let (mut heads, mut last): (Vec<&str>, &str) = (Vec::new(), "");
    // of each bracket that is open, whether a record is written in it; the last character that is no
    // space (`a`: a word); whether a text in double quotes is open on this line (`"{org}"`)
    let (mut open, mut before, mut quoted): (Vec<bool>, char, bool) = (Vec::new(), ' ', false);
    // whether the last word is the name of a type that is declared there
    let mut declared = false;
    // whether nothing but space stands before it on its line (`a: 1, // a comment`, then `f: 2`)
    let mut fresh = true;
    let mut at = 0;
    while let Some(c) = text[at..].chars().next() {
        let (w, _) = named(&text[at..]);
        if w.is_empty() {
            at += c.len_utf8();
            let class = heads.first() == Some(&"class");
            if matches!(c, '{' | ';' | '=') || class && c == ':' {
                heads.drain(..).skip(1).filter(|_| class).for_each(|h| found(&format!("impl {h}")));
            }
            match c {
                '{' => open.push(!quoted && match before {
                    'a' => last.starts_with(char::is_uppercase) && !declared || matches!(last, "return" | "const" | "let" | "var"),
                    // (not `value={email}` of JSX)
                    '=' => !text[..at - 1].ends_with('='),
                    b => matches!(b, '(' | ',' | ':' | '[' | '?'),
                }),
                '(' | '[' => open.push(false),
                ')' | ']' | '}' => drop(open.pop()),
                '"' => quoted = !quoted && !text[..at - 1].ends_with('\\') || quoted && text[..at - 1].ends_with('\\'),
                '\n' => quoted = false,
                _ => {}
            }
            before = if c.is_whitespace() { before } else { c };
            fresh = c == '\n' || fresh && c.is_whitespace();
            continue;
        }
        at += w.len();
        found(w);
        // (`Login { org: 1 }` gives it as much)
        let (left, right) = (text[..at - w.len()].chars().next_back().unwrap_or(' '), text[at..].chars().next().unwrap_or(' '));
        let named_in_text = matches!(left, '"' | '\'') && left == right;
        // (`item["title"]`, `item.get("title")`: as good as `item.title`)
        let of = text[..at - w.len()].strip_suffix(left).filter(|_| named_in_text).unwrap_or("");
        if of.ends_with(".get(") || of.strip_suffix('[').is_some_and(|o| o.ends_with(|c: char| word(c) || matches!(c, ')' | ']'))) {
            found(&format!(".{w}"));
        }
        let set = right == '=' && matches!(left, ' ' | '\n' | '\t' | '(') && !text[at..].starts_with("==") && !text[at..].starts_with("=>");
        if (matches!(before, '{' | ',') || fresh) && open.last() == Some(&true) && text[at..].trim_start().starts_with([',', '}', ':']) || named_in_text || set || ["(self", "(cls"].iter().any(|m| text[at..].starts_with(m)) {
            found(&format!("{{{w}"));
        }
        (before, fresh) = ('a', false);
        if matches!(w, "impl" | "class" | "interface") && heads.is_empty() {
            heads.push(if w == "impl" { w } else { "class" });
        } else if w == "for" && heads.first() == Some(&"impl") {
            heads.drain(..).skip(1).for_each(|h| found(&format!("impl {h}")));
        } else if !heads.is_empty() {
            heads.push(w);
        }
        let next = text[at..].trim_start_matches(' ').chars().next();
        if w == "as" && text[..at - 2].trim_end().ends_with(last) {
            // `Db as Store`: built or extended under the other name
            [format!("{last}("), format!("{last}{{"), format!("impl {last}")].iter().for_each(|n| found(n));
        } else if text[..at - w.len()].trim_end_matches(|c| word(c) || c == '.').ends_with("new ") {
            found(&format!("{w}(")); // `new Db<string>(…)`, `new Db;`
        }
        // not where it is declared: `fn f(`, `struct T {`, `impl T {`, `-> T {`
        let before = text[..at - w.len()].trim_end_matches(|c| word(c) || c == ':').trim_end();
        let after = |k: &[&str]| k.contains(&last) && text[..at - w.len()].trim_end().ends_with(last);
        declared = after(&["class", "struct", "enum", "trait", "union", "interface", "type"]);
        let own = after(&["fn", "def", "func", "function", "class", "struct", "enum", "trait", "union", "interface"]);
        if own || after(&["let", "const", "var", "mut", "type"]) {
            found(&format!("own {w}"));
        } else if text[..at - w.len()].ends_with(['.', ':']) {
            found(&format!(".{w}"));
        }
        let declares = own || next == Some('{') && (last == "impl" || last == "for" || before.ends_with("->"));
        if let Some(open @ ('(' | '{')) = next.filter(|_| !declares) {
            let rest = if open == '{' && takes_the_rest(w, &text[at..]) { ".." } else { "" };
            found(&format!("{w}{open}{rest}"));
        }
        last = w;
    }
}

/// How a file that depends on the changed one uses it.
pub struct Uses<'a> {
    /// whether it has a name (see `names`), or calls a path (`/api/users`, `DELETE /api/users`)
    pub has: &'a dyn Fn(&str) -> bool,
    /// whether it imports this export of the changed file; None when its imports do not say
    pub takes: &'a dyn Fn(&str) -> Option<bool>,
    /// it imports the changed file; else it is linked in a way its names need not show
    pub imports: bool,
}

impl Uses<'_> {
    /// Whether it uses this name of another file: not one it has itself, unless it reaches for it.
    fn uses(&self, n: &str) -> bool {
        (self.has)(n) && (!(self.has)(&format!("own {n}")) || [".", "{"].iter().any(|how| (self.has)(&format!("{how}{n}"))))
    }

    /// Whether it uses the name `n` of what `a` is about, maybe in the way `n` says (`User{`): a word
    /// of its text that it imports from another file, or never imported, is no export of the changed one.
    fn uses_of(&self, a: &Ask, n: &str) -> bool {
        if n.starts_with('/') {
            return self.uses(&a.route());
        }
        if a.member != Member::No {
            return [".", "{"].iter().any(|how| (self.has)(&format!("{how}{n}"))) || a.member == Member::Other && (self.has)(&format!("{n}(")) && !(self.has)(&format!("own {n}"));
        }
        let name = if n == STAR { n } else { n.trim_start_matches("impl ").trim_end_matches(|c| !word(c)) };
        if matches!(a.what, What::Drop(_)) && a.exports && (self.takes)(&format!("{}{n}", PATCHED)) == Some(true) {
            return true;
        }
        let export = a.exports || a.record.as_ref().is_some_and(|r| r.exports.iter().any(|e| e == name));
        match export.then(|| (self.takes)(name)).flatten() {
            Some(takes) if !takes || n == name => takes,
            // (no words of an importer's text)
            _ => matches!(n, "default" | STAR) || self.uses(n),
        }
    }

    fn concerned(&self, a: &Ask) -> bool {
        let [first, rest @ ..] = &a.users[..] else { return true };
        let writes = || a.record.as_ref().is_none_or(|r| r.others.iter().all(|f| (self.has)(f)));
        // (one that names some of the other fields, and not all, reads a record and writes none)
        let reads = |r: &Record| matches!(a.what, What::Give(_)) && r.others.iter().any(|f| (self.has)(f)) && !writes();
        let by_name = a.record.as_ref().is_none_or(|r| !r.all && !reads(r));
        let has_it = || a.leads.is_empty() || (self.has)(&format!(".{first}")) || a.leads.iter().any(|e| (self.takes)(e) != Some(false));
        !self.imports && !first.starts_with('/') || has_it() && self.uses_of(a, first) && (by_name || writes()) || rest.iter().any(|u| self.uses_of(a, u)) && writes()
    }
}

/// What of `asks` is asked of this very file, as far as the names in it show.
pub fn concerning(mut asks: Vec<Ask>, uses: &Uses) -> Vec<Ask> {
    asks.retain(|a| uses.concerned(a));
    asks
}

/// What of `asks` is asked of a file that has the changed type only from the file `between`, whose
/// surface names it: `now` is the surface of the changed file, `has` the names of the text (`names`).
/// Nothing in such a file says which type it handles, so only what shows counts: it reaches for a
/// member that changed (`current().name`), or it writes the type out for a function that takes one
/// (`save({ id: 1, name })`), all its other required fields by name, and one more is required now.
pub fn of_type_between(mut asks: Vec<Ask>, now: &[String], between: &[&String], has: &dyn Fn(&str) -> bool) -> Vec<Ask> {
    let writes = |t: &str, field: &str| {
        let takes = |l: &&&String| bracket(parse(l).rest, '(').is_some_and(|(_, params, _)| words(params).any(|w| w == t));
        let called = between.iter().filter(takes).any(|l| has(&format!("{}(", parse(l).name)));
        let fields = now.iter().filter_map(|l| shape(l)).find(|s| s.0 == t).map(|s| s.2).unwrap_or_default();
        let mut others = fields.into_iter().map(part).filter(|p| !p.optional && p.name != field).peekable();
        called && others.peek().is_some() && others.all(|p| has(p.name) && !has(&format!(".{}", p.name)))
    };
    asks.retain(|a| match (&a.what, a.users.as_slice()) {
        (What::Give(field), [t, ..]) => writes(t, field),
        // (one of that name in the file between is as likely the one that is meant)
        (_, [member]) => has(&format!(".{member}")) && !between.iter().any(|l| parse(l).name == member),
        _ => false,
    });
    asks
}

/// The fields of a type, wherever its surface has them, and whether each may be left out.
fn fields_of(t: &str, now: &[String]) -> Vec<(String, bool)> {
    let written = now.iter().filter_map(|l| shape(l)).filter(|s| s.0 == t).flat_map(|s| s.2).map(|f| (part(f).name.to_string(), part(f).optional));
    let own = now.iter().map(|l| parse(l)).filter(|l| l.owner.is_some_and(|(_, o)| o == t) && !l.callable());
    written.chain(own.map(|l| (l.name.to_string(), l.rest.starts_with('?') || l.rest.ends_with(DEFAULT) || l.rest.contains("NotRequired")))).collect()
}

/// Whether a change of a type is asked of a file that calls a route which `takes` and `gives` these
/// types, as far as its text shows, which `has` names. Such a file imports nothing: of a type the route
/// takes, it gives every other required field by name and one more is required now, or it names a field
/// that is gone or changed; of one the route sends back, it reaches for such a field (`user.name`).
pub fn of_route(a: &Ask, takes: &BTreeSet<String>, gives: &BTreeSet<String>, now: &[String], has: &dyn Fn(&str) -> bool) -> bool {
    let Some(t) = &a.of else { return false };
    let (takes, gives) = (takes.contains(t), gives.contains(t));
    match (&a.what, a.users.as_slice()) {
        (What::Give(new), _) if takes => {
            let mut others = fields_of(t, now).into_iter().filter(|(f, optional)| !optional && f != new).peekable();
            others.peek().is_some() && others.all(|(f, _)| has(&f))
        }
        (What::Drop(_) | What::Fit, [f]) if f.chars().all(word) && f != t => {
            // (one that may be left out now is still welcome)
            let welcome = a.what == What::Fit && fields_of(t, now).contains(&(f.clone(), true));
            takes && !welcome && has(f) || gives && has(&format!(".{f}"))
        }
        _ => false,
    }
}

/// Whether a file's text can show that it was adapted.
pub fn can_check(asks: &[Ask]) -> bool {
    let nameless = |a: &Ask| a.users.iter().all(|u| u == "default");
    asks.iter().any(|a| a.what != What::Fit && !(nameless(a) && matches!(a.what, What::Call(..))))
}

/// Whether the field or method of a type has another type now, and who uses it is asked to fit that. No
/// text shows that it was done, but the copy that comes to have both shows that the two have met.
pub fn retyped(asks: &[Ask]) -> bool {
    asks.iter().any(|a| a.what == What::Fit && !a.exports && a.of.as_ref().is_some_and(|t| a.users.iter().any(|u| u != t && u.chars().all(word))))
}

/// The numbers of arguments `f` is called with in a text; None when that does not show.
fn calls(text: &str, f: &str) -> Option<Vec<usize>> {
    // (`socket.send(…)` may be another's: it counts only where nothing else is called so)
    let (mut own, mut others) = (Vec::new(), Vec::new());
    for (i, _) in text.match_indices(f) {
        let (before, after) = (&text[..i], text[i + f.len()..].trim_start_matches(' '));
        let declared = ["function", "def", "fn", "func"].iter().any(|k| before.trim_end().ends_with(k));
        if before.ends_with(word) || !after.starts_with('(') || declared {
            continue;
        }
        let (_, args, then) = bracket(after, '(')?;
        // `async send(to: string): Promise<void> {`: a method of the same name is declared
        let mut line = before.rsplit('\n').next().unwrap_or("").split_whitespace();
        if then.trim_start_matches(' ').starts_with(['{', ':']) && line.all(|w| KINDS.contains(&w) || matches!(w, "private" | "protected")) {
            continue;
        }
        let args = split(args, &[',']);
        if args.iter().any(|a| a.starts_with("...") || a.starts_with('*') || a.ends_with("...")) {
            return None;
        }
        if before.ends_with('.') { &mut others } else { &mut own }.push(args.len());
    }
    Some(if own.is_empty() { others } else { own })
}

/// Check a dependent file's text against what a change asks: (verdict, evidence).
pub fn check(asks: &[Ask], text: &str, uses: &Uses) -> (String, String) {
    let (mut wrong, mut unknown, mut right, mut apart) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    let has = |n: &str| (uses.has)(n);
    // (a mounted router without where it comes from)
    let brief = |n: &str| n.split(" = ").next().unwrap_or(n).to_string();
    for a in asks {
        let (verb, user) = match a.users.first().map(|u| u.as_str()).unwrap_or("") {
            "default" | STAR => ("use", ""),
            u if u.starts_with("impl ") => ("implement", &u[5..]),
            u if u.ends_with(['(', '{']) => ("build", &u[..u.len() - 1]),
            u if u.ends_with("{..") => ("build", &u[..u.len() - 3]),
            u => ("use", u),
        };
        match &a.what {
            What::Drop(n) if uses.uses_of(a, n) => wrong.insert(format!("still uses `{}`", brief(n))),
            What::Drop(n) => right.insert(format!("no longer uses `{}`", brief(n))),
            _ if !uses.concerned(a) => apart.insert(if user.is_empty() { "does not use what changed".to_string() } else { format!("does not {verb} `{user}`") }),
            What::Give(n) if has(n) => right.insert(format!("now uses `{n}`")),
            What::Give(n) => wrong.insert(format!("does not use `{n}` yet")),
            What::Call(min, max) if !user.is_empty() => match calls(text, user) {
                Some(all) if !all.is_empty() => match all.iter().find(|n| *n < min || *n > max) {
                    Some(n) => wrong.insert(format!("calls `{user}` with {n} argument{}, and it takes {min}", if *n == 1 { "" } else { "s" })),
                    None => right.insert(format!("calls `{user}` with the arguments it takes")),
                },
                _ => unknown.insert(format!("uses `{user}`, which takes other arguments now")),
            },
            _ => unknown.insert(if user.is_empty() { "the change has no name to look for".to_string() } else { format!("uses `{user}`, which changed in a way names do not show") }),
        };
    }
    let (verdict, why) = if !wrong.is_empty() {
        ("missing", wrong)
    } else if !unknown.is_empty() {
        ("unknown", unknown)
    } else {
        ("ok", if right.is_empty() { apart } else { right })
    };
    (verdict.into(), if asks.is_empty() { "the change asks nothing of it".into() } else { why.into_iter().collect::<Vec<_>>().join("; ") })
}
