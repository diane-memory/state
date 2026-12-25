//! Which changes meet, on texts: what each rule is there for, and what it must not take for a meeting.

use super::*;

type File<'a> = (&'a str, &'a str, &'a str);

/// A side that changed these files; an empty text: no file.
fn change(files: &[File]) -> Side {
    let mut texts = HashMap::new();
    let mut raws = Vec::new();
    for (path, old, new) in files {
        let mut id = |t: &str| {
            let id = if t.is_empty() { String::new() } else { format!("{:x}", fnv64(t.as_bytes())) };
            texts.insert(id.clone(), t.to_string());
            id
        };
        raws.push((path.to_string(), id(old), id(new)));
    }
    side("", raws, &texts)
}

/// `what > user` of each meeting: what they altered, what I altered, `both`, `new`.
fn meet(theirs: &[File], mine: &[File]) -> Vec<String> {
    compare(&change(theirs), &change(mine)).into_iter().map(|m| match m.how {
        How::TheyAltered => format!("{} > my {}", m.what, m.user),
        How::IAltered => format!("my {} > {}", m.what, m.user),
        How::Both => format!("both {}", m.what),
        How::BothNew => format!("new {}", m.what),
    }).collect()
}

const NONE: [&str; 0] = [];

#[test]
fn what_one_alters_the_other_must_not_use() {
    let net = "LIMIT = 3\nNAMES = ['a']\n\ndef get(url, n=1):\n    return url\n\ndef put(url):\n    return url\n\nclass Shop:\n    size = 1\n    def __init__(self):\n        self.minimum = 1\n    def sold(self):\n        return 1\n";
    let mine = |line: &str| -> [(&'static str, &'static str, String); 1] { [("web/page.py", "import x\n", format!("import x\n\ndef page(s):\n    return {line}\n"))] };
    let of = |change: (&str, &str), line: &str| {
        assert!(net.contains(change.0), "{}", change.0);
        let new = net.replace(change.0, change.1);
        let m = mine(line);
        let m: Vec<File> = m.iter().map(|(p, o, n)| (*p, *o, n.as_str())).collect();
        meet(&[("shop/net.py", net, &new)], &m)
    };
    // a parameter, a default, what it returns, its name, whether it is there; `async`, a decorator
    for change in [("get(url, n", "get(url, mode, n"), ("n=1", "n=2"), ("n=1):\n    return url", "n=1):\n    return [url]"), ("def get(", "def fetch("), ("def get(url, n=1):\n    return url\n", ""), ("def get(", "async def get("), ("def get(", "@cache\ndef get(")] {
        assert_eq!(of(change, "get(s)"), ["get() > my page()"], "{change:?}");
        assert_eq!(of(change, "put(s)"), NONE, "{change:?}");
    }
    // a comment or a docstring is no change
    assert_eq!(of(("def get(url, n=1):\n", "def get(url, n=1):\n    \"\"\"Gets it.\"\"\"\n    # so\n"), "get(s)"), NONE);
    assert_eq!(of(("LIMIT = 3", "LIMIT = 4"), "s < LIMIT"), ["LIMIT > my page()"]);
    assert_eq!(of(("['a']", "['a', 'b']"), "NAMES"), NONE, "a list that only grew");
    assert_eq!(of(("self.minimum", "self.low"), "s.minimum"), [".minimum > my page()"]);
    assert_eq!(of(("self.minimum = 1", "self.minimum = 1\n        self.x = 2"), "Shop()"), ["Shop > my page()"], "how it is made");
    assert_eq!(of(("def sold(self)", "def sold(self, day)"), "s.sold()"), ["sold() > my page()"]);
    assert_eq!(of(("def sold(self)", "def sold(self, day)"), "Shop()"), NONE, "another method of it");
    // a parameter or a variable of that name is mine
    let own = "def page(get):\n    return get(1)\n";
    assert_eq!(meet(&[("shop/net.py", net, &net.replace("n=1", "n=2"))], &[("web/page.py", "", own)]), NONE);
    // and so is a function of that name in the same file
    assert_eq!(meet(&[("shop/net.py", net, &net.replace("n=1", "n=2"))], &[("web/page.py", "def get(a): return 1\n", "def get(a): return 1\n\ndef page(s): return get(s)\n")]), NONE);
}

#[test]
fn a_line_that_was_only_moved_uses_nothing_new() {
    let net = ("net.py", "def fetch(u): return u\n", "def fetch(u, m): return u\n");
    let page = "def page(s):\n    return fetch(s)\n";
    assert_eq!(meet(&[net], &[("page.py", page, "def page(s):\n    if s:\n        return fetch(s)\n")]), NONE);
    assert_eq!(meet(&[net], &[("page.py", page, "def page(s):\n    return fetch(s)\n\ndef two(s):\n    return [fetch(s)]\n")]), ["fetch() > my two()"]);
}

#[test]
fn errors_are_waited_for_by_name() {
    let old = "def parse(s):\n    raise ParseError(s)\n";
    let theirs = ("sql.py", old, "def parse(s):\n    raise ValueError(s)\n");
    assert_eq!(meet(&[theirs], &[("safe.py", "", "def safe(f, s):\n    try:\n        return f(s)\n    except ParseError:\n        return None\n")]), ["ParseError in parse() > my safe()"]);
    // who raises it does not wait for it
    assert_eq!(meet(&[theirs], &[("b.py", "", "def b(s):\n    raise ParseError(s)\n")]), NONE);
    assert_eq!(meet(&[("net.go", "package net\n\nfunc Get() error {\n\treturn ErrGone\n}\n", "package net\n\nfunc Get() error {\n\treturn nil\n}\n")], &[("web/a.go", "", "package web\n\nfunc a(err error) bool {\n\treturn errors.Is(err, net.ErrGone)\n}\n")]), ["ErrGone in Get() > my a()"]);
}

#[test]
fn both_at_one_thing() {
    let old = "def a(): return 1\n\n\ndef b(): return 1\n\n\nclass C:\n    x = 1\n    def m(self): return 1\n";
    let with = |from: &str, to: &str| old.replace(from, to);
    let both = |a: &str, b: &str| meet(&[("s.py", old, a)], &[("s.py", old, b)]);
    assert_eq!(both(&with("def a(): return 1", "def a(): return 2"), &with("def a()", "def a(n)")), ["both a()"]);
    assert_eq!(both(&with("def a(): return 1", "def a(): return 2"), &with("def b(): return 1", "def b(): return 2")), NONE);
    assert_eq!(both(&with("    x = 1\n", "    x = 1\n    y = 2\n"), &with("class C:\n", "class C:\n    w = 0\n")), NONE, "each adds its own");
    assert_eq!(both(&format!("{old}\ndef clip(a): return a\n"), &format!("def clip(b): return b\n\n{old}")), ["new clip"]);
    // Go: one package, two files
    let new = |t: &str| format!("package a\n\nfunc clip(n int) int {{ return {t} }}\n");
    assert_eq!(meet(&[("a/x.go", "", &new("1"))], &[("a/y.go", "", &new("2"))]), ["new clip"]);
    assert_eq!(meet(&[("a/x.go", "", &new("1"))], &[("b/y.go", "", &new("2"))]), NONE);
    // an import that both add at another place is there twice, which TypeScript refuses
    let ts = "import { a } from './a';\nimport { z } from './z';\nexport const x = a(z);\n";
    let one = ts.replace("import { z }", "import { m } from './m';\nimport { z }").replace("a(z)", "a(m)");
    let two = ts.replace("import { a }", "import { m } from './m';\nimport { a }");
    assert_eq!(meet(&[("s.ts", ts, &one)], &[("s.ts", ts, &two)]), ["new m"]);
    assert_eq!(meet(&[("s.ts", ts, &one)], &[("s.ts", ts, &one.replace("a(m)", "a(z)"))]), NONE, "git sees one line");
}

#[test]
fn what_nobody_outside_can_name_reaches_them_through_what_uses_it() {
    let net = |n: u8| format!("const wait = () => {n};\nexport function load(u) {{ return wait(u) }}\nexport function other() {{ return 1 }}\n");
    let theirs = net(2);
    let mine = |line: &str| format!("import {{ load, other }} from './net';\nexport const page = () => {line};\n");
    assert_eq!(meet(&[("net.ts", &net(1), &theirs)], &[("page.ts", "", &mine("load(1)"))]), ["load() through wait() > my page()"]);
    assert_eq!(meet(&[("net.ts", &net(1), &theirs)], &[("page.ts", "", &"const x = wait;\n".repeat(1))]), NONE, "a `wait` of another file");
    // a value that an altered function makes
    let made = |n: u8| format!("function build(a) {{ return a + {n} }}\nexport const slice = build(1);\n");
    assert_eq!(meet(&[("slice.ts", &made(1), &made(2))], &[("a.ts", "", "import { slice } from './slice';\nexport const a = () => slice;\n")]), ["slice() through build() > my a()"]);
    let rs = |n: u8| format!("fn wait() -> u8 {{ {n} }}\npub fn load() -> u8 {{ wait() }}\n");
    assert_eq!(meet(&[("src/net.rs", &rs(1), &rs(2))], &[("src/page.rs", "", "fn page() -> u8 { load() + wait() }\n")]), ["load() through wait() > my page()"]);
    let go = |n: u8| format!("package net\n\nfunc wait() int {{ return {n} }}\n\nfunc Load() int {{ return wait() }}\n");
    assert_eq!(meet(&[("net/net.go", &go(1), &go(2))], &[("web/a.go", "", "package web\n\nfunc a() int { return net.Load() }\n\nfunc b() int { return wait() }\n")]), ["Load() through wait() > my a()"]);
    assert_eq!(meet(&[("net/net.go", &go(1), &go(2))], &[("net/a.go", "", "package net\n\nfunc a() int { return wait() }\n")]), ["wait() > my a()"]);
}

#[test]
fn a_name_goes_by_another_where_it_is_imported() {
    let net = |n: u8| format!("export function retry(f) {{ return {n} }}\nexport default function Page() {{ return {n} }}\n");
    let of = |text: &str| meet(&[("net.ts", &net(1), &net(2))], &[("a.ts", "import { retry as again } from './net';\nimport Front from './net';\n", text)]);
    assert_eq!(of("import { retry as again } from './net';\nimport Front from './net';\nexport const a = () => again(x);\n"), ["retry() > my a()"]);
    assert_eq!(of("import { retry as again } from './net';\nimport Front from './net';\nexport const b = () => Front();\n"), ["Page() > my b()"]);
    assert_eq!(meet(&[("net.py", "def retry(): return 1\n", "def retry(): return 2\n")], &[("a.py", "from net import retry as again\n", "from net import retry as again\n\ndef a(): return again()\n")]), ["retry() > my a()"]);
    // (and what has the name here is another thing)
    assert_eq!(meet(&[("net.ts", &net(1), &net(2))], &[("a.ts", "", "import { wait as retry } from './b';\nexport const a = () => retry(x);\n")]), NONE);
    let inner = "test('a', () => { const retry = () => 1; retry() });\n";
    assert_eq!(meet(&[("net.ts", &net(1), &net(2))], &[("a.test.ts", inner, &format!("{inner}export const a = () => retry(x);\n"))]), ["retry() > my a()"], "one made in a callback is there for that callback");
    // an import that is gone, and code beside it that begins to use it
    assert_eq!(meet(&[("s.py", "import os\nx = 1\n", "x = 1\n")], &[("s.py", "import os\nx = 1\n", "import os\nx = 1\n\ndef a(): return os.name\n")]), ["os > my a()"]);
    // a module that is gone
    assert_eq!(meet(&[("lib/colors.py", "def red(): return 1\n", "")], &[("a.py", "", "from lib import colors\n")]), ["colors > my "]);
}

/// `require()`, `import()` and `export … from` name a module, too.
#[test]
fn a_module_that_is_gone_is_met_however_it_is_named() {
    for text in ["const c = require('./lib/colors')\n", "const c = () => import('./lib/colors')\n", "export { red } from './lib/colors'\n", "export * from './lib/colors'\n", "import './lib/colors'\n"] {
        assert_eq!(meet(&[("lib/colors.js", "module.exports = 1\n", "")], &[("a.js", "", text)]).len(), 1, "{text}");
    }
    assert_eq!(meet(&[("lib/colors.js", "module.exports = 1\n", "")], &[("a.js", "", "const c = paint('./lib/colors')\n")]), NONE);
}

#[test]
fn names_that_everything_has_need_their_class() {
    let store = |n: u8| format!("class Store:\n    def get(self, k): return {n}\n    def fetch_all(self): return {n}\n");
    let of = |text: &str| meet(&[("store.py", &store(1), &store(2))], &[("a.py", "", text)]);
    assert_eq!(of("def a(d): return d.get(1)\n"), NONE, "a dict has it, too");
    assert_eq!(of("from store import Store\n\ndef a(s: Store): return s.get(1)\n"), ["get() > my a()"]);
    assert_eq!(of("def a(s): return s.fetch_all()\n"), ["fetch_all() > my a()"]);
    // a method that stands in for one of a class above
    assert_eq!(of("from store import Store\n\nclass Mine(Store):\n    def fetch_all(self): return 3\n"), ["fetch_all() > my Mine.fetch_all()"]);
    assert_eq!(of("class Mine(Other):\n    def fetch_all(self): return 3\n"), NONE);
}

#[test]
fn a_type_that_got_more_asks_something_of_who_names_it() {
    assert_eq!(meet(&[("shape.rs", "pub enum Shape { Circle }\n", "pub enum Shape { Circle, Square }\n")], &[("a.rs", "", "fn a(s: Shape) -> u8 { match s { Shape::Circle => 1 } }\n")]), ["Shape > my a()"]);
    assert_eq!(meet(&[("shape.ts", "export interface Req { a: string }\n", "export interface Req { a: string; b: string }\n")], &[("a.ts", "", "export const a = (r: Req) => r;\n")]), ["Req > my a()"]);
    assert_eq!(meet(&[("t.go", "package a\n\ntype Shape interface {\n\tArea() int\n}\n", "package a\n\ntype Shape interface {\n\tArea() int\n\tName() string\n}\n")], &[("b/b.go", "", "package b\n\nvar x a.Shape = nil\n")]), ["Shape > my x"]);
}

#[test]
fn a_component_uses_in_its_template_what_a_script_has() {
    let net = |n: u8| format!("export function price(c) {{ return {n} }}\n");
    let page = "<script setup>\nimport { price } from './net';\n</script>\n<template>\n  <b/>\n</template>\n";
    assert_eq!(meet(&[("net.ts", &net(1), &net(2))], &[("Page.vue", page, &page.replace("<b/>", "<b>{{ price(1) }}</b>"))]), ["price() > my "]);
}

#[test]
fn what_does_not_parse_is_not_judged() {
    let ok = "def a(): return 1\n";
    let half = change(&[("a.py", ok, "def a(): return 1\n<<<<<<< HEAD\ndef (b:\n=======\n")]);
    assert!(half.unknown);
    assert!(!change(&[("a.py", ok, "def a(): return 2\n")]).unknown);
}
