//! The functions of a file, each by its prints: what a recall (`recall.rs`) finds a piece of code and
//! its copies by. Of the text itself nothing is kept, only hashes of it.
//!
//! What counts is what comes after a function's name, its parameters and its body, as the tokens of
//! the syntax tree, so without spaces, comments and docstrings, and without what formatters add or take
//! (`;`, a last comma, the kind of quotes):
//! - `exact` is the hash of these tokens;
//! - `shape` the same with the function's own names (parameters, variables, itself) numbered in the order
//!   they appear: a copy with other names for them has the same shape, one that calls something else has not;
//! - `sketch`, for the longer ones, the smallest hashes of its windows of `WINDOW` tokens, where own names
//!   and literals only say that they are some: how many of them two functions share says how much of
//!   their text is the same (`Func::alike`), also when one was changed a little.

use super::*;
use crate::index::fnv64;
use std::ops::Range;

/// The scheme the prints are made by: those of two schemes cannot be held against each other.
pub const SCHEME: u8 = 1;

/// A function shorter than this many tokens is nobody's copy: `getName() { return this.name }` is what
/// anybody would write. (Chosen on real code: see `prints_of_real_code`.)
pub const MIN_COPY: u32 = 30;

/// One shorter than this has no sketch: there is too little of it to tell a changed copy by.
const MIN_SKETCH: usize = 40;

/// How much of two texts is the same when one is taken for a changed copy of the other.
pub const ALIKE: f32 = 0.5;

/// Tokens in a window, and hashes in a sketch.
const WINDOW: usize = 5;
const SKETCH: usize = 32;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Func {
    /// `load`, `Store.get`, `outer.inner`
    pub name: String,
    /// where it begins, counted from 1
    pub line: u32,
    pub tokens: u32,
    pub exact: u64,
    pub shape: u64,
    /// sorted; empty for a short one
    pub sketch: Box<[u32]>,
    /// hashes (`name_hash`) of the names it uses that are not its own: `load`, and `.get` for what it
    /// calls on something. Sorted.
    pub uses: Box<[u32]>,
}

pub fn name_hash(n: &str) -> u32 {
    fnv64(n.as_bytes()) as u32
}

impl Func {
    /// The name without its class.
    pub fn last_name(&self) -> &str {
        last_name(&self.name)
    }

    pub fn names(&self, hash: u32) -> bool {
        self.uses.binary_search(&hash).is_ok()
    }

    /// How much of the text of two functions is the same, 0 to 1, as far as their sketches tell.
    pub fn alike(&self, other: &Func) -> f32 {
        likeness(&self.sketch, &other.sketch)
    }

    /// As it travels and is kept: `name line tokens exact shape sketch uses`, the numbers in base 16.
    fn write(&self) -> String {
        let hex = |all: &[u32]| if all.is_empty() { "-".to_string() } else { all.iter().map(|h| format!("{h:08x}")).collect() };
        format!("{} {} {} {:x} {:x} {} {}", self.name, self.line, self.tokens, self.exact, self.shape, hex(&self.sketch), hex(&self.uses))
    }

    fn read(s: &str) -> Option<Func> {
        let p: Vec<&str> = s.split(' ').collect();
        let [name, line, tokens, exact, shape, sketch, uses] = p[..] else { return None };
        let list = |s: &str| -> Option<Box<[u32]>> {
            if s == "-" {
                return Some(Box::default());
            }
            // (a peer's text: it need not be ASCII, nor whole)
            let all: Option<Vec<u32>> = s.as_bytes().chunks(8).map(|c| u32::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok()).collect();
            all.filter(|a| a.is_sorted()).map(Vec::into_boxed_slice)
        };
        let hash = |s: &str| u64::from_str_radix(s, 16).ok();
        Some(Func { name: name.into(), line: line.parse().ok()?, tokens: tokens.parse().ok()?, exact: hash(exact)?, shape: hash(shape)?, sketch: list(sketch)?, uses: list(uses)? })
    }
}

pub fn last_name(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

/// Of the smallest hashes of both together, the part that both have.
pub fn likeness(a: &[u32], b: &[u32]) -> f32 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    // (a sketch that is not full holds every window there is)
    let most = if a.len() < SKETCH && b.len() < SKETCH { usize::MAX } else { SKETCH };
    let (mut i, mut j, mut all, mut both) = (0, 0, 0, 0);
    while all < most && (i < a.len() || j < b.len()) {
        let order = match (a.get(i), b.get(j)) {
            (Some(x), Some(y)) => x.cmp(y),
            (Some(_), None) => std::cmp::Ordering::Less,
            _ => std::cmp::Ordering::Greater,
        };
        i += usize::from(order.is_le());
        j += usize::from(order.is_ge());
        both += usize::from(order.is_eq());
        all += 1;
    }
    both as f32 / all as f32
}

/// The functions of a file, and by which scheme their prints were made.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Functions {
    pub scheme: u8,
    pub all: Box<[Func]>,
}

impl serde::Serialize for Functions {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        (self.scheme, self.all.iter().map(Func::write).collect::<Vec<_>>()).serialize(s)
    }
}

impl<'de> serde::Deserialize<'de> for Functions {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let (scheme, all) = <(u8, Vec<String>)>::deserialize(d)?;
        Ok(Functions { scheme, all: all.iter().filter_map(|f| Func::read(f)).collect() })
    }
}

impl Functions {
    /// Whether they can be held against prints made here.
    pub fn readable(&self) -> bool {
        self.scheme == SCHEME
    }
}

#[derive(Clone, Copy, PartialEq)]
enum What {
    /// a name that may be the function's own
    Name,
    /// a name behind a `.` or in front of a `:`: that of a member
    Member,
    Literal,
    Other,
}

struct Token {
    start: usize,
    text: Range<usize>,
    what: What,
    /// this is where a name is made: a parameter, the left of a `let`
    binds: bool,
}

/// A function that was met, as places in the text and in the tokens.
struct Met {
    name: String,
    line: u32,
    /// from the first token of the whole (a Go receiver comes before the name) to its last
    whole: Range<usize>,
    /// of these, from where its print begins
    print: usize,
    /// an arrow's `=>`, which a function that is declared has not
    arrow: Option<usize>,
}

/// What an open node means for what is in it.
struct Open<'t> {
    node: Node<'t>,
    binds: bool,
    /// names in front of those inside: how many there were before it
    scopes: usize,
    /// the function that begins with this node: its index in `met`
    met: Option<usize>,
}

/// The names in front of a function's own: its class, the object it is a member of.
fn scope_of(n: Node, b: &[u8]) -> Option<String> {
    let name = match n.kind() {
        "class_declaration" | "abstract_class_declaration" | "class_definition" | "trait_item" => field(n, "name")?,
        "class" => field(n, "name").or_else(|| n.parent().filter(|p| p.kind() == "variable_declarator").and_then(|p| field(p, "name")))?,
        "impl_item" => field(n, "type")?,
        "object" => n.parent().filter(|p| p.kind() == "variable_declarator").and_then(|p| field(p, "name"))?,
        _ => return None,
    };
    let name = match name.kind() {
        "generic_type" => field(name, "type")?,
        _ => name,
    };
    word(text(name, b)).map(String::from)
}

/// A name as it is written in a print: one word.
fn word(s: &str) -> Option<&str> {
    let s = s.trim_matches(['"', '\'', '#']);
    (!s.is_empty() && s.len() <= 120 && s.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '$'))).then_some(s)
}

const JS_FUNCTION: &[&str] = &["arrow_function", "function_expression", "generator_function"];

/// Of a value that a name is given: the function it is, or that it wraps (`memo(() => …)`).
fn js_function_in(v: Node) -> Option<Node> {
    if JS_FUNCTION.contains(&v.kind()) {
        return Some(v);
    }
    let first = field(v, "arguments").filter(|_| v.kind() == "call_expression").and_then(|a| a.named_child(0))?;
    JS_FUNCTION.contains(&first.kind()).then_some(v)
}

/// The function that begins with this node: its name, and where its print begins.
fn function_at(n: Node, b: &[u8]) -> Option<(String, usize)> {
    let declared = || {
        let name = field(n, "name")?;
        field(n, "body")?;
        Some((word(text(name, b))?.to_string(), name.end_byte()))
    };
    let given = |name: &str, value: &str| {
        let (name, v) = (field(n, name)?, js_function_in(field(n, value)?)?);
        // (`async` stands before the parameters, as it does before a declared one's name)
        let from = field(v, "parameters").or(field(v, "parameter")).filter(|_| JS_FUNCTION.contains(&v.kind())).unwrap_or(v);
        let name = match name.kind() {
            "member_expression" => field(name, "property")?,
            _ => name,
        };
        Some((word(text(name, b))?.to_string(), from.start_byte()))
    };
    match n.kind() {
        "function_item" | "function_definition" => declared(),
        "function_declaration" | "generator_function_declaration" => declared().or_else(|| {
            // `export default function () {}`
            let from = field(n, "parameters")?;
            Some(("default".to_string(), from.start_byte()))
        }),
        "method_definition" => declared(),
        "method_declaration" => {
            let (name, from) = declared()?;
            let receiver = text(field(n, "receiver")?, b);
            // (s *Store[T])
            let of = receiver.trim_matches(['(', ')']).split('[').next()?.rsplit([' ', '*']).next().and_then(word);
            Some((of.map(|o| format!("{o}.{name}")).unwrap_or(name), from))
        }
        "variable_declarator" | "public_field_definition" | "field_definition" => given("name", "value"),
        "pair" => given("key", "value"),
        "assignment_expression" => given("left", "right"),
        "export_statement" => {
            let v = js_function_in(field(n, "value")?)?;
            let from = field(v, "parameters").or(field(v, "parameter")).filter(|_| JS_FUNCTION.contains(&v.kind())).unwrap_or(v);
            Some(("default".into(), from.start_byte()))
        }
        _ => None,
    }
}

/// Whether the child at `field` of a node of this kind is where names are made (true), or is not though
/// what is around it is (false). None: as around it.
fn binding(parent: &str, field: Option<&str>, child: &str) -> Option<bool> {
    match (parent, field) {
        ("pair_pattern", Some("value")) => Some(true),
        // a type, a default value or a key in the middle of a pattern
        (_, Some("type" | "return_type" | "value" | "right" | "body" | "key" | "result" | "alternative" | "condition" | "decorator" | "superclass")) => Some(false),
        (_, Some("name")) if matches!(parent, "variable_declarator" | "default_parameter" | "typed_default_parameter" | "named_expression" | "parameter_declaration" | "variadic_parameter_declaration" | "var_spec" | "const_spec" | "required_parameter" | "optional_parameter" | "function_declaration" | "function_item" | "function_definition" | "function_expression" | "generator_function_declaration") => Some(true),
        (_, Some("pattern")) => Some(true),
        ("for_in_statement" | "for_statement" | "for_in_clause" | "assignment" | "short_var_declaration" | "range_clause", Some("left")) => Some(true),
        ("arrow_function" | "catch_clause", Some("parameter")) => Some(true),
        ("type_switch_statement", Some("alias")) => Some(true),
        ("parameters" | "lambda_parameters" | "closure_parameters" | "as_pattern_target", _) => Some(true),
        // (`self.x = 1`, `a[i] = 1` make no name)
        ("attribute" | "subscript" | "member_expression" | "subscript_expression" | "index_expression" | "selector_expression" | "scoped_identifier", _) => Some(false),
        _ if matches!(child, "type_annotation" | "type") => Some(false),
        _ => None,
    }
}

const STRINGS: &[&str] = &["string", "string_literal", "raw_string_literal", "interpreted_string_literal", "template_string", "char_literal", "rune_literal", "regex"];

/// Whether a string has code in it (`${x}`, an f-string's `{x}`).
fn has_code(n: Node) -> bool {
    named(n).iter().any(|c| matches!(c.kind(), "template_substitution" | "interpolation"))
}

/// A docstring: the string that a Python body begins with.
fn docstring(n: Node) -> bool {
    n.kind() == "expression_statement" && n.parent().is_some_and(|p| matches!(p.kind(), "block" | "module") && p.named_child(0) == Some(n)) && n.named_child_count() == 1 && n.named_child(0).is_some_and(|s| s.kind() == "string")
}

/// Every function of the file that has a name.
pub fn read(root: Node, b: &[u8]) -> Functions {
    let mut tokens: Vec<Token> = Vec::new();
    let mut met: Vec<Met> = Vec::new();
    let mut scopes: Vec<String> = Vec::new();
    let mut open: Vec<Open> = Vec::new();
    // (the arrows that are the value of a name: `=>` is left out of their print)
    let mut arrows: Vec<(usize, usize)> = Vec::new();
    let mut c = root.walk();
    let mut down = true;
    loop {
        let n = c.node();
        if down {
            let kind = n.kind();
            let around = open.last();
            let binds = around.map(|o| binding(o.node.kind(), c.field_name(), kind).unwrap_or(o.binds)).unwrap_or(false);
            let skip = is_comment(kind) || docstring(n) || matches!(kind, ";" | "string_start" | "string_end" | "\"" | "'" | "`");
            let whole = STRINGS.contains(&kind) && !has_code(n);
            if !skip && (whole || n.child_count() == 0) {
                if n.end_byte() > n.start_byte() {
                    let parent = around.map(|o| o.node.kind()).unwrap_or("");
                    if kind == "=>" {
                        let of = around.and_then(|o| arrows.iter().position(|(node, _)| *node == o.node.id()));
                        if let Some(i) = of {
                            met[arrows[i].1].arrow = Some(tokens.len());
                        }
                    }
                    tokens.push(token(n, b, whole, parent, c.field_name(), binds, tokens.last().map(|t| &b[t.text.clone()])));
                }
            } else if !skip {
                let mut o = Open { node: n, binds, scopes: scopes.len(), met: None };
                if let Some((name, from)) = function_at(n, b) {
                    let full = scopes.iter().chain([&name]).cloned().collect::<Vec<_>>().join(".");
                    if let Some(v) = field(n, "value").or(field(n, "right")).filter(|v| v.kind() == "arrow_function") {
                        arrows.push((v.id(), met.len()));
                    }
                    o.met = Some(met.len());
                    met.push(Met { name: full, line: n.start_position().row as u32 + 1, whole: tokens.len()..0, print: from, arrow: None });
                    scopes.push(name);
                } else if let Some(s) = scope_of(n, b) {
                    scopes.push(s);
                }
                open.push(o);
                if c.goto_first_child() {
                    continue;
                }
                down = false;
                continue;
            }
        } else if let Some(o) = open.pop() {
            // in Python only the indentation says where a block ends
            if o.node.kind() == "block" && b.get(o.node.start_byte()) != Some(&b'{') {
                let end = o.node.end_byte();
                tokens.push(Token { start: end, text: end..end, what: What::Other, binds: false });
            }
            if let Some(m) = o.met {
                met[m].whole.end = tokens.len();
            }
            scopes.truncate(o.scopes);
        }
        if c.goto_next_sibling() {
            down = true;
        } else if c.goto_parent() {
            down = false;
        } else {
            break;
        }
    }
    let hashes: Vec<u64> = tokens.iter().map(|t| fnv64(&b[t.text.clone()])).collect();
    Functions { scheme: SCHEME, all: met.iter().map(|m| prints(m, &tokens, &hashes, b)).collect() }
}

fn token(n: Node, b: &[u8], string: bool, parent: &str, at: Option<&str>, binds: bool, before: Option<&[u8]>) -> Token {
    let (start, end) = (n.start_byte(), n.end_byte());
    let behind_dot = matches!(before, Some(b"." | b"?." | b"::" | b"->"));
    let what = match n.kind() {
        _ if string => What::Literal,
        "string_fragment" | "string_content" | "escape_sequence" | "number" | "integer" | "float" | "integer_literal" | "float_literal" | "int_literal" | "imaginary_literal" => What::Literal,
        "identifier" | "shorthand_property_identifier" | "shorthand_property_identifier_pattern" | "shorthand_field_identifier" if !behind_dot && !(parent == "keyword_argument" && at == Some("name")) => What::Name,
        "identifier" | "property_identifier" | "field_identifier" | "private_property_identifier" | "type_identifier" => What::Member,
        _ => What::Other,
    };
    // the kind of quotes says nothing
    let text = match string {
        true => {
            let t = &b[start..end];
            // (`b"x"` and `r"x"` are something else than `"x"`)
            let quoted = t.len() > 1 && matches!(t[0], b'"' | b'\'' | b'`') && t[0] == t[t.len() - 1];
            if quoted { start + 1..end - 1 } else { start..end }
        }
        false => start..end,
    };
    // (`None` and `MAX` in a pattern of Rust are no new names)
    let constant = b[start].is_ascii_uppercase();
    Token { start, text, what, binds: binds && what == What::Name && !constant }
}

fn mix(h: u64, x: u64) -> u64 {
    (h ^ x).wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(29)
}

fn prints(m: &Met, tokens: &[Token], hashes: &[u64], b: &[u8]) -> Func {
    const OWN: u64 = 1;
    const LITERAL: u64 = 2;
    let mut own: HashMap<u64, u64> = m.whole.clone().filter(|i| tokens[*i].binds).map(|i| (hashes[i], 0)).collect();
    // (one that calls itself calls the copy in the copy)
    let last = last_name(&m.name);
    own.insert(fnv64(last.as_bytes()), 0);
    let mut numbered = 0;
    let (mut exact, mut shape) = (fnv64(b"function"), fnv64(b"function"));
    let mut masked: Vec<u64> = Vec::with_capacity(m.whole.len());
    let mut uses: Vec<u32> = Vec::new();
    let text = |i: usize| tokens.get(i).map(|t| &b[t.text.clone()]).unwrap_or(b"");
    for i in m.whole.clone().filter(|i| tokens[*i].start >= m.print && Some(*i) != m.arrow) {
        let (t, h) = (&tokens[i], hashes[i]);
        // the comma that a formatter puts behind the last of several lines
        if text(i) == b"," && matches!(text(i + 1), b")" | b"]" | b"}") {
            continue;
        }
        exact = mix(exact, h);
        let number = own.get_mut(&h).filter(|_| t.what == What::Name).map(|n| {
            if *n == 0 {
                numbered += 1;
                *n = numbered;
            }
            *n
        });
        shape = mix(shape, number.unwrap_or(h ^ t.what as u64));
        masked.push(match t.what {
            _ if number.is_some() => OWN,
            What::Literal => LITERAL,
            _ => h,
        });
        match t.what {
            What::Name if number.is_none() => uses.push(h as u32),
            What::Member if matches!(text(i + 1), b"(" | b"!") => uses.push(name_hash(&format!(".{}", String::from_utf8_lossy(text(i))))),
            _ => {}
        }
    }
    uses.sort_unstable();
    uses.dedup();
    let mut sketch: Vec<u32> = Vec::new();
    if masked.len() >= MIN_SKETCH {
        sketch = masked.windows(WINDOW).map(|w| (w.iter().fold(7, |h, x| mix(h, *x)) >> 32) as u32).collect();
        sketch.sort_unstable();
        sketch.dedup();
        sketch.truncate(SKETCH);
    }
    Func { name: m.name.clone(), line: m.line, tokens: masked.len() as u32, exact, shape, sketch: sketch.into(), uses: uses.into() }
}

#[cfg(test)]
#[path = "functions_test.rs"]
mod tests;
