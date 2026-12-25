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
use std::sync::{Arc, Mutex, OnceLock};

/// The scheme the prints are made by: those of two schemes cannot be held against each other.
pub const SCHEME: u8 = 1;

/// A function shorter than this many tokens is nobody's copy: `getName() { return this.name }` is what
/// anybody would write. (Chosen on real code: see `prints_of_real_code`.)
pub const MIN_COPY: u32 = 30;

/// One shorter than this has no sketch: there is too little of it to tell a changed copy by.
const MIN_SKETCH: usize = 40;

/// How much of two texts is the same when one is taken for a changed copy of the other.
pub const ALIKE: f32 = 0.6;

/// Tokens in a window, and hashes in a sketch.
const WINDOW: usize = 5;
const SKETCH: usize = 32;

/// A function in a version of a file. The versions of a file share what they have in common.
#[derive(Clone, Debug, PartialEq)]
pub struct Func {
    /// where it begins, counted from 1
    pub line: u32,
    prints: Arc<Prints>,
}

impl std::ops::Deref for Func {
    type Target = Prints;
    fn deref(&self) -> &Prints {
        &self.prints
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct Prints {
    /// `load`, `Store.get`, `outer.inner`
    pub name: String,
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
        let prints = Prints { name: name.into(), tokens: tokens.parse().ok()?, exact: hash(exact)?, shape: hash(shape)?, sketch: list(sketch)?, uses: list(uses)? };
        Some(Func { line: line.parse().ok()?, prints: Arc::new(prints) })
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
#[derive(Clone, Debug, PartialEq)]
pub struct Functions {
    pub scheme: u8,
    pub all: Box<[Func]>,
}

impl Default for Functions {
    /// A file without any.
    fn default() -> Functions {
        Functions { scheme: SCHEME, all: Box::default() }
    }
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
    kind: u16,
    binds: bool,
    /// names in front of those inside: how many there were before it
    scopes: usize,
    /// the function that begins with this node: its index in `met`
    met: Option<usize>,
}

/// What the walk asks of a kind of node, once for each kind of a grammar: a tree has far more nodes, and
/// this runs with every edit.
pub(super) mod is {
    /// nothing of it counts: a comment, a quote, `;`
    pub const NOTHING: u16 = 1;
    pub const STRING: u16 = 2;
    /// a function may begin here (`function_at`)
    pub const FUNCTION: u16 = 4;
    /// it may have a name that its functions go by (`scope_of`)
    pub const SCOPE: u16 = 8;
    pub const BLOCK: u16 = 16;
    /// a name may be made in it (`binding`)
    pub const BINDER: u16 = 32;
    /// a name, unless it stands behind a dot
    pub const NAME: u16 = 64;
    /// the name of a member or a type
    pub const MEMBER: u16 = 128;
    pub const LITERAL: u16 = 256;
    pub const ARROW: u16 = 512;
    pub const STATEMENT: u16 = 1024;
}

fn asked_of(kind: &str) -> u16 {
    let any = |of: &[&str], flag: u16| if of.contains(&kind) { flag } else { 0 };
    any(&[";", "string_start", "string_end", "\"", "'", "`", "comment", "line_comment", "block_comment"], is::NOTHING)
        | any(&["string", "string_literal", "raw_string_literal", "interpreted_string_literal", "template_string", "char_literal", "rune_literal", "regex"], is::STRING)
        | any(&["function_item", "function_definition", "function_declaration", "generator_function_declaration", "method_definition", "method_declaration", "variable_declarator", "public_field_definition", "field_definition", "pair", "assignment_expression", "export_statement"], is::FUNCTION)
        | any(&["class_declaration", "abstract_class_declaration", "class_definition", "trait_item", "class", "impl_item", "object"], is::SCOPE)
        | any(&["block"], is::BLOCK)
        | any(BINDERS, is::BINDER)
        | any(&["identifier", "shorthand_property_identifier", "shorthand_property_identifier_pattern", "shorthand_field_identifier"], is::NAME)
        | any(&["property_identifier", "field_identifier", "private_property_identifier", "type_identifier"], is::MEMBER)
        | any(&["string_fragment", "string_content", "escape_sequence", "number", "integer", "float", "integer_literal", "float_literal", "int_literal", "imaginary_literal"], is::LITERAL)
        | any(&["=>"], is::ARROW)
        | any(&["expression_statement"], is::STATEMENT)
}

/// `asked_of` for each kind of the grammar, by its number.
pub(super) fn table(l: Lang) -> &'static [u16] {
    static TABLES: [std::sync::OnceLock<Vec<u16>>; 5] = [const { std::sync::OnceLock::new() }; 5];
    TABLES[l as usize].get_or_init(|| {
        let of = language(l);
        (0..of.node_kind_count()).map(|id| of.node_kind_for_id(id as u16).map(asked_of).unwrap_or(0)).collect()
    })
}

/// The names in front of a function's own: its class, the object it is a member of. `around`: the node it is in.
pub(super) fn scope_of(n: Node, around: Option<Node>, b: &[u8]) -> Option<String> {
    let variable = || around.filter(|p| p.kind() == "variable_declarator").and_then(|p| field(p, "name"));
    let name = match n.kind() {
        "class_declaration" | "abstract_class_declaration" | "class_definition" | "trait_item" => field(n, "name")?,
        "class" => field(n, "name").or_else(variable)?,
        "impl_item" => field(n, "type")?,
        "object" => variable()?,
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
pub(super) fn function_at(n: Node, b: &[u8]) -> Option<(String, usize)> {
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

/// The nodes in which a name can be made: those that `binding` says true of.
const BINDERS: &[&str] = &[
    "variable_declarator", "default_parameter", "typed_default_parameter", "named_expression", "parameter_declaration", "variadic_parameter_declaration", "var_spec", "const_spec", "required_parameter", "optional_parameter",
    "function_declaration", "function_item", "function_definition", "function_expression", "generator_function_declaration", "for_in_statement", "for_statement", "for_in_clause", "assignment", "short_var_declaration", "range_clause",
    "arrow_function", "catch_clause", "type_switch_statement", "parameters", "lambda_parameters", "closure_parameters", "as_pattern_target", "pair_pattern",
    // (with a field `pattern`)
    "parameter", "let_declaration", "for_expression", "match_arm", "let_condition", "field_pattern",
];

/// Whether the child at `field` of a node of this kind is where names are made (true), or is not though
/// what is around it is (false). None: as around it.
pub(super) fn binding(parent: &str, field: Option<&str>, child: &str) -> Option<bool> {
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

/// Whether a string has code in it (`${x}`, an f-string's `{x}`).
pub(super) fn has_code(n: Node) -> bool {
    n.named_child_count() > 0 && named(n).iter().any(|c| matches!(c.kind(), "template_substitution" | "interpolation"))
}

/// A docstring: the string that a Python body begins with.
pub(super) fn docstring(n: Node, around: Node) -> bool {
    n.named_child_count() == 1 && n.named_child(0).is_some_and(|s| s.kind() == "string") && matches!(around.kind(), "block" | "module") && around.named_child(0) == Some(n)
}

/// The functions made of texts that were read lately: an edit changes one or two of a file, and reading
/// all the others again took a tenth of the step. What is kept of a text is what `Functions` keeps.
struct Lately(Mutex<HashMap<u64, Arc<[Func]>>>);

/// So many texts at most; then it starts anew.
const LATELY: usize = 4096;

impl Lately {
    fn get() -> &'static Lately {
        static L: OnceLock<Lately> = OnceLock::new();
        L.get_or_init(|| Lately(Mutex::new(HashMap::new())))
    }

    /// The text of a function with the names in front of it, as a key.
    fn key(lang: Lang, scopes: &[String], text: &[u8]) -> u64 {
        let front = scopes.iter().fold(mix(lang as u64, text.len() as u64), |h, s| mix(h, fnv64(s.as_bytes())));
        // (eight bytes at a time: this is as long as the file)
        let mut words = text.chunks_exact(8);
        let h = words.by_ref().fold(front, |h, w| mix(h, u64::from_le_bytes(w.try_into().unwrap_or_default())));
        mix(h, fnv64(words.remainder()))
    }
}

/// Every function of the file that has a name.
pub(super) fn read(root: Node, b: &[u8], lang: Lang) -> Functions {
    let table = table(lang);
    let mut tokens: Vec<Token> = Vec::with_capacity(b.len() / 6);
    let mut met: Vec<Met> = Vec::new();
    let mut all: Vec<Func> = Vec::new();
    // the outermost function that is open: its key among the texts read lately
    let mut outer: Option<(usize, u64)> = None;
    let mut scopes: Vec<String> = Vec::new();
    let mut open: Vec<Open> = Vec::new();
    // (the arrows that are the value of a name: `=>` is left out of their print)
    let mut arrows: Vec<(usize, usize)> = Vec::new();
    let mut c = root.walk();
    let mut down = true;
    loop {
        if down {
            let n = c.node();
            // (an error is no kind of the grammar)
            let kind = table.get(n.kind_id() as usize).copied().unwrap_or(0);
            let around = open.last();
            let binds = outer.is_some() && around.is_some_and(|o| if o.binds || o.kind & is::BINDER != 0 { binding(o.node.kind(), c.field_name(), n.kind()).unwrap_or(o.binds) } else { false });
            let skip = kind & is::NOTHING != 0 || kind & is::STATEMENT != 0 && lang == Lang::Py && around.is_some_and(|o| docstring(n, o.node));
            let whole = kind & is::STRING != 0 && !has_code(n);
            if skip {
            } else if whole || n.child_count() == 0 {
                // (what stands in no function is nobody's print)
                if outer.is_some() && n.end_byte() > n.start_byte() {
                    if kind & is::ARROW != 0 {
                        let of = around.and_then(|o| arrows.iter().position(|(node, _)| *node == o.node.id()));
                        if let Some(i) = of {
                            met[arrows[i].1].arrow = Some(tokens.len());
                        }
                    }
                    let keyword = kind & is::NAME != 0 && lang == Lang::Py && around.is_some_and(|o| o.node.kind() == "keyword_argument") && c.field_name() == Some("name");
                    let behind_dot = tokens.last().is_some_and(|t| matches!(&b[t.text.clone()], b"." | b"?." | b"::" | b"->"));
                    tokens.push(token(n, b, whole, kind, binds, keyword || behind_dot));
                }
            } else {
                let mut o = Open { node: n, kind, binds, scopes: scopes.len(), met: None };
                if let Some((name, from)) = Some(n).filter(|_| kind & is::FUNCTION != 0).and_then(|n| function_at(n, b)) {
                    if outer.is_none() {
                        let key = Lately::key(lang, &scopes, &b[n.start_byte()..n.end_byte()]);
                        let known = Lately::get().0.lock().unwrap_or_else(|e| e.into_inner()).get(&key).cloned();
                        if let Some(known) = known {
                            let line = n.start_position().row as u32 + 1;
                            all.extend(known.iter().map(|f| Func { line: f.line + line, prints: f.prints.clone() }));
                            down = c.goto_next_sibling();
                            if !down && !c.goto_parent() {
                                break;
                            }
                            continue;
                        }
                        outer = Some((open.len(), key));
                        tokens.clear();
                    }
                    let full = scopes.iter().chain([&name]).cloned().collect::<Vec<_>>().join(".");
                    if let Some(v) = field(n, "value").or(field(n, "right")).filter(|v| v.kind() == "arrow_function") {
                        arrows.push((v.id(), met.len()));
                    }
                    o.met = Some(met.len());
                    met.push(Met { name: full, line: n.start_position().row as u32 + 1, whole: tokens.len()..0, print: from, arrow: None });
                    scopes.push(name);
                } else if let Some(s) = Some(n).filter(|_| kind & is::SCOPE != 0).and_then(|n| scope_of(n, around.map(|o| o.node), b)) {
                    scopes.push(s);
                }
                open.push(o);
                down = c.goto_first_child();
                continue;
            }
        } else if let Some(o) = open.pop() {
            // in Python only the indentation says where a block ends
            if outer.is_some() && lang == Lang::Py && o.kind & is::BLOCK != 0 {
                let end = o.node.end_byte();
                tokens.push(Token { start: end, text: end..end, what: What::Other, binds: false });
            }
            if let Some(m) = o.met {
                met[m].whole.end = tokens.len();
            }
            scopes.truncate(o.scopes);
            if let Some((_, key)) = outer.filter(|(at, _)| *at == open.len()) {
                let hashes: Vec<u64> = tokens.iter().map(|t| fnv64(&b[t.text.clone()])).collect();
                let line = o.node.start_position().row as u32 + 1;
                // (where it is in the file is no part of it)
                let new: Arc<[Func]> = met.iter().map(|m| Func { line: m.line - line, prints: Arc::new(prints(m, &tokens, &hashes, b)) }).collect();
                all.extend(new.iter().map(|f| Func { line: f.line + line, prints: f.prints.clone() }));
                let mut lately = Lately::get().0.lock().unwrap_or_else(|e| e.into_inner());
                if lately.len() >= LATELY {
                    lately.clear();
                }
                lately.insert(key, new);
                met.clear();
                arrows.clear();
                outer = None;
            }
        }
        if c.goto_next_sibling() {
            down = true;
        } else if c.goto_parent() {
            down = false;
        } else {
            break;
        }
    }
    Functions { scheme: SCHEME, all: all.into() }
}

/// `member`: it stands behind a dot, or names an argument.
fn token(n: Node, b: &[u8], string: bool, kind: u16, binds: bool, member: bool) -> Token {
    let (start, end) = (n.start_byte(), n.end_byte());
    let what = if string || kind & is::LITERAL != 0 {
        What::Literal
    } else if kind & is::NAME != 0 && !member {
        What::Name
    } else if kind & (is::NAME | is::MEMBER) != 0 {
        What::Member
    } else {
        What::Other
    };
    // the kind of quotes says nothing (`b"x"` and `r"x"` are something else than `"x"`)
    let t = &b[start..end];
    let quoted = string && t.len() > 1 && matches!(t[0], b'"' | b'\'' | b'`') && t[0] == t[t.len() - 1];
    let text = if quoted { start + 1..end - 1 } else { start..end };
    // (`None` and `MAX` in a pattern of Rust are no new names)
    let constant = b[start].is_ascii_uppercase();
    Token { start, text, what, binds: binds && what == What::Name && !constant }
}

fn mix(h: u64, x: u64) -> u64 {
    (h ^ x).wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(29)
}

fn prints(m: &Met, tokens: &[Token], hashes: &[u64], b: &[u8]) -> Prints {
    const OWN: u64 = 1;
    const LITERAL: u64 = 2;
    // its own names, each with its number (0: not met yet). One that calls itself calls the copy in the copy
    let mut own: Vec<(u64, u64)> = m.whole.clone().filter(|i| tokens[*i].binds).map(|i| (hashes[i], 0)).collect();
    own.push((fnv64(last_name(&m.name).as_bytes()), 0));
    own.sort_unstable();
    own.dedup();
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
        let known = if t.what == What::Name { own.binary_search_by_key(&h, |o| o.0).ok() } else { None };
        let number = known.map(|i| {
            if own[i].1 == 0 {
                numbered += 1;
                own[i].1 = numbered;
            }
            own[i].1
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
    Prints { name: m.name.clone(), tokens: masked.len() as u32, exact, shape, sketch: sketch.into(), uses: uses.into() }
}

#[cfg(test)]
#[path = "functions_test.rs"]
mod tests;
