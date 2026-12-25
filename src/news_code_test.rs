//! News of a change in code as people write it, in whole small projects: one agent works on a file, another
//! changes what it builds on, in the same folder. Who has to act hears so, and who has not does not.

use crate::e2e_test::{fixture, hook, sh, Fixture};
use serde_json::json;
use std::path::Path;

type Files<'a> = &'a [(&'a str, &'a str)];

fn put(root: &str, rel: &str, text: &str) {
    let p = Path::new(root).join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn commit(root: &str) {
    sh(Path::new(root), &["add", "-A"]);
    sh(Path::new(root), &["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-qm", "project"]);
}

/// The project `files`, committed in the folder `a`, and a daemon that starts after that.
fn project(name: &str, files: Files) -> Fixture {
    let mut f = fixture(name);
    files.iter().for_each(|(rel, text)| put(&f.a, rel, text));
    commit(&f.a);
    f.engine = crate::engine::Engine::open(&Path::new(&f.a).parent().unwrap().join("data-project")).unwrap();
    for (sid, wt) in [("author", &f.a), ("user", &f.a), ("far", &f.u)] {
        hook(&f.engine, "claude", sid, wt, json!({"hook_event_name": "SessionStart"}));
    }
    f
}

/// An agent writes a file; an empty text deletes it.
fn write(f: &Fixture, sid: &str, wt: &str, rel: &str, text: &str) {
    match text {
        "" => std::fs::remove_file(Path::new(wt).join(rel)).unwrap(),
        _ => put(wt, rel, text),
    }
    let n = f.engine.read(|s| s.version);
    hook(&f.engine, "claude", sid, wt, json!({"hook_event_name": "PostToolUse", "tool_name": "Edit", "tool_use_id": format!("t{n}"), "tool_input": {"file_path": Path::new(wt).join(rel).to_string_lossy()}}));
}

/// What an agent was told to act on.
fn asked(f: &Fixture, sid: &str) -> Vec<String> {
    let id = crate::sessions::agent_id("claude", sid);
    f.engine.read(|s| s.notifications.values().filter(|n| n.agent == id && n.kind == "contract_changed" && n.severity != "info").map(|n| n.text.clone()).collect())
}

/// What the agent at work on the file `at` is told to act on after the files `change`.
fn news(name: &str, files: Files, at: &str, change: Files) -> Vec<String> {
    let f = project(name, files);
    let text = files.iter().find(|(rel, _)| *rel == at).unwrap().1;
    write(&f, "user", &f.a, at, &format!("{text}\n"));
    change.iter().for_each(|(rel, text)| write(&f, "author", &f.a, rel, text));
    asked(&f, "user")
}

/// `await f<T>(…)`: how TypeScript code calls a typed client.
#[test]
fn a_typed_call_that_is_awaited_is_a_call_of_its_route() {
    let api = |path: &str| format!("app.get('{path}', (req, res) => res.json([]));\n");
    let mut deaf = vec![];
    for (i, call) in ["axios.get<User[]>('/api/users')", "$fetch<User[]>('/api/users')", "axios.get('/api/users')"].iter().enumerate() {
        let page = format!("import axios from 'axios';\nexport async function load() {{\n  const r = await {call};\n  return r;\n}}\n");
        if news(&format!("typed-{i}"), &[("src/api.ts", &api("/api/users")), ("src/page.ts", &page)], "src/page.ts", &[("src/api.ts", &api("/api/people"))]).is_empty() {
            deaf.push(call);
        }
    }
    assert!(deaf.is_empty(), "calls State does not see: {deaf:?}");
}

/// `const password = …; login({ email, password })`: the word is the name of something of the file's own,
/// and the field all the same.
#[test]
fn a_field_given_in_shorthand_from_a_local_name_is_used() {
    let auth = |rest: &str| format!("export interface Login {{ email: string{rest} }}\nexport async function login(l: Login): Promise<void> {{}}\n");
    let form = "import { login } from './auth';\nexport async function send(form: FormData) {\n  const email = String(form.get('email'));\n  const password = String(form.get('password'));\n  await login({ email, password });\n}\n";
    let ts = |name: &str, now: &str| news(name, &[("src/auth.ts", &auth("; password: string")), ("src/form.ts", form)], "src/form.ts", &[("src/auth.ts", &auth(now))]).len();
    let model = |org: &str| format!("pub struct Login {{ pub email: String{org} }}\n");
    let page = "use crate::model::Login;\npub fn read(form: &Form) -> Login {\n    let email = form.get(\"email\");\n    let org = form.get(\"org\");\n    Login { email, org }\n}\n";
    let rs = |name: &str, now: &str| {
        let files = [("Cargo.toml", "[package]\nname = \"shop\"\n"), ("src/main.rs", "mod model;\nmod page;\nfn main() {}\n"), ("src/model.rs", &model(", pub org: String")), ("src/page.rs", page)];
        news(name, &files, "src/page.rs", &[("src/model.rs", &model(now))]).len()
    };
    let told = [("ts, gone", ts("short-1", "")), ("ts, another type", ts("short-2", "; password: Uint8Array")), ("rust, gone", rs("short-3", "")), ("rust, another type", rs("short-4", ", pub org: u64"))];
    assert_eq!(told.map(|(_, n)| n), [1, 1, 1, 1], "{told:?}");
}

/// Django and SQLAlchemy models, enums and constants write `name = …`, without a type.
#[test]
fn an_attribute_of_a_python_class_needs_no_annotation() {
    let cases = [
        ("django field", "class Order(models.Model):\n    code = models.CharField()\n    total = models.DecimalField()\n", "total", "amount", "def show(o: Order):\n    return o.total\n"),
        ("sqlalchemy column", "class Order(Base):\n    id = Column(Integer)\n    total = Column(Numeric)\n", "total", "amount", "def show(o: Order):\n    return o.total\n"),
        ("enum member", "class Order(Enum):\n    OPEN = 'open'\n    HELD = 'held'\n", "HELD", "PAUSED", "print(Order.HELD)\n"),
        ("constant", "class Order:\n    MAX = 10\n    MIN = 1\n", "MIN", "LEAST", "print(Order.MIN)\n"),
        ("annotated", "class Order:\n    code: str\n    total: int\n", "total", "amount", "def show(o: Order):\n    return o.total\n"),
    ];
    let mut deaf = vec![];
    for (i, (what, model, old, new, page)) in cases.iter().enumerate() {
        let page = format!("from shop.model import Order\n\n{page}");
        let files = [("shop/__init__.py", ""), ("shop/model.py", *model), ("shop/page.py", page.as_str())];
        if news(&format!("attr-{i}"), &files, "shop/page.py", &[("shop/model.py", &model.replace(old, new))]).is_empty() {
            deaf.push(what);
        }
    }
    assert!(deaf.is_empty(), "a rename nobody heard of: {deaf:?}");
}

/// `from app.config import settings`: what others import is offered, however it is spelled.
#[test]
fn a_python_module_offers_the_names_it_sets() {
    let cases = [("settings = Settings()", "config = Settings()", "settings"), ("UserId = NewType('UserId', int)", "Id = NewType('Id', int)", "UserId"), ("celery_app = Celery('shop')", "worker = Celery('shop')", "celery_app"), ("LIMIT = 10", "MOST = 10", "LIMIT")];
    let mut deaf = vec![];
    for (i, (old, new, name)) in cases.iter().enumerate() {
        let module = |line: &str| format!("class Settings:\n    pass\n\n{line}\n");
        let page = format!("from shop.config import {name}\nprint({name})\n");
        let files = [("shop/__init__.py", ""), ("shop/config.py", &module(old)), ("shop/page.py", page.as_str())];
        if news(&format!("top-{i}"), &files, "shop/page.py", &[("shop/config.py", &module(new))]).is_empty() {
            deaf.push(name);
        }
    }
    assert!(deaf.is_empty(), "gone, and nobody heard: {deaf:?}");
}

/// The usual React file: the props are exported, the component is the default export.
#[test]
fn whoever_uses_a_default_export_hears_of_the_type_it_takes() {
    let files = |export: &str, more: &str| format!("export interface Props {{ label: string{more} }}\n{export}\n");
    let page = "import Button from './Button';\nexport const Page = () => <Button label=\"x\" />;\n";
    let mut deaf = vec![];
    for (i, export) in ["export default function Button(props: Props) { return null }", "const Button = (props: Props) => null;\nexport default Button;", "function Button(props: Props) { return null }\nexport default memo(Button);"].iter().enumerate() {
        if news(&format!("default-{i}"), &[("src/Button.tsx", &files(export, "")), ("src/Page.tsx", page)], "src/Page.tsx", &[("src/Button.tsx", &files(export, "; onPress: () => void"))]).is_empty() {
            deaf.push(export);
        }
    }
    assert!(deaf.is_empty(), "a required prop nobody heard of: {deaf:?}");
}

/// `interface Props` without `export`, as most components have it; the options of a function.
#[test]
fn a_type_that_an_export_names_is_part_of_it() {
    let button = |more: &str, props: &str| format!("interface Props {{ label: string{more} }}\nexport function Button({props}: Props) {{ return null }}\n");
    let page = "import { Button } from './Button';\nexport const Page = () => <Button label=\"x\" size=\"s\" />;\n";
    let component = |name: &str, old: String, new: String| news(name, &[("src/Button.tsx", &old), ("src/Page.tsx", page)], "src/Page.tsx", &[("src/Button.tsx", &new)]).len();
    let load = |more: &str| format!("type Options = {{ id: string{more} }};\nexport function load(o: Options) {{}}\n");
    let told = [
        ("a required prop", component("props-1", button("", "props"), button("; onPress: () => void", "props"))),
        ("the same, taken apart", component("props-2", button("", "{ label }"), button("; onPress: () => void", "{ label, onPress }"))),
        ("a prop is gone", component("props-3", button("; size: string", "{ label, size }"), button("", "{ label }"))),
        ("a required option", news("props-4", &[("src/load.ts", &load("")), ("src/use.ts", "import { load } from './load';\nload({ id: 'a' });\n")], "src/use.ts", &[("src/load.ts", &load("; org: string"))]).len()),
    ];
    assert_eq!(told.map(|(_, n)| n), [1, 1, 1, 1], "{told:?}");
}

/// Next to each kind of news above, somebody whom the same change, or one like it, does not concern.
#[test]
fn who_has_nothing_to_adapt_hears_nothing() {
    let button = |more: &str, sizes: &str| format!("interface Props {{ label: string{more} }}\nexport const sizes = [{sizes}];\nexport default function Button(props: Props) {{ return null }}\n");
    let (one, required, optional, renamed) = (button("; size?: string", "1"), button("; size?: string; onPress: () => void", "1"), button("; size?: string; hint?: string", "1"), button("; big?: string", "1"));
    let named = "import { sizes } from './m';\nconst label = 1, size = sizes[0];\nshow({ label, size });\n";
    let handed_on = "import Button from './m';\nexport const B = (props) => <Button {...props} />;\n";
    let given = "import Button from './m';\nexport const B = () => <Button label=\"a\" />;\n";
    let order = |more: &str| format!("export interface Item {{ sku: string{more} }}\nexport interface Order {{ items: Item[] }}\nexport function create(o: Order) {{}}\nexport function last(): Order {{}}\n");
    let auth = |args: &str| format!("export class Auth {{\n  login = async ({args}) => 1;\n}}\nexport const auth = new Auth();\n");
    let zod = |more: &str| format!("import {{ z }} from 'zod';\nexport const Schema = z.object({{ name: z.string(){more} }});\nexport type User = z.infer<typeof Schema>;\n");
    let vue = |props: &str| format!("<script setup lang=\"ts\">\ndefineProps<{{ {props} }}>()\n</script>\n");
    let (model, other) = ("class Order(Model):\n    total = Field()\nclass Bill:\n    pass\n", "from shop.m import Bill\ntotal = 1\nprint(total, Bill)\n");
    let kind = |more: &str| format!("export type Kind = 'a' | 'b'{more};\nexport function kind(): Kind {{ return 'a' }}\n");
    let cases: &[(&str, &str, &str, &str, &str, usize)] = &[
        ("props: takes something else from the file", "src/m.tsx", &one, &required, named, 0),
        ("props: the same, and a prop is renamed", "src/m.tsx", &one, &renamed, named, 0),
        ("props: hands on what it got", "src/m.tsx", &one, &required, handed_on, 0),
        ("props: an optional one", "src/m.tsx", &one, &optional, given, 0),
        ("props: it does not use the renamed one", "src/m.tsx", &one, &renamed, given, 0),
        ("props: it writes them", "src/m.tsx", &one, &required, given, 1),
        ("an item: reads the last order", "src/m.ts", &order(""), &order("; n: number"), "import { last } from './m';\nlast();\n", 0),
        ("an item: has the order from elsewhere", "src/m.ts", &order(""), &order("; n: number"), "import { create } from './m';\ncreate(o);\n", 0),
        ("a method: an optional parameter", "src/m.ts", &auth("a: string"), &auth("a: string, b?: string"), "import { auth } from './m';\nauth.login('a');\n", 0),
        ("a schema: reads with it", "src/m.ts", &zod(""), &zod(", org: z.string()"), "import { Schema } from './m';\nshow(Schema.parse(x).name);\n", 0),
        ("vue: an optional prop", "src/m.vue", &vue("title: string"), &vue("title: string; hint?: string"), "import Card from './m.vue';\nmount(Card, { props: { title: 'a' } });\n", 0),
        ("vue: a prop it does not give", "src/m.vue", &vue("title: string; hint?: string"), &vue("title: string; note?: string"), "import Card from './m.vue';\nmount(Card, { props: { title: 'a' } });\n", 0),
        ("python: an attribute more", "shop/m.py", model, "class Order(Model):\n    total = Field()\n    code = Field()\nclass Bill:\n    pass\n", "from shop.m import Order\nprint(Order().total)\n", 0),
        ("python: an attribute of another class", "shop/m.py", model, "class Order(Model):\n    amount = Field()\nclass Bill:\n    pass\n", other, 0),
        ("python: a name it does not import", "shop/m.py", "settings = Settings()\nconfig = Config()\n", "settings = Settings()\n", "from shop.m import settings\nconfig = settings.config\n", 0),
        ("python: a variable of the module", "shop/m.py", "settings = Settings()\nlogger = get()\n", "settings = Settings()\nlog = get()\n", "from shop.m import settings\nlogger = settings\n", 0),
        ("a union: takes one more", "src/m.ts", &kind(""), &kind(" | 'c'"), "import { kind } from './m';\nif (kind() === 'a') go();\n", 0),
        ("a union: names them all", "src/m.ts", &kind(""), &kind(" | 'c'"), "import { kind } from './m';\nconst t = { a: 1, b: 2 }[kind()];\n", 1),
    ];
    let mut wrong = vec![];
    for (i, (what, file, old, new, page, want)) in cases.iter().enumerate() {
        let at = if file.ends_with(".py") { "shop/u.py" } else { "src/u.tsx" };
        let told = news(&format!("twin-{i}"), &[("shop/__init__.py", ""), (file, old), (at, page)], at, &[(file, new)]);
        if told.len() != *want {
            wrong.push(format!("{what}: {told:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// `./user` leads to user.ts, then to user.tsx or user/index.ts: the importers need no edit, and go on
/// depending on it.
#[test]
fn an_import_that_leads_to_another_file_now_is_followed() {
    let (old, new) = ("export function load(id: string) {}\n", "export function load(id: string, org: string) {}\n");
    let (py_old, py_new) = ("def load(id): pass\n", "def load(id, org): pass\n");
    let ts = ("src/page.ts", "import { load } from './user';\nload('a');\n");
    let py = ("shop/page.py", "from shop.user import load\nload(1)\n");
    let cases = [("src/user.ts", "src/user.tsx", ts, old, new), ("src/user.ts", "src/user/index.ts", ts, old, new), ("shop/user.py", "shop/user/__init__.py", py, py_old, py_new)];
    let mut wrong = vec![];
    for (i, (from, to, page, old, new)) in cases.iter().enumerate() {
        let f = project(&format!("moved-{i}"), &[("shop/__init__.py", ""), (from, old), *page]);
        write(&f, "user", &f.a, page.0, &format!("{}\n", page.1));
        write(&f, "author", &f.a, to, old);
        write(&f, "author", &f.a, from, "");
        if !asked(&f, "user").is_empty() {
            wrong.push(format!("{from} is {to}, nothing to do: {:?}", asked(&f, "user")));
        }
        write(&f, "author", &f.a, to, new);
        if !asked(&f, "user").iter().any(|n| n.contains("org")) {
            wrong.push(format!("{to} takes one more argument, and nobody heard"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// To whoever imports the package it is where it was.
#[test]
fn a_function_that_moved_inside_its_go_package_is_no_break() {
    let (load, other, rest) = ("func Load(id string) string { return id }\n", "package store\n\nfunc Other() {}\n", "package store\n\nfunc Rest() {}\n");
    let main = "package main\n\nimport \"example.com/shop/store\"\n\nfunc main() { println(store.Load(\"1\")) }\n";
    let files = [("go.mod", "module example.com/shop\n"), ("store/a.go", &format!("{rest}\n{load}")), ("store/b.go", other), ("main.go", main)];
    let (there, gone) = (format!("{other}\n{load}"), format!("{main}\n// on\n"));
    moved("go-moved", &files, ("main.go", &gone), ("store/a.go", rest), ("store/b.go", &there), ("store/b.go", &there.replace("id string)", "id string, org string)")));
}

/// Something goes from one file and is in the other, in either order: nobody has anything to do. When
/// `broken` takes its place there, whoever uses it does.
fn moved(name: &str, files: Files, user: (&str, &str), from: (&str, &str), to: (&str, &str), broken: (&str, &str)) {
    let open = |f: &Fixture| f.engine.read(|s| s.conflicts.values().filter(|c| c.status == "open" && c.kind == "dependency").count());
    for (i, (steps, needed)) in [([to, from], false), ([from, to], false), ([broken, from], true)].iter().enumerate() {
        let f = project(&format!("{name}-{i}"), files);
        write(&f, "user", &f.a, user.0, &format!("{}\n", files.iter().find(|x| x.0 == user.0).unwrap().1));
        steps.iter().for_each(|(rel, text)| write(&f, "author", &f.a, rel, text));
        assert_eq!(!asked(&f, "user").is_empty(), *needed, "{name} {i}: {:?}", asked(&f, "user"));
        // (when it went first, that it is there again is worth a line)
        let said = f.engine.read(|s| s.notifications.values().filter(|n| n.agent == crate::sessions::agent_id("claude", "user") && n.kind == "contract_changed").count());
        assert!(i == 1 || (said > 0) == *needed, "{name} {i}, not even as something to know");
        assert_eq!(open(&f) > 0, *needed, "{name} {i}");
        if !needed {
            write(&f, "user", &f.a, user.0, user.1);
            assert_eq!((asked(&f, "user"), open(&f)), (vec![], 0), "{name} {i}, after its next edit");
        }
    }
}

/// `impl Store` in another file of the crate: `store.load()` is what it was.
#[test]
fn a_method_that_moved_to_another_file_is_no_break() {
    let (load, rest) = ("impl Store {\n    pub fn load(&self) -> u8 { 1 }\n}\n", "pub struct Store { pub id: u64 }\n");
    let other = "use crate::store::Store;\nimpl Store {\n    pub fn size(&self) -> u8 { 1 }\n}\n";
    let page = "use crate::store::Store;\npub fn page(s: &Store) -> u8 { s.load() }\n";
    let files = [("Cargo.toml", "[package]\nname = \"shop\"\n"), ("src/main.rs", "mod store;\nmod more;\nmod page;\nfn main() {}\n"), ("src/store.rs", &format!("{rest}{load}")), ("src/more.rs", other), ("src/page.rs", page)];
    let there = format!("{other}{load}");
    moved("method-moved", &files, ("src/page.rs", &format!("{page}// on\n")), ("src/store.rs", rest), ("src/more.rs", &there), ("src/more.rs", &there.replace("load(&self)", "loaded(&self)")));
}

/// To whoever calls it the route is where it was.
#[test]
fn a_route_that_another_file_serves_now_is_no_break() {
    let router = |paths: &[&str]| format!("import {{ Router }} from 'express';\nconst r = Router();\n{}export default r;\n", paths.iter().map(|p| format!("r.get('{p}', (req, res) => res.json([]));\n")).collect::<String>());
    let page = "fetch('/api/users');\n";
    let files = [("src/all.ts", &*router(&["/api/users", "/api/x"])), ("src/users.ts", &router(&["/api/y"])), ("web/page.ts", page)];
    moved("route-moved", &files, ("web/page.ts", &format!("{page}// on\n")), ("src/all.ts", &router(&["/api/x"])), ("src/users.ts", &router(&["/api/y", "/api/users"])), ("src/users.ts", &router(&["/api/y", "/api/user"])));
    // at the same path by another way: a router of its own, mounted at the first part
    let app = |own: &str, mounted: &str| format!("import express from 'express';\nimport users from './users';\nconst app = express();\n{own}app.use('/api/users', users);\n{mounted}");
    let files = [("src/app.ts", &*app("app.get('/api/users', (req, res) => res.json([]));\n", "")), ("src/users.ts", &router(&["/:id"])), ("web/page.ts", page)];
    moved("route-mounted", &files, ("web/page.ts", &format!("{page}// on\n")), ("src/app.ts", &app("", "")), ("src/users.ts", &router(&["/:id", "/"])), ("src/users.ts", &router(&["/:id", "/all"])));
}

/// `import { sizes } from './Button'` says that the component is not used there.
#[test]
fn a_default_export_is_the_business_of_who_imports_it() {
    let button = |props: &str| format!("export const sizes = ['s', 'm'];\nexport default function Button({props}) {{ return null }}\n");
    let told = |name: &str, page: &str| news(name, &[("src/Button.tsx", &button("label: string")), ("src/page.ts", page)], "src/page.ts", &[("src/Button.tsx", &button("label: string, size: string"))]);
    assert_eq!(told("named-1", "import Button from './Button';\nButton('x');\n").len(), 1);
    let named = told("named-2", "import { sizes } from './Button';\nconsole.log(sizes);\n");
    assert!(named.is_empty(), "{named:?}");
}

/// RTK Query, `slice.actions`, NextAuth: each name is an export of its own.
#[test]
fn an_export_taken_out_of_an_object_has_its_name() {
    let api = |names: &str| format!("import {{ api }} from './base';\nexport const {{ {names} }} = api;\n");
    let page = |from: &str, name: &str| format!("import {{ {name} }} from './{from}';\n{name}();\n");
    let told = |name: &str, page: &str, old: &str, new: &str| news(name, &[("src/base.ts", "export const api = 1;\n"), ("src/index.ts", "export * from './users';\n"), ("src/users.ts", &api(old)), ("src/page.ts", page)], "src/page.ts", &[("src/users.ts", &api(new))]).len();
    let got = [
        ("one more", told("taken-1", &page("users", "useGet"), "useGet", "useGet, useAdd")),
        ("another one gone", told("taken-2", &page("users", "useGet"), "useGet, useAdd", "useGet")),
        ("its own gone", told("taken-3", &page("users", "useAdd"), "useGet, useAdd", "useGet")),
        ("its own gone, behind a barrel", told("taken-4", &page("index", "useAdd"), "useGet, useAdd", "useGet")),
    ];
    assert_eq!(got.map(|(_, n)| n), [0, 0, 1, 1], "{got:?}");
}

/// `createOrder({ items: [{ sku }] })`: the caller imports only the function, and writes both records.
#[test]
fn a_type_inside_a_type_leads_to_who_writes_it() {
    let order = |more: &str| format!("export interface Item {{ sku: string{more} }}\nexport interface Order {{ items: Item[] }}\nexport function createOrder(o: Order) {{}}\n");
    let user = |more: &str| format!("export interface Base {{ id: string{more} }}\nexport interface User extends Base {{ name: string }}\nexport function save(u: User) {{}}\n");
    let inner = news("inner-1", &[("src/order.ts", &order("")), ("src/use.ts", "import { createOrder } from './order';\ncreateOrder({ items: [{ sku: 'a' }] });\n")], "src/use.ts", &[("src/order.ts", &order("; quantity: number"))]);
    let base = news("inner-2", &[("src/user.ts", &user("")), ("src/use.ts", "import { save } from './user';\nsave({ id: '1', name: 'a' });\n")], "src/use.ts", &[("src/user.ts", &user("; org: string"))]);
    assert_eq!((inner.len(), base.len()), (1, 1), "an item of an order, the base of a user");
}

/// `login = async (email: string) => {…}` in a class body.
#[test]
fn a_method_written_as_an_arrow_has_its_parameters() {
    let auth = |method: &str, args: &str| format!("export class Auth {{\n  {}\n}}\nexport const auth = new Auth();\n", method.replace("ARGS", args));
    let told = |name: &str, method: &str| news(name, &[("src/auth.ts", &auth(method, "email: string")), ("src/use.ts", "import { auth } from './auth';\nauth.login('a');\n")], "src/use.ts", &[("src/auth.ts", &auth(method, "email: string, org: string"))]).len();
    assert_eq!((told("arrow-1", "async login(ARGS) { return 1 }"), told("arrow-2", "login = async (ARGS) => { return 1 };")), (1, 1), "a method, an arrow");
}

#[test]
fn an_import_finds_every_kind_of_script() {
    let cases = [("src/ui/Card/index.jsx", "../ui/Card"), ("src/app/types.d.ts", "./types"), ("src/app/x.mts", "./x.mjs"), ("src/app/x.tsx", "./x.jsx"), ("src/app/x.cjs", "./x.cjs"), ("src/app/x.jsx", "./x"), ("src/app/x.ts", "./x.js"), ("src/app/x/index.ts", "./x")];
    let mut lost = vec![];
    for (i, (file, spec)) in cases.iter().enumerate() {
        let page = format!("import {{ load }} from '{spec}';\nload('a');\n");
        if news(&format!("kinds-{i}"), &[(file, "export function load(a: string): void;\n"), ("src/app/use.ts", &page)], "src/app/use.ts", &[(file, "export function load(a: string, b: string): void;\n")]).is_empty() {
            lost.push(format!("{spec} -> {file}"));
        }
    }
    assert!(lost.is_empty(), "{lost:?}");
}

/// `frontend/` next to a backend: a workspace root there, or an app made by Vite, whose tsconfig.json only
/// refers to the one with the `paths`.
#[test]
fn a_script_project_in_a_folder_of_the_repository_resolves_its_imports() {
    let (old, new) = ("export function load(a: string) {}\n", "export function load(a: string, b: string) {}\n");
    let use_of = |spec: &str| format!("import {{ load }} from '{spec}';\nload('a');\n");
    let workspace = news("folder-1", &[("frontend/package.json", r#"{"workspaces":["packages/*"]}"#), ("frontend/packages/ui/package.json", r#"{"name":"@acme/ui","main":"src/index.ts"}"#), ("frontend/packages/ui/src/index.ts", old), ("frontend/packages/web/package.json", r#"{"name":"web"}"#), ("frontend/packages/web/src/use.ts", &use_of("@acme/ui"))], "frontend/packages/web/src/use.ts", &[("frontend/packages/ui/src/index.ts", new)]);
    let vite = news("folder-2", &[("frontend/tsconfig.json", r#"{"files":[],"references":[{"path":"./tsconfig.app.json"},{"path":"./tsconfig.node.json"}]}"#), ("frontend/tsconfig.app.json", r#"{"compilerOptions":{"baseUrl":".","paths":{"@/*":["./src/*"]}},"include":["src"]}"#), ("frontend/src/lib/load.ts", old), ("frontend/src/use.ts", &use_of("@/lib/load"))], "frontend/src/use.ts", &[("frontend/src/lib/load.ts", new)]);
    assert_eq!((workspace.len(), vite.len()), (1, 1), "a workspace, an app made by Vite");
}

/// In a `package main` nearly nothing is exported, and its files use each other all the same.
#[test]
fn the_files_of_a_go_package_use_what_is_not_exported() {
    let store = |f: &str, args: &str| format!("package main\n\nfunc {f}({args}) string {{ return id }}\n");
    let told = |name: &str, f: &str| news(name, &[("go.mod", "module example.com/shop\n"), ("store.go", &store(f, "id string")), ("main.go", &format!("package main\n\nfunc main() {{ println({f}(\"1\")) }}\n"))], "main.go", &[("store.go", &store(f, "id string, org string"))]).len();
    assert_eq!((told("go-own-1", "LoadUser"), told("go-own-2", "loadUser")), (1, 1), "exported, not exported");
}

#[test]
fn a_go_route_is_served_below_its_group() {
    let gin = |path: &str| format!("package main\n\nfunc routes(r *gin.Engine) {{\n\tv1 := r.Group(\"/api/v1\")\n\tv1.GET(\"{path}\", list)\n}}\n");
    let chi = |path: &str| format!("package main\n\nfunc routes(r chi.Router) {{\n\tr.Route(\"/api/v1\", func(r chi.Router) {{\n\t\tr.Get(\"{path}\", list)\n\t}})\n}}\n");
    let flat = |path: &str| format!("package main\n\nfunc routes(r *gin.Engine) {{\n\tr.GET(\"/api/v1{path}\", list)\n}}\n");
    let told = |name: &str, old: String, new: String| news(name, &[("go.mod", "module example.com/shop\n"), ("routes.go", &old), ("web/page.ts", "fetch('/api/v1/users');\n")], "web/page.ts", &[("routes.go", &new)]).len();
    let got = [told("group-1", flat("/users"), flat("/people")), told("group-2", gin("/users"), gin("/people")), told("group-3", chi("/users"), chi("/people"))];
    assert_eq!(got, [1, 1, 1], "written out, gin's Group, chi's Route");
}

#[test]
fn another_method_of_a_path_is_another_route() {
    let api = |more: &str| format!("app.get('/api/users', (req, res) => res.json([]));\n{more}");
    let told = |name: &str, call: &str| news(name, &[("src/api.ts", &api("app.delete('/api/users', (req, res) => res.json(1));\n")), ("web/page.ts", &format!("{call};\n"))], "web/page.ts", &[("src/api.ts", &api(""))]).len();
    for (i, call) in ["axios.get('/api/users')", "fetch('/api/users')", "fetch('/api/users', { method: 'GET', signal })", "axios.get('/api/users'); axios.delete('/api/orders')"].iter().enumerate() {
        assert_eq!(told(&format!("method-{i}"), call), 0, "{call}");
    }
    // the last two: State cannot tell
    for (i, call) in ["axios.delete('/api/users')", "fetch('/api/users', { method: 'DELETE' })", "fetch('/api/users'); fetch('/api/users', { method })", "fetch('/api/users', options)"].iter().enumerate() {
        assert_eq!(told(&format!("method-of-{i}"), call), 1, "{call}");
    }
}

/// `z.infer<typeof UserSchema>` is how the type is written there.
#[test]
fn a_required_field_of_a_schema_is_asked_of_who_writes_the_record() {
    let zod = |more: &str| format!("import {{ z }} from 'zod';\nexport const UserSchema = z.object({{ name: z.string(){more} }});\nexport type User = z.infer<typeof UserSchema>;\nexport function save(u: User) {{}}\n");
    let told = |name: &str, new: String| news(name, &[("src/user.ts", &zod("")), ("src/use.ts", "import { save, type User } from './user';\nconst u: User = { name: 'a' };\nsave(u);\n")], "src/use.ts", &[("src/user.ts", &new)]).len();
    assert_eq!((told("zod-1", zod(", org: z.string()")), told("zod-2", zod(", org: z.string().optional()"))), (1, 0), "required, optional");
}

#[test]
fn a_vue_component_offers_its_props() {
    let setup = |props: &str| format!("<script setup lang=\"ts\">\ndefineProps<{{ {props} }}>()\n</script>\n<template><b>x</b></template>\n");
    let options = |prop: &str| format!("<script>\nexport default {{ props: {{ {prop}: String }} }}\n</script>\n");
    let page = "<script setup lang=\"ts\">\nimport Card from './Card.vue'\n</script>\n<template><Card title=\"x\" /></template>\n";
    let told = |name: &str, old: String, new: String| news(name, &[("src/Card.vue", &old), ("src/Page.vue", page)], "src/Page.vue", &[("src/Card.vue", &new)]).len();
    let got = [told("vue-1", setup("title: string"), setup("title: string; user: string")), told("vue-2", setup("title: string"), setup("heading: string")), told("vue-3", options("title"), options("heading"))];
    assert_eq!(got, [1, 1, 1], "a required prop, a renamed one, a renamed one in the options");
}

#[test]
fn a_barrel_that_drops_a_file_is_the_business_of_who_took_from_it() {
    let files = |page: &'static str| [("src/index.ts", "export * from './a';\nexport * from './b';\n"), ("src/a.ts", "export function one() {}\n"), ("src/b.ts", "export function two() {}\n"), ("src/page.ts", page)];
    let told = |name: &str, page: &'static str| news(name, &files(page), "src/page.ts", &[("src/index.ts", "export * from './a';\n")]).len();
    assert_eq!((told("drop-1", "import { two } from './index';\ntwo();\n"), told("drop-2", "import { one } from './index';\none();\n")), (1, 0), "who took from it, who did not");
}

/// What pyupgrade, gofmt -s, a lint rule or a tidy-up rewrite; the callers need no edit.
#[test]
fn the_same_api_written_another_way_is_no_break() {
    let cases = [
        ("shop/m.py", "def f(a: Optional[str] = None) -> Optional[int]: pass\n", "def f(a: str | None = None) -> int | None: pass\n"),
        ("shop/m.py", "def f(a: List[str]) -> Dict[str, int]: pass\n", "def f(a: list[str]) -> dict[str, int]: pass\n"),
        ("shop/m.py", "def f(a, *, b=1): pass\n", "def f(a, *, c=2, b=1): pass\n"),
        ("src/m.ts", "export function f(a: string) {}\n", "export const f = (a: string) => {};\n"),
        ("src/m.ts", "export interface f { a: string }\n", "export type f = { a: string };\n"),
        ("store/m.go", "package store\n\nfunc F(a string, b string) {}\n", "package store\n\nfunc F(a, b string) {}\n"),
        ("src/m.rs", "pub fn f(a: u8) -> u8 { a }\n", "pub const fn f(a: u8) -> u8 { a }\n"),
        ("src/m.rs", "pub fn f<T: Clone>(a: T) {}\n", "pub fn f<T>(a: T) where T: Clone {}\n"),
    ];
    let mut wrong = vec![];
    for (i, (file, old, new)) in cases.iter().enumerate() {
        let (at, page) = match file.rsplit('.').next().unwrap() {
            "py" => ("shop/u.py", "from shop.m import f\nf('a')\n"),
            "ts" => ("src/u.ts", "import { f } from './m';\nf('a');\n"),
            "go" => ("main.go", "package main\n\nimport \"example.com/shop/store\"\n\nfunc main() { store.F(\"a\", \"b\") }\n"),
            _ => ("src/u.rs", "use crate::m::f;\nfn g() { f(1); }\n"),
        };
        let files = [("go.mod", "module example.com/shop\n"), ("Cargo.toml", "[package]\nname = \"shop\"\n"), ("src/main.rs", "mod m;\nmod u;\nfn main() {}\n"), ("shop/__init__.py", ""), (file, old), (at, page)];
        if !news(&format!("same-{i}"), &files, at, &[(file, new)]).is_empty() {
            wrong.push(format!("{} -> {}", old.trim(), new.trim()));
        }
    }
    assert!(wrong.is_empty(), "called a break:\n{}", wrong.join("\n"));
}

#[test]
fn a_body_inside_a_namespace_is_no_api() {
    let session = |value: &str| format!("export namespace Session {{\n  export function get(id: string) {{ return {value} }}\n}}\n");
    let told = news("namespace", &[("src/session.ts", &session("1")), ("src/use.ts", "import { Session } from './session';\nSession.get('a');\n")], "src/use.ts", &[("src/session.ts", &session("2"))]);
    assert!(told.is_empty(), "{told:?}");
}

#[test]
fn the_routes_of_next_are_where_next_serves_them() {
    let page = "await fetch('/api/users');\n";
    let handler = |m: &str| format!("export async function {m}() {{ return Response.json([]) }}\n");
    let app = |name: &str, file: &str| news(name, &[(file, &handler("GET")), ("web/page.ts", page)], "web/page.ts", &[(file, "")]).len();
    let pages = news("next-3", &[("pages/api/users.ts", "export default function handler(req, res) { res.json([]) }\n"), ("web/page.ts", page)], "web/page.ts", &[("pages/api/users.ts", "")]).len();
    assert_eq!((app("next-1", "src/app/api/users/route.ts"), app("next-2", "src/app/(shop)/api/users/route.ts"), pages), (1, 1, 1), "app, a route group, pages/api");
}

/// `./user` is user.ts on one branch and user/index.ts on the other; the file that imports it is the same.
#[test]
fn an_import_is_resolved_in_the_worktree_it_is_in() {
    let (old, new) = ("export function load(id: string) {}\n", "export function load(id: string, org: string) {}\n");
    let page = "import { load } from './user';\nload('a');\n";
    let f = project("branches", &[("src/user.ts", old), ("src/page.ts", page)]);
    put(&f.u, "src/user/index.ts", old);
    put(&f.u, "src/page.ts", page);
    commit(&f.u);
    for (sid, wt) in [("user", &f.a), ("far", &f.u)] {
        hook(&f.engine, "claude", sid, wt, json!({"hook_event_name": "PostToolUse", "tool_name": "Read", "tool_use_id": sid, "tool_input": {"file_path": format!("{wt}/src/page.ts")}}));
    }
    hook(&f.engine, "claude", "mate", &f.u, json!({"hook_event_name": "SessionStart"}));
    write(&f, "mate", &f.u, "src/user/index.ts", new);
    assert_eq!(asked(&f, "far").len(), 1, "it read src/page.ts, which calls load");
}

/// Only a `match` that names every variant has to take in another one. Whoever makes an `Event::Opened`,
/// or matches with `_`, has nothing to do.
#[test]
fn another_variant_is_the_business_of_who_matches_them_all() {
    let event = |more: &str| format!("pub enum Event {{ Opened {{ id: u64 }}, Closed(u64){more} }}\n");
    let told = |name: &str, page: &str| {
        let page = format!("use crate::event::Event;\n{page}\n");
        news(name, &[("Cargo.toml", "[package]\nname = \"shop\"\n"), ("src/main.rs", "mod event;\nmod page;\nfn main() {}\n"), ("src/event.rs", &event("")), ("src/page.rs", &page)], "src/page.rs", &[("src/event.rs", &event(", Moved(u64)"))]).len()
    };
    let all = told("variant-1", "pub fn id(e: &Event) -> u64 { match e { Event::Opened { id } => *id, Event::Closed(id) => *id } }");
    let makes = told("variant-2", "pub fn open(id: u64) -> Event { Event::Opened { id } }");
    let one = told("variant-3", "pub fn opened(e: &Event) -> bool { matches!(e, Event::Opened { .. }) }");
    assert_eq!((all, makes, one), (1, 0, 0), "a match of all, a file that makes one, a file that asks for one");
}

/// The imports say that the page takes neither from the changed file.
#[test]
fn a_record_is_built_by_who_has_the_type() {
    let model = |more: &str| format!("pub struct State {{ pub id: u64{more} }}\npub fn now() -> u64 {{ 1 }}\n");
    let told = |name: &str, page: &str| news(name, &[("Cargo.toml", "[package]\nname = \"shop\"\n"), ("src/main.rs", "mod model;\nmod page;\nfn main() {}\n"), ("src/model.rs", &model("")), ("src/page.rs", page)], "src/page.rs", &[("src/model.rs", &model(", pub open: u64"))]).len();
    let builds = told("built-1", "use crate::model::State;\npub fn new() -> State { State { id: 1 } }\n");
    let axum = told("built-2", "use crate::model::now;\nuse axum::extract::State as AxState;\npub fn page(s: AxState<u8>) -> u64 { now() }\n");
    let text = told("built-3", "use crate::model::now;\npub fn page() -> String { format!(\"State {} it is\", now()) }\n");
    assert_eq!((builds, axum, text), (1, 0, 0), "builds one, has axum's, says the word");
}

/// A test that puts a stand-in in the place of a name says it in a text: `patch("shop.mail.send")`,
/// `patch.object(mail, "send")`. It breaks when the name goes, as one that calls it does.
#[test]
fn a_python_test_that_patches_a_name_depends_on_it() {
    let mail = "LIMIT = 3\n\ndef send(to: str) -> None:\n    pass\n\ndef other() -> int:\n    return 1\n";
    let told = |name: &str, test: &str| {
        let files = [("shop/__init__.py", ""), ("shop/mail.py", mail), ("tests/test_mail.py", test)];
        let new = mail.replace("def send(", "def deliver(").replace("LIMIT", "MOST");
        news(name, &files, "tests/test_mail.py", &[("shop/mail.py", &new)]).len()
    };
    let by_path = told("patch-1", "from unittest.mock import patch\nfrom shop.mail import other\n\n@patch(\"shop.mail.send\")\ndef test_other(send):\n    assert other() == 1\n");
    let alone = told("patch-2", "from unittest.mock import patch\n\ndef test_other():\n    with patch(\"shop.mail.send\"):\n        pass\n");
    let object = told("patch-3", "from unittest.mock import patch\nfrom shop import mail\n\ndef test_other():\n    with patch.object(mail, \"LIMIT\", 2):\n        assert mail.other() == 1\n");
    let monkey = told("patch-4", "from shop import mail\n\ndef test_other(monkeypatch):\n    monkeypatch.setattr(mail, \"send\", None)\n    assert mail.other() == 1\n");
    let not = told("patch-5", "from unittest.mock import patch\nfrom shop.mail import other\n\n@patch(\"shop.post.send\")\ndef test_other(send):\n    assert other() == 1\n");
    assert_eq!((by_path, alone, object, monkey, not), (1, 1, 1, 1, 0));
    // (how it is called is nothing to who only takes its place)
    let test = "from unittest.mock import patch\n\ndef test_other():\n    with patch(\"shop.mail.send\"):\n        pass\n";
    let more = mail.replace("send(to: str)", "send(to: str, copy: str)");
    assert_eq!(news("patch-6", &[("shop/__init__.py", ""), ("shop/mail.py", mail), ("tests/test_mail.py", test)], "tests/test_mail.py", &[("shop/mail.py", &more)]).len(), 0);
}

/// What a schema checks after its fields, and a comment between them, is no part of what others use.
#[test]
fn a_schema_with_a_check_is_its_fields() {
    let form = |more: &str, check: &str| format!("import {{ z }} from 'zod';\nexport const form = z\n  .object({{\n    // {check}\n    name: z.string(),{more}\n  }})\n  .superRefine(({check}, ctx) => {{ ctx.ok({check}); }});\n");
    let page = "import { form } from './form';\nform.parse({ name: 'a' });\n";
    let told = |name: &str, new: &str| news(name, &[("src/form.ts", &form("", "v")), ("src/page.ts", page)], "src/page.ts", &[("src/form.ts", new)]).len();
    assert_eq!((told("check-1", &form("", "value")), told("check-2", &form("\n    age: z.number().optional(),", "v"))), (0, 0), "another comment and check, an optional field");
    assert_eq!(told("check-3", &form("", "v").replace("name:", "title:")), 1, "a field that went");
}

/// The log of an older State has surfaces in its form, which cannot be compared with today's. A break in a
/// file that an agent edited before the upgrade is told all the same, against what the file was at the
/// start; and an edit that changes no API is no news.
#[test]
fn after_an_upgrade_a_change_is_measured_by_what_was_there() {
    let user = |arg: &str| format!("import {{ make }} from './make';\nexport const {{ load }} = make({arg});\nexport function save({arg}: string) {{}}\n");
    let page = "import { save, load } from './user';\nsave('a');\nload();\n";
    // (`logged`: the text that the older State saw last)
    let told_of = |name: &str, logged: &str, edits: &[&str], at: &str| {
        let f = project(name, &[("src/make.ts", "export const make = (a: string) => ({ load() {} });\n"), ("src/user.ts", &user("id")), ("src/page.ts", page)]);
        let wt = if at == "user" { f.a.clone() } else { f.u.clone() };
        if at == "far" {
            put(&f.u, "src/user.ts", &user("id"));
            put(&f.u, "src/page.ts", page);
            commit(&f.u);
        }
        write(&f, at, &wt, "src/page.ts", &format!("{page}\n"));
        // what the older State wrote down when the two edited the file
        for (sid, wt) in [("author", &f.a), (at, &wt)] {
            let agent = crate::sessions::agent_id("claude", sid);
            let resource = f.engine.read(|s| s.touches.keys().find(|r| r.ends_with("/src/page.ts")).unwrap().replace("page.ts", "user.ts"));
            let file = crate::model::FileVer { hash: crate::index::hash_hex(logged.as_bytes()), contract: Some("t2:0123456789ab".into()), exports: vec!["export const { load } = make(id)".into(), "export function save(id: string)".into()] };
            let top = f.engine.read(|s| s.agents[&agent].worktree.clone());
            f.engine.commit(&agent, None, vec![crate::model::Body::Touched { agent: agent.clone(), resource, action: "write".into(), worktree: top.or(Some(wt.clone())), file: Some(file), via: "hook".into(), recalled: vec![] }]).unwrap();
        }
        edits.iter().for_each(|text| write(&f, "author", &f.a, "src/user.ts", text));
        asked(&f, at)
    };
    let told = |name: &str, edits: &[&str], at: &str| told_of(name, &user("id"), edits, at);
    let (same, broken) = (format!("{}// a word more\n", user("id")), user("id").replace("{ load }", "{ get }").replace("save(id: string)", "save(id: string, org: string)"));
    for at in ["user", "far"] {
        assert_eq!(told(&format!("upgrade-1-{at}"), &[&same], at), Vec::<String>::new());
        // what was not committed was told before the upgrade: the index begins with what is
        let standing = user("id").replace("save(id: string)", "save(id: string, org: string)");
        assert_eq!(told_of(&format!("upgrade-3-{at}"), &standing, &[&format!("{standing}\n")], at), Vec::<String>::new());
        for (n, edits) in [vec![broken.as_str()], vec![&same, &broken]].iter().enumerate() {
            let news = told(&format!("upgrade-2-{n}-{at}"), edits, at);
            assert!(matches!(&news[..], [one] if one.contains("save") && one.contains("load")), "{at}, edit {n}: {news:?}");
        }
    }
}

/// A note is written about the API as it is, and another agent's change that an older State wrote down is
/// part of that: the note is not outdated from the start.
#[test]
fn a_note_written_after_an_upgrade_is_not_outdated_by_what_was_before() {
    let f = project("upgrade-note", &[("src/user.ts", "export function save(id: string) {}\n")]);
    write(&f, "author", &f.a, "src/user.ts", "export function save(id: string, org: string) {}\n");
    let (resource, contract, exports) = f.engine.read(|s| s.contract_changes.iter().next().map(|(r, c)| (r.clone(), c.contract.clone().unwrap(), c.exports.clone())).unwrap());
    let user = crate::sessions::agent_id("claude", "user");
    let remember = |title: &str| {
        let m = crate::rpc::call(&f.engine, "memory.remember", &json!({"agent": user, "title": title, "body": "seen", "anchors": ["src/user.ts"]})).unwrap()["id"].as_str().unwrap().to_string();
        f.engine.read(|s| s.memories[&m].status.clone())
    };
    assert_eq!(remember("save is slow"), "active");
    let older = contract.replacen(contract.split(':').next().unwrap(), "t2", 1);
    let author = crate::sessions::agent_id("claude", "author");
    f.engine.commit(&author, None, vec![crate::model::Body::ContractChanged { agent: Some(author.clone()), resource, worktree: f.engine.read(|s| s.agents[&author].worktree.clone()), removed: vec!["export function old()".into()], added: vec![], contract: Some(older), exports }]).unwrap();
    assert_eq!(remember("save needs an organisation"), "active");
}

/// A table with more columns than an object may have keys to be shown is a table still.
#[test]
fn a_schema_that_grows_long_keeps_its_fields() {
    let table = |n: usize| format!("export const habit = sqliteTable('habit', {{\n  id: text('id'),\n{}}});\n", (0..n).map(|i| format!("  f{i}: text('f{i}'),\n")).collect::<String>());
    let page = "import { habit } from './schema';\nshow(habit.id);\n";
    let told = |name: &str, new: &str| news(name, &[("src/schema.ts", &table(39)), ("src/page.ts", page)], "src/page.ts", &[("src/schema.ts", new)]).len();
    assert_eq!((told("long-1", &table(45)), told("long-2", &table(45).replace("  id: text('id'),\n", ""))), (0, 1));
}

/// `ui/index.ts` hands on another file with the same names now: who imports them from there has them, as far
/// as they are what they were.
#[test]
fn what_a_barrel_takes_from_another_file_did_not_go() {
    let (card, pill) = ("export function Card(title: string) {}\n", "export function Pill(name: string) {}\n");
    let told = |name: &str, kit: &str, page: &str| {
        let files = [("ui/index.ts", "export * from './old';\n"), ("ui/old.ts", &format!("{card}{pill}")), ("ui/kit.ts", kit), ("src/page.ts", page)];
        // (on another branch, where the barrel is as it was)
        let f = project(name, &files);
        for (rel, text) in &files {
            put(&f.u, rel, text);
        }
        commit(&f.u);
        hook(&f.engine, "claude", "mate", &f.u, json!({"hook_event_name": "SessionStart"}));
        write(&f, "mate", &f.u, "src/page.ts", &format!("{page}\n"));
        for (rel, text) in [("ui/index.ts", "export * from './kit';\n"), ("ui/old.ts", "")] {
            write(&f, "author", &f.a, rel, text);
        }
        asked(&f, "mate")
    };
    let page = "import { Card } from '../ui';\nCard('a');\n";
    assert_eq!(told("barrel-1", &format!("{card}{pill}"), page), Vec::<String>::new());
    assert_ne!(told("barrel-2", &format!("{}{pill}", card.replace("string", "string, size: number")), page).len(), 0, "it takes more now");
    assert_ne!(told("barrel-3", pill, page).len(), 0, "it is gone");
    assert_ne!(told("barrel-4", card, "import { Card } from '../ui/old';\nCard('a');\n").len(), 0, "it is not where it is imported from");
}

/// A field that has another type: no text shows that a file was adapted to it, so the problem is open until
/// the two are in one copy.
#[test]
fn a_field_of_another_type_on_another_branch_is_a_problem_until_the_two_meet() {
    let user = |role: &str| format!("pub enum Role {{ Admin }}\npub struct RoleName(pub String);\npub struct User {{\n    pub id: u32,\n    pub role: {role},\n}}\n");
    let page = "use crate::user::User;\npub fn admin(u: &User) -> bool { is_admin(&u.role) }\n";
    let f = project("retyped", &[("src/main.rs", "mod user;\nmod page;\nmod idle;\nfn main() {}\n"), ("src/user.rs", &user("Role")), ("src/page.rs", page), ("src/idle.rs", "use crate::user::User;\npub fn id(u: &User) -> u32 { u.id }\n")]);
    let head = || crate::git::git(&f.a, &["rev-parse", "HEAD"]).unwrap().trim().to_string();
    sh(Path::new(&f.u), &["merge", "-q", "--ff-only", &head()]);
    let look = || crate::scan::TestScanner::new().scan(&f.engine, &f.u);
    look();
    let open = || f.engine.read(|s| s.conflicts.values().filter(|c| c.status == "open" && c.kind == "dependency").map(|c| (c.severity.clone(), c.resources[1].clone())).collect::<Vec<_>>());
    // (what does not name the field is asked nothing)
    for rel in ["src/page.rs", "src/idle.rs"] {
        let text = std::fs::read_to_string(Path::new(&f.u).join(rel)).unwrap();
        write(&f, "far", &f.u, rel, &format!("{text}pub fn more() {{}}\n"));
    }
    write(&f, "author", &f.a, "src/user.rs", &user("RoleName"));
    let found = open();
    assert!(found.len() == 1 && found[0].0 == "high" && found[0].1.ends_with("src/page.rs"), "{found:?}");
    // an edit that has nothing to do with it does not close it
    write(&f, "far", &f.u, "src/page.rs", &format!("{page}pub fn most() {{}}\n"));
    assert_eq!(open().len(), 1);
    commit(&f.a);
    commit(&f.u);
    sh(Path::new(&f.u), &["-c", "user.email=t@t", "-c", "user.name=t", "merge", "-q", "--no-edit", &head()]);
    look();
    assert!(open().is_empty(), "{:?}", open());
}
