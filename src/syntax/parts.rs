//! What a version of a file is made of, seen by who may meet it: its functions (by the prints of
//! `functions.rs`), what else it declares, and every name its code uses, line by line. `light.rs` holds
//! two changes of one repository against each other with it.
//!
//! A name that a function makes itself (a parameter, a variable) is not one it uses. What stands in
//! comments, docstrings and strings counts for nothing, except a dotted path in a string
//! (`patch("shop.net.retry")`).

use super::functions::{binding, docstring, function_at, has_code, is, scope_of, table};
use super::*;
use crate::index::fnv64;
use std::collections::HashSet;
use std::sync::Arc;

/// What is declared beside the bodies of functions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    /// what stands before a function's name and around it: `async`, decorators, attributes, the overloads
    Head,
    /// a class, struct, enum, trait, interface or alias, without the functions in it
    Type,
    /// `impl Trait for Type`, without its functions
    Impl,
    /// a constant or variable of the file, a macro
    Value,
}

#[derive(Clone, Debug)]
pub struct Use {
    pub name: Arc<str>,
    /// behind a dot, or as the name of an argument or a field: `.name`, `name=1`, `{ name }`
    pub member: bool,
    /// counted from 1
    pub line: u32,
    /// the outermost function or type it stands in; empty: none
    pub holder: Arc<str>,
}

#[derive(Debug, Default)]
pub struct Parts {
    /// part of the text does not parse
    pub broken: bool,
    /// the outermost functions: path and print. One path may stand for several (an `impl` for two traits).
    pub functions: BTreeMap<String, Vec<u64>>,
    /// everything else that has a name, as the hashes of its tokens
    pub others: BTreeMap<(Kind, String), Vec<u64>>,
    pub uses: Vec<Use>,
    /// fields and attributes that are declared or set here
    pub fields: BTreeSet<String>,
    /// the names an import makes here, and where
    pub imported: Vec<(String, u32)>,
    /// the names it offers others
    pub exported: BTreeSet<String>,
    /// what a function raises or answers as an error: its path, and the error's name
    pub errors: BTreeSet<(String, String)>,
    /// methods of a class that has others above it: they may stand in for a method of those
    pub methods: Vec<Use>,
}

/// None: a language that is not read here.
pub fn parts(ext: &str, src: &str) -> Option<Parts> {
    let (lang, code) = reads_as(ext, src)?;
    let tree = parse(lang, &code)?;
    let (root, b) = (tree.root_node(), code.as_bytes());
    let f = facts_of(root, b, lang, ext);
    let mut p = Parts { broken: f.broken, ..Default::default() };
    p.exported = f.exports.iter().filter_map(|l| crate::analyze::exported_name(l)).map(String::from).collect();
    let mut inside: Option<&str> = None;
    for x in f.functions.all.iter() {
        // (one made in another is part of it)
        if inside.is_some_and(|o| x.name.strip_prefix(o).is_some_and(|r| r.starts_with('.'))) {
            continue;
        }
        inside = Some(&x.name);
        p.functions.entry(x.name.clone()).or_default().push(x.exact);
    }
    p.functions.values_mut().for_each(|v| v.sort_unstable());
    walk(root, b, lang, &mut p);
    if matches!(ext, "vue" | "svelte") {
        markup(src, &code, &mut p);
    }
    Some(p)
}

/// The words outside the script of a component: a template calls what the script has.
fn markup(src: &str, code: &str, p: &mut Parts) {
    let none: Arc<str> = "".into();
    for (i, (line, script)) in src.lines().zip(code.lines()).enumerate() {
        if !script.trim().is_empty() {
            continue;
        }
        for w in line.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).filter(|w| w.starts_with(|c: char| c.is_alphabetic() || c == '_')) {
            let name: Arc<str> = w.into();
            p.uses.extend([false, true].map(|member| Use { name: name.clone(), member, line: i as u32 + 1, holder: none.clone() }));
        }
    }
}

struct Open<'t> {
    node: Node<'t>,
    kind: u16,
    binds: bool,
    /// it began an item or a function: the name in it is its own
    begins: bool,
    /// it opened the function that is open
    function: bool,
    /// as they were before it
    scopes: usize,
    holders: usize,
    item: Option<usize>,
}

/// The outermost function that is open.
struct Function<'b> {
    /// from here on its tokens are in its print; None: it has no name, and belongs to what is around it
    print: Option<usize>,
    /// the names it makes itself
    bound: HashSet<&'b str>,
    /// how many uses there were before it
    uses: usize,
}

type Items = Vec<((Kind, String), Vec<u64>)>;

/// The type or value of the file that begins with this node: what it is and its name.
fn declared<'b>(n: Node, b: &'b [u8]) -> Option<(Kind, &'b str)> {
    let named = |kind: Kind, of: &str| {
        let name = field(n, of)?;
        // (`const { a, b } = c` makes several)
        matches!(name.kind(), "identifier" | "type_identifier").then(|| (kind, text(name, b)))
    };
    match n.kind() {
        "class_declaration" | "abstract_class_declaration" | "class_definition" | "class" | "trait_item" | "struct_item" | "enum_item" | "union_item" | "type_item" | "interface_declaration" | "enum_declaration" | "type_alias_declaration" | "type_spec" | "type_alias" => named(Kind::Type, "name"),
        "assignment" | "augmented_assignment" => named(Kind::Value, "left"),
        "type_alias_statement" => Some((Kind::Type, text(field(n, "left")?, b))),
        "variable_declarator" | "const_item" | "static_item" | "const_spec" | "var_spec" | "macro_definition" => named(Kind::Value, "name"),
        _ => None,
    }
}

/// The name of what a decorator or an attribute stands before.
fn decorated(n: Node, b: &[u8]) -> Option<String> {
    let of = match n.kind() {
        "decorator" => field(n.parent()?, "definition")?,
        _ => {
            let mut next = n.next_named_sibling()?;
            while matches!(next.kind(), "attribute_item" | "line_comment" | "block_comment") {
                next = next.next_named_sibling()?;
            }
            next
        }
    };
    function_at(of, b).map(|f| f.0).or_else(|| Some(text(field(of, "name")?, b).to_string()))
}

/// Whether a class has others above it.
fn derives(n: Node) -> bool {
    match n.kind() {
        "class_definition" => field(n, "superclasses").is_some(),
        "impl_item" => field(n, "trait").is_some(),
        "class_declaration" | "abstract_class_declaration" | "class" => kids(n).iter().any(|k| k.kind() == "class_heritage"),
        _ => false,
    }
}

const ANONYMOUS: &[&str] = &["arrow_function", "function_expression", "generator_function", "lambda", "func_literal", "closure_expression"];
const IMPORTS: &[&str] = &["import_statement", "import_from_statement", "use_declaration", "import_spec", "extern_crate_declaration"];

/// Whether a leaf of an import is the name it makes here.
fn imports_as(n: Node, field: Option<&str>) -> bool {
    let Some(p) = n.parent() else { return false };
    match p.kind() {
        "import_specifier" | "use_as_clause" => field == Some("alias") || p.child_by_field_name("alias").is_none(),
        "import_clause" | "namespace_import" | "use_list" | "use_declaration" | "import_spec" => true,
        "scoped_identifier" if field == Some("name") => p.parent().is_some_and(|g| matches!(g.kind(), "use_declaration" | "use_list")),
        _ => false,
    }
}

/// `shop.net.retry`, as mocks and settings name code.
fn dotted(s: &str) -> Option<&str> {
    let s = s.trim_matches(['"', '\'', '`']);
    let word = |w: &str| w.starts_with(|c: char| c.is_alphabetic() || c == '_') && w.chars().all(|c| c.is_alphanumeric() || c == '_');
    (s.len() < 200 && s.contains('.') && s.split('.').all(word)).then(|| s.rsplit('.').next()).flatten()
}

/// Whether this name is that of a field where it is declared, or an attribute where it is set. (`true`:
/// a declaration, which uses nothing.)
fn declares(n: Node, parent: Node, field_name: Option<&str>, in_type: bool, b: &[u8]) -> Option<bool> {
    let set = |of: &str, own: &[&str]| {
        let assigned = parent.parent().is_some_and(|g| matches!(g.kind(), "assignment" | "assignment_expression") && field(g, "left") == Some(parent));
        (assigned && field(parent, of).is_some_and(|o| own.contains(&text(o, b)))).then_some(false)
    };
    match (parent.kind(), field_name) {
        ("attribute", Some("attribute")) => set("object", &["self", "cls"]),
        ("member_expression", Some("property")) => set("object", &["this"]),
        ("public_field_definition" | "property_signature" | "method_signature" | "abstract_method_signature" | "field_declaration" | "method_elem" | "enum_variant" | "enum_assignment" | "enum_body" | "function_signature_item", Some("name")) => Some(true),
        ("assignment", Some("left")) if in_type && n.kind() == "identifier" => Some(true),
        _ => None,
    }
}

struct Walk<'t, 'p> {
    b: &'t [u8],
    lang: Lang,
    p: &'p mut Parts,
    items: Items,
    /// the item that is open
    item: Option<usize>,
    open: Vec<Open<'t>>,
    scopes: Vec<String>,
    holders: Vec<Arc<str>>,
    function: Option<Function<'t>>,
    /// how many import statements are open (one, or none)
    importing: usize,
    /// the token before, for what stands behind a dot
    last: &'t [u8],
}

fn walk(root: Node, b: &[u8], lang: Lang, p: &mut Parts) {
    let table = table(lang);
    let mut w = Walk { b, lang, p, items: vec![], item: None, open: vec![], scopes: vec![], holders: vec![], function: None, importing: 0, last: b"" };
    let mut c = root.walk();
    loop {
        let n = c.node();
        let kind = table.get(n.kind_id() as usize).copied().unwrap_or(0);
        let around = w.open.last();
        let skip = kind & is::NOTHING != 0 || kind & is::STATEMENT != 0 && lang == Lang::Py && around.is_some_and(|o| docstring(n, o.node));
        if !skip {
            let binds = w.function.is_some() && around.is_some_and(|o| if o.binds || o.kind & is::BINDER != 0 { binding(o.node.kind(), c.field_name(), n.kind()).unwrap_or(o.binds) } else { false });
            let string = kind & is::STRING != 0 && !has_code(n);
            if string || n.child_count() == 0 {
                w.leaf(n, kind, c.field_name(), binds, string);
            } else {
                w.enter(n, kind, binds);
                if c.goto_first_child() {
                    continue;
                }
                w.leave();
            }
        }
        while !c.goto_next_sibling() {
            if !c.goto_parent() {
                for (key, tokens) in w.items {
                    // (several of one name: overloads, a second `impl`)
                    w.p.others.entry(key).or_default().extend(tokens);
                }
                return;
            }
            w.leave();
        }
    }
}

impl<'t> Walk<'t, '_> {
    fn path(&self, name: &str) -> String {
        self.scopes.iter().map(String::as_str).chain([name]).collect::<Vec<_>>().join(".")
    }

    fn begin(&mut self, kind: Kind, path: String) {
        if kind != Kind::Impl {
            self.holders.push(path.as_str().into());
        }
        self.items.push(((kind, path), vec![]));
        self.item = Some(self.items.len() - 1);
    }

    fn in_type(&self) -> bool {
        self.function.is_none() && self.item.is_some_and(|i| self.items[i].0 .0 == Kind::Type)
    }

    fn enter(&mut self, n: Node<'t>, kind: u16, binds: bool) {
        let b = self.b;
        let mut o = Open { node: n, kind, binds, begins: false, function: false, scopes: self.scopes.len(), holders: self.holders.len(), item: self.item };
        self.importing += usize::from(IMPORTS.contains(&n.kind()));
        // (what is in a function is part of it)
        if self.function.is_none() {
            let of_file = self.item.is_none();
            if let Some((name, print)) = Some(n).filter(|_| kind & is::FUNCTION != 0).and_then(|n| function_at(n, b)) {
                let full = self.path(&name);
                if self.open.iter().rev().find(|o| o.kind & is::SCOPE != 0).is_some_and(|o| derives(o.node)) {
                    self.p.methods.push(Use { name: last_name(&full).into(), member: true, line: n.start_position().row as u32 + 1, holder: full.as_str().into() });
                }
                self.begin(Kind::Head, full);
                self.function = Some(Function { print: Some(print), bound: HashSet::new(), uses: self.p.uses.len() });
                (o.function, o.begins) = (true, true);
            } else if ANONYMOUS.contains(&n.kind()) {
                self.function = Some(Function { print: None, bound: HashSet::new(), uses: self.p.uses.len() });
                o.function = true;
            } else if let Some((kind, name)) = declared(n, b).filter(|(k, _)| *k == Kind::Type || of_file) {
                self.begin(kind, self.path(name));
                o.begins = true;
            } else if n.kind() == "impl_item" {
                let of = field(n, "trait").map(|t| text(t, b)).unwrap_or("");
                self.begin(Kind::Impl, format!("{} {of}", scope_of(n, None, b).unwrap_or_default()));
            } else if n.kind() == "function_signature" {
                self.begin(Kind::Head, self.path(field(n, "name").map(|f| text(f, b)).unwrap_or("")));
                o.begins = true;
            } else if matches!(n.kind(), "decorator" | "attribute_item") {
                if let Some(name) = decorated(n, b) {
                    self.begin(Kind::Head, self.path(&name));
                }
            }
            if let Some(s) = Some(n).filter(|_| self.function.is_none() && kind & is::SCOPE != 0).and_then(|n| scope_of(n, self.open.last().map(|o| o.node), b)) {
                self.scopes.push(s);
                self.holders.push(self.scopes.join(".").as_str().into());
            }
        }
        self.open.push(o);
    }

    fn leave(&mut self) {
        let Some(o) = self.open.pop() else { return };
        self.importing -= usize::from(IMPORTS.contains(&o.node.kind()));
        if let Some(f) = self.function.take_if(|_| o.function) {
            let inside = self.p.uses.split_off(f.uses);
            self.p.uses.extend(inside.into_iter().filter(|u| u.member || !f.bound.contains(&*u.name)));
        }
        self.scopes.truncate(o.scopes);
        self.holders.truncate(o.holders);
        self.item = o.item;
    }

    fn used(&mut self, name: &str, member: bool, line: u32) {
        let holder = self.holders.last().cloned().unwrap_or_default();
        self.p.uses.push(Use { name: name.into(), member, line, holder });
    }

    fn leaf(&mut self, n: Node<'t>, kind: u16, field_name: Option<&str>, binds: bool, string: bool) {
        let (start, end) = (n.start_byte(), n.end_byte());
        if end == start {
            return;
        }
        let (word, line) = (text(n, self.b), n.start_position().row as u32 + 1);
        let around = self.open.last().map(|o| (o.node, o.begins));
        if string {
            if let Some(name) = dotted(word) {
                self.used(name, true, line);
            }
            if self.importing > 0 {
                // (`./net` and `example.com/shop/net` are the module `net`)
                let module = word.trim_matches(['"', '\'', '`']).rsplit('/').next().unwrap_or("").split('.').next().unwrap_or("");
                self.used(module, false, line);
                if self.lang == Lang::Go && around.is_some_and(|(p, _)| field(p, "name").is_none()) {
                    self.p.imported.push((module.to_string(), line));
                }
            }
        } else if kind & (is::NAME | is::MEMBER) != 0 {
            if let Some((parent, begins)) = around {
                self.name(n, parent, begins, kind, field_name, binds, word, line);
            }
        }
        let head = match &self.function {
            Some(Function { print: Some(print), .. }) => start < *print && field_name != Some("name") && !matches!(word, "export" | "default" | "function" | "def" | "fn" | "func" | "pub" | "const" | "let" | "var" | "=" | ":"),
            _ => true,
        };
        // (a comma may be a formatter's)
        if let Some(i) = self.item.filter(|_| head && word != ",") {
            let quoted = string && word.len() > 1;
            self.items[i].1.push(fnv64(if quoted { word.trim_matches(['"', '\'']) } else { word }.as_bytes()));
        }
        self.last = &self.b[start..end];
    }

    #[allow(clippy::too_many_arguments)]
    fn name(&mut self, n: Node, parent: Node, begins: bool, kind: u16, field_name: Option<&str>, binds: bool, word: &'t str, line: u32) {
        let declared = declares(n, parent, field_name, self.in_type(), self.b);
        if declared.is_some() {
            self.p.fields.insert(word.to_string());
        }
        if self.importing > 0 && (self.lang == Lang::Py || imports_as(n, field_name)) {
            self.p.imported.push((word.to_string(), line));
        }
        // the name of what begins here
        if declared == Some(true) || begins && matches!(field_name, Some("name" | "left" | "key")) {
            return;
        }
        let shorthand = n.kind().starts_with("shorthand");
        let argument = matches!((parent.kind(), field_name), ("keyword_argument", Some("name")) | ("pair" | "pair_pattern", Some("key")) | ("field_initializer", Some("field")));
        let member = argument || shorthand || matches!(self.last, b"." | b"?." | b"::" | b"->") || kind & is::MEMBER != 0 && n.kind() != "type_identifier";
        if binds && (!member || shorthand) {
            if let Some(f) = self.function.as_mut() {
                f.bound.insert(word);
            }
        }
        if member || !binds {
            self.used(word, member, line);
            let raised = || self.open.iter().rev().take_while(|o| !o.function).any(|o| matches!(o.node.kind(), "raise_statement" | "throw_statement"));
            let named_so = word.contains("Error") || word.contains("Exception") || word.strip_prefix("Err").is_some_and(|r| r.starts_with(|c: char| c.is_ascii_uppercase()));
            if self.function.is_some() && (named_so || !member && raised()) {
                let of = self.holders.last().map(|h| h.to_string()).unwrap_or_default();
                self.p.errors.insert((of, word.to_string()));
            }
        }
        // (`{ load }` hands on the variable `load`)
        if shorthand && !binds {
            self.used(word, false, line);
        }
    }
}

fn last_name(path: &str) -> &str {
    super::functions::last_name(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(ext: &str, src: &str) -> Parts {
        parts(ext, src).unwrap()
    }

    /// `holder: name` or `holder: .name`, by the lines asked for.
    fn uses(ext: &str, src: &str) -> Vec<String> {
        let mut all: Vec<String> = read(ext, src).uses.iter().map(|u| format!("{}: {}{}", u.holder, if u.member { "." } else { "" }, u.name)).collect();
        all.dedup();
        all
    }

    #[test]
    fn what_code_uses_is_what_it_does_not_make_itself() {
        assert_eq!(uses("py", "from .net import retry
LIMIT = 3

class Shop(Base):
    size = 1

    def buy(self, item):
        \"\"\"Calls nothing().\"\"\"
        cost = price(item, tax=LIMIT)  # not this
        return self.stock.take(cost)
"), [": .net", ": retry", "Shop: Base", "Shop.buy: price", "Shop.buy: .tax", "Shop.buy: LIMIT", "Shop.buy: .stock", "Shop.buy: .take"]);
        assert_eq!(uses("ts", "import { retry as again } from './net';
export const one = (x: Req) => { const { minimum, max: top } = again(x); return minimum + top };
describe('a', () => { const r = load(); expect(r.size) });
"), [": retry", ": again", ": net", "one: Req", "one: .minimum", "one: .max", "one: again", ": describe", ": load", ": expect", ": .size"]);
        assert_eq!(uses("rs", "use crate::net::{retry, Client};
fn go(c: &Client) -> u8 { let n = retry(c); println!(\"{}\", total(n)); Shape::Circle { r: n }.area() }
"), [": .net", ": retry", ": Client", "go: Client", "go: retry", "go: println", "go: total", "go: Shape", "go: .Circle", "go: .r", "go: .area"]);
        assert_eq!(uses("go", "package a
import \"x.com/shop/net\"
func (s *Shop) Buy(n int) error { c := net.Get(n); return s.take(c) }
"), [": net", "Shop.Buy: Shop", "Shop.Buy: net", "Shop.Buy: .Get", "Shop.Buy: .take"]);
        // (a mock names code by its path)
        assert_eq!(uses("py", "patch('shop.net.retry')
"), [": patch", ": .retry"]);
    }

    #[test]
    fn what_a_file_declares_beside_its_functions() {
        let of = |ext: &str, src: &str| read(ext, src).others.into_iter().filter(|(_, t)| !t.is_empty()).map(|((k, p), _)| format!("{k:?} {p}")).collect::<Vec<_>>();
        assert_eq!(of("py", "import os
A, B = 1, 2
LIMIT = 3
@cache
def load(): pass
async def go(): pass
@dataclass
class Stats:
    low: int
    @property
    def mean(self): return 1
"), ["Head Stats", "Head Stats.mean", "Head go", "Head load", "Type Stats", "Value LIMIT"]);
        assert_eq!(of("ts", "export interface Req { a: string }
export type Id = string;
export enum Color { Red, Green }
export const TTL = 60;
export async function load(id: Id) {}
class A extends B { size = 1; get() { return 1 } }
"), ["Head load", "Type A", "Type Color", "Type Id", "Type Req", "Value TTL"]);
        assert_eq!(of("rs", "#[derive(Clone)]
pub struct Stats { low: u8 }
enum E { A }
const N: u8 = 1;
trait T { fn a(&self); }
impl T for Stats { fn a(&self) {} }
unsafe fn go() {}
"), ["Head Stats", "Head go", "Type E", "Type Stats", "Type T", "Impl Stats T", "Value N"]);
        assert_eq!(of("go", "package a
type Stats struct { Low int }
type Shape interface { Area() int }
const N = 1
var x = 2
func Go() {}
"), ["Type Shape", "Type Stats", "Value N", "Value x"]);
        assert_eq!(read("py", "class A:
    low = 1
    def __init__(self): self.high = self.other
").fields, BTreeSet::from(["low".to_string(), "high".into()]));
    }
}
