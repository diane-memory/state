//! What `contracts.rs` says of real changes: every case goes through `syntax::facts`, so the rules
//! are tested on the lines State really writes.

use crate::contracts::{asks, asks_nothing, can_check, check, concerning, names, of_type_between, Ask, Uses, What};
use std::collections::BTreeSet;

type Lines = Vec<String>;

fn diff(ext: &str, old: &str, new: &str) -> (Lines, Lines, Lines) {
    let api = |s: &str| -> BTreeSet<String> {
        let f = crate::syntax::facts(ext, s).unwrap();
        f.exports.into_iter().chain(f.routes.iter().map(|(m, p)| format!("route {m} {p}"))).collect()
    };
    let (o, n) = (api(old), api(new));
    (o.difference(&n).cloned().collect(), n.difference(&o).cloned().collect(), n.into_iter().collect())
}

fn asked(ext: &str, old: &str, new: &str) -> Vec<Ask> {
    let (removed, added, now) = diff(ext, old, new);
    asks(&removed, &added, &now)
}

/// An importer names an export, but of a module inside the file only the module: `git::deep::low()`.
#[test]
fn who_imports_a_module_inside_a_file_does_not_name_what_is_in_it() {
    let exports = |old: &str, new: &str| asked("rs", old, new).into_iter().map(|a| (a.users.concat(), a.exports)).collect::<Vec<_>>();
    assert_eq!(exports("pub fn low() {}", "pub fn lower() {}"), [("low".to_string(), true)]);
    assert_eq!(exports("pub mod deep { pub fn low() {} }", "pub mod deep { pub fn lower() {} }"), [("low".to_string(), false)]);
    assert_eq!(exports("pub mod deep { pub fn low() {} }", "pub mod deep { pub fn low(a: u8) {} }"), [("low".to_string(), false)]);
}

/// The verdict on a dependent file that imports the changed one (or only calls its routes).
fn verdict(asks: &[Ask], text: &str, imports: bool) -> (String, String, bool) {
    let mut has = BTreeSet::new();
    names(text, &mut |n| {
        has.insert(n.to_string());
    });
    let uses = Uses { has: &|n| if let Some(path) = n.find('/') { text.contains(&n[path..]) } else { has.contains(n) }, takes: &|_| None, imports };
    let (v, why) = check(asks, text, &uses);
    (v, why, !concerning(asks.to_vec(), &uses).is_empty())
}

#[test]
fn a_change_asks_something_exactly_when_it_breaks_who_used_the_old_api() {
    // (label, whether it breaks users, language, before, after)
    let cases: &[(&str, bool, &str, &str, &str)] = &[
        ("rust: pub field added to a pub struct", true, "rs", "pub struct Login { pub email: String }", "pub struct Login { pub email: String, pub tenant: String }"),
        ("rust: required fn added to a pub trait", true, "rs", "pub trait Store { fn get(&self) -> u8; }", "pub trait Store { fn get(&self) -> u8; fn put(&self, x: u8); }"),
        ("rust: default fn added to a pub trait", false, "rs", "pub trait Store { fn get(&self) -> u8; }", "pub trait Store { fn get(&self) -> u8; fn put(&self, x: u8) {} }"),
        ("rust: enum variant added", true, "rs", "pub enum M { A, B }", "pub enum M { A, B, C }"),
        ("ts: required constructor added", true, "ts", "export class Db { q(s: string): void {} }", "export class Db { constructor(url: string) {} q(s: string): void {} }"),
        ("ts: abstract method added", true, "ts", "export abstract class Repo { abstract find(id: string): X; }", "export abstract class Repo { abstract find(id: string): X; abstract save(x: X): void; }"),
        ("ts: interface gains a type parameter", true, "ts", "export interface Page<T> { items: T; }", "export interface Page<T, C> { items: T; }"),
        ("ts: generic interface extends another base", true, "ts", "export interface Page<T> { items: T; }", "export interface Page<T> extends Cursor { items: T; }"),
        ("ts: intersection with a new required type", true, "ts", "export type Login = Creds & { otp?: string }", "export type Login = Creds & Tenant & { otp?: string }"),
        ("ts: Omit drops one more field", true, "ts", "export type Pub = Omit<User, 'pw'> & { url?: string }", "export type Pub = Omit<User, 'pw' | 'email'> & { url?: string }"),
        ("ts: union member swapped", true, "ts", "export type R = Err & { a: string }", "export type R = Err2 & { a: string }"),
        ("ts: optional field added (nested field in the type)", false, "ts", "export interface L { a: string; geo: { x: number } }", "export interface L { a: string; geo: { x: number }; otp?: string }"),
        ("ts: optional field added (a callback in the type)", false, "ts", "export interface P { a: string; onDone: () => void }", "export interface P { a: string; onDone: () => void; title?: string }"),
        ("ts: optional generic field added", false, "ts", "export interface P { a: string }", "export interface P { a: string; m?: Record<string, number> }"),
        ("ts: optional parameter added", false, "ts", "export function f(a: string): void {}", "export function f(a: string, b?: number): void {}"),
        ("ts: default parameter added", false, "ts", "export function f(a: string): void {}", "export function f(a: string, b = 1): void {}"),
        ("ts: optional class field added", false, "ts", "export class A { x: string }", "export class A { x: string; y?: string }"),
        ("ts: overload added", false, "ts", "export function f(a: string): A;\nexport function f(a: any): any { }", "export function f(a: string): A;\nexport function f(a: number): B;\nexport function f(a: any): any { }"),
        ("ts: export * added", false, "ts", "export * from './a'", "export * from './a'\nexport * from './b'"),
        ("ts: comment only field doc", false, "ts", "export const a = 1", "export const a = 1; export const b = 2"),
        ("py: required __init__ added", true, "py", "class Db:\n    def q(self): pass\n", "class Db:\n    def __init__(self, url): pass\n    def q(self): pass\n"),
        ("py: abstract method added", true, "py", "class Repo(ABC):\n    @abstractmethod\n    def find(self): ...\n", "class Repo(ABC):\n    @abstractmethod\n    def find(self): ...\n    @abstractmethod\n    def save(self, x): ...\n"),
        ("py: required Optional field (dataclass, pydantic 2)", true, "py", "class U(BaseModel):\n    a: str\n", "class U(BaseModel):\n    a: str\n    b: Optional[str]\n"),
        ("py: field with a default added", false, "py", "class U(BaseModel):\n    a: str\n", "class U(BaseModel):\n    a: str\n    role: str = 'user'\n"),
        ("py: field(default_factory) added", false, "py", "class U:\n    a: str\n", "class U:\n    a: str\n    tags: list[str] = field(default_factory=list)\n"),
        ("py: keyword with default added", false, "py", "def f(a): pass\n", "def f(a, b=None): pass\n"),
        ("go: field added to a struct", false, "go", "package p\ntype L struct { Email string }", "package p\ntype L struct { Email string; Tenant string }"),
        ("go: method added to an interface", true, "go", "package p\ntype S interface { Get() int }", "package p\ntype S interface { Get() int; Put(x int) }"),
        ("js: exports.x added", false, "js", "exports.a = (x) => 1;", "exports.a = (x) => 1; exports.b = (y) => 2;"),
        ("rust: pub field added to a struct with private ones", false, "rs", "pub struct C { pub a: u8, b: u8 }", "pub struct C { pub a: u8, pub c: u8, b: u8 }"),
        ("rust: first private field", true, "rs", "pub struct C { pub a: u8 }", "pub struct C { pub a: u8, b: u8 }"),
        ("rust: a parameter renamed", false, "rs", "pub fn f(a: u8, x: &str) -> u8 { a }", "pub fn f(a: u8, y: &str) -> u8 { a }"),
        ("rust: a parameter added", true, "rs", "impl E { pub fn f(&self, a: &'a str) {} }", "impl E { pub fn f(&self, a: &'a str, b: u8) {} }"),
        ("rust: a return type", true, "rs", "pub fn f(a: u8) {}", "pub fn f(a: u8) -> bool { true }"),
        ("rust: pub(crate) made pub", false, "rs", "pub(crate) fn f(a: u8) {}", "pub fn f(a: u8) {}"),
        ("rust: made private to the crate", true, "rs", "pub fn f(a: u8) {}", "pub(crate) fn f(a: u8) {}"),
        ("rust: a method of one of two impl lines", true, "rs", "impl E { pub fn f(&self) {} pub fn g(&self) {} }", "impl E { pub fn f(&self, a: u8) {} pub fn g(&self) {} }"),
        ("rust: one more name re-exported", false, "rs", "pub use a::{A, B};", "pub use a::{A, B, C};"),
        ("rust: one name less re-exported", true, "rs", "pub use a::{A, B};", "pub use a::{A};"),
        ("rust: re-exported from elsewhere under the same name", false, "rs", "pub use a::{b::A, B as C};", "pub use z::{A, C};"),
        ("rust: moved and re-exported", false, "rs", "pub fn f(a: u8) {}", "pub use other::f;"),
        ("ts: moved and re-exported", false, "ts", "export function f(a: string): void {}\nexport interface L { a: string }", "export { f, L } from './other'"),
        ("rust: async", true, "rs", "pub fn f(a: u8) {}", "pub async fn f(a: u8) {}"),
        ("ts: destructured parameter with defaults", false, "js", "export function listUsers() {}", "export function listUsers({ limit = 20, offset = 0 } = {}) {}"),
        ("ts: one more destructured key with a default", false, "js", "export const f = ({ id }) => 1", "export const f = ({ id, limit = 20 }) => 1"),
        ("ts: one more destructured key", true, "js", "export const f = ({ id }) => 1", "export const f = ({ id, limit }) => 1"),
        ("ts: optional parameter before an old one", true, "ts", "export function f(a: string): void {}", "export function f(b?: number, a: string): void {}"),
        ("ts: optional made required", true, "ts", "export function f(a?: string): void {}", "export function f(a: string): void {}"),
        ("ts: required made optional", false, "ts", "export function f(a: string): void {}", "export function f(a?: string): void {}"),
        ("ts: parameter type changed", true, "ts", "export function f(a: string): void {}", "export function f(a: number): void {}"),
        ("ts: return type written down", false, "ts", "export function f(a: string) { return 1 }", "export function f(a: string): number { return 1 }"),
        ("ts: an annotation dropped", false, "ts", "export const MAX: number = 3", "export const MAX = 3"),
        ("ts: return type changed", true, "ts", "export function f(a: string): number {}", "export function f(a: string): string {}"),
        ("ts: optional parameter of an exported arrow", false, "ts", "export const f = async (a: string): Promise<void> => {}", "export const f = async (a: string, b?: X): Promise<void> => {}"),
        ("ts: optional parameter of a method", false, "ts", "export class A { f(a: string): void {} }", "export class A { f(a: string, b?: X): void {} }"),
        ("ts: default export", true, "ts", "export default function P({ id }: Props) {}", "export default function P(id: string) {}"),
        ("ts: optional field in a nested object", false, "ts", "export interface L { geo: { x: number } }", "export interface L { geo: { x: number; y?: number } }"),
        ("ts: required field in a nested object", true, "ts", "export interface L { geo: { x: number } }", "export interface L { geo: { x: number; y: number } }"),
        ("ts: field made required", true, "ts", "export interface L { a?: string }", "export interface L { a: string }"),
        ("ts: enum member gone", true, "ts", "export enum M { A, B }", "export enum M { A }"),
        ("ts: constructor with an optional parameter added", false, "ts", "export class A { }", "export class A { constructor(a?: string) {} }"),
        ("py: type hints written down", false, "py", "def f(a, b=1): pass\n", "def f(a: int, b: int = 1) -> str: pass\n"),
        ("py: a parameter renamed", true, "py", "def f(a: int): pass\n", "def f(b: int): pass\n"),
        ("py: keyword before **kw", false, "py", "def f(a, **kw): pass\n", "def f(a, b=None, **kw): pass\n"),
        ("py: keyword-only without a default", true, "py", "def f(a): pass\n", "def f(a, *, b): pass\n"),
        ("py: a required field", true, "py", "class U(BaseModel):\n    a: str\n", "class U(BaseModel):\n    a: str\n    b: int = Field(...)\n"),
        ("py: a field gets a default", false, "py", "class U(BaseModel):\n    a: str\n", "class U(BaseModel):\n    a: str = ''\n"),
        ("py: a field loses its default", true, "py", "class U(BaseModel):\n    a: str = ''\n", "class U(BaseModel):\n    a: str\n"),
        ("py: a new class with its fields", false, "py", "def f(): pass\n", "def f(): pass\nclass U(BaseModel):\n    a: str\n"),
        ("go: a field changes type", true, "go", "package p\ntype L struct { Email string }", "package p\ntype L struct { Email []byte }"),
        ("ts: two parameters of one type swapped", true, "ts", "export function move(from: string, to: string): void {}", "export function move(to: string, from: string): void {}"),
        ("rust: two parameters of one type swapped", true, "rs", "pub fn mv(from: &str, to: &str) {}", "pub fn mv(to: &str, from: &str) {}"),
        ("ts: optional parameter between old ones", true, "ts", "export function f(a: string, b?: string): void {}", "export function f(a: string, c?: string, b?: string): void {}"),
        ("rust: required generic fn added to a pub trait", true, "rs", "pub trait T { fn a(&self); }", "pub trait T { fn a(&self); fn b<F: Iterator<Item = u8>>(&self, f: F); }"),
        ("rust: a const with a value added to a pub trait", false, "rs", "pub trait T { fn a(&self); }", "pub trait T { fn a(&self); const N: u8 = 1; }"),
        ("rust: a type imported and no longer written with its path", false, "rs", "pub fn rpc(m: &str, p: serde_json::Value) -> Result<serde_json::Value, String> {}", "pub fn rpc(m: &str, p: Value) -> Result<Value, String> {}"),
        ("rust: the same, and one more parameter", true, "rs", "pub fn f(p: serde_json::Value) {}", "pub fn f(p: Value, q: u8) {}"),
        ("rust: a field's type with its path", false, "rs", "pub struct A { pub m: BTreeMap<String, u8> }", "pub struct A { pub m: std::collections::BTreeMap<String, u8> }"),
        ("rust: a type of that name from another module", true, "rs", "pub fn f(p: serde_json::Value) {}", "pub fn f(p: toml::Value) {}"),
        ("rust: another error", true, "rs", "pub fn f() -> Error {}", "pub fn f() -> io::Error {}"),
        ("rust: another type whose name ends the same", true, "rs", "pub fn f(p: Value) {}", "pub fn f(p: RawValue) {}"),
        ("ts: the event of React, then the one of the browser", true, "ts", "export function f(e: React.MouseEvent) {}", "export function f(e: MouseEvent) {}"),
        ("ts: another text, the end of the old one", true, "ts", "export function f(kind: 'user.created') {}", "export function f(kind: 'created') {}"),
        ("ts: the same in a type", true, "ts", "export interface E { kind: 'user.created' }", "export interface E { kind: 'created' }"),
        ("go: a type of its own package, no longer the imported one", true, "go", "package p\nfunc Sleep(d time.Duration) {}", "package p\nfunc Sleep(d Duration) {}"),
        ("go: the same in a result", true, "go", "package p\nfunc Get(id string) *sql.Row { return nil }", "package p\nfunc Get(id string) *Row { return nil }"),
        ("py: another default", true, "py", "def f(u: float) -> tuple[1.5]: pass\n", "def f(u: float) -> tuple[5]: pass\n"),
        ("py: a parameter in the way of new Python", false, "py", "def f(a: typing.Optional[List[int]] = None, b: Union[int, str] = 1): pass\n", "def f(a: list[int] | None = None, b: int | str = 1): pass\n"),
        ("py: the same, and no longer None", true, "py", "def f(a: Optional[List[int]]): pass\n", "def f(a: list[int]): pass\n"),
        ("py: keyword-only ones in another order", false, "py", "def f(a, *, b, c=1): pass\n", "def f(a, *, c=1, d=2, b): pass\n"),
        ("py: a keyword-only one gone", true, "py", "def f(a, *, b, c=1): pass\n", "def f(a, *, c=1): pass\n"),
        ("py: another keyword-only one is needed", true, "py", "def f(a, *, b=1): pass\n", "def f(a, *, c, b=1): pass\n"),
        ("ts: a function written as an arrow, with one more parameter", true, "ts", "export function f(a: string) {}", "export const f = (a: string, b: string) => {}"),
        ("ts: an async function written as an arrow", false, "ts", "export async function f<T>(a: T): Promise<T> {}", "export const f = async <T>(a: T): Promise<T> => {}"),
        ("ts: a function written as an async arrow", true, "ts", "export function f(a: string) {}", "export const f = async (a: string) => {}"),
        ("ts: an interface written as a type that has more", true, "ts", "export interface L { a: string }", "export type L = { a: string; b: string }"),
        ("ts: an interface written as a type and another", true, "ts", "export interface L { a: string }", "export type L = { a: string } & M"),
        ("ts: one more key taken out of the same props", false, "ts", "export function B({ a }: Props) {}", "export function B({ a, b }: Props) {}"),
        ("ts: taken out of other props", true, "ts", "export function B({ a }: Props) {}", "export function B({ a }: Other) {}"),
        ("go: a parameter renamed", false, "go", "package p\nfunc F(a string, n ...int) {}", "package p\nfunc F(b string, n ...int) {}"),
        ("go: parameters named", false, "go", "package p\nfunc F(string, int) {}", "package p\nfunc F(a string, b int) {}"),
        ("go: another type for the first of two", true, "go", "package p\nfunc F(a, b string) {}", "package p\nfunc F(a int, b string) {}"),
        ("go: two of one type swapped", true, "go", "package p\nfunc F(from, to string) {}", "package p\nfunc F(to, from string) {}"),
        ("go: one more", true, "go", "package p\nfunc F(a, b string) {}", "package p\nfunc F(a, b, c string) {}"),
        ("go: any number more", false, "go", "package p\nfunc F(a string) {}", "package p\nfunc F(a string, o ...Option) {}"),
        ("rust: an iterator that can be cloned, too", false, "rs", "pub fn f(a: u8) -> impl Iterator<Item = u8> {}", "pub fn f(a: u8) -> impl Iterator<Item = u8> + Clone {}"),
        ("rust: no longer const", true, "rs", "pub const fn f(a: u8) {}", "pub fn f(a: u8) {}"),
        ("rust: one more bound", true, "rs", "pub fn f<T: Clone>(a: T) {}", "pub fn f<T>(a: T) where T: Clone + Send {}"),
        ("rust: one bound less", false, "rs", "pub fn f<T: Clone + Send>(a: T) -> T {}", "pub fn f<T: Clone>(a: T) -> T {}"),
        ("rust: another result after the bounds", true, "rs", "pub fn f<T: Clone>(a: T) -> u8 {}", "pub fn f<T>(a: T) -> u16 where T: Clone {}"),
        ("a function gone", true, "ts", "export function f() {}\nexport const x = 1", "export const x = 1"),
        ("a function renamed", true, "ts", "export function f() {}", "export function g() {}"),
        ("a route moved", true, "ts", "app.get('/api/users', h)", "app.get('/api/v2/users', h)"),
        ("a route added", false, "ts", "app.get('/api/users', h)", "app.get('/api/users', h); app.post('/api/users', h)"),
    ];
    let mut wrong = Vec::new();
    for (label, breaks, ext, old, new) in cases {
        let (removed, added, now) = diff(ext, old, new);
        assert!(!(removed.is_empty() && added.is_empty()), "{label}: no change of the API");
        if asks_nothing(&removed, &added, &now) == *breaks {
            wrong.push(format!("{label}: {}\n  - {removed:?}\n  + {added:?}\n  {:?}", if *breaks { "breaks, called harmless" } else { "harmless, called a break" }, asks(&removed, &added, &now)));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// `export { f }`, `module.exports = { f }`, the keys of an exported object: the declaration counts.
#[test]
fn an_export_apart_from_its_declaration_is_judged_by_it() {
    let what = |ext: &str, old: &str, new: &str| asked(ext, old, new).into_iter().map(|a| (a.users, a.what)).collect::<Vec<_>>();
    let one = |user: &str, what: What| vec![(vec![user.to_string()], what)];
    assert_eq!(what("ts", "function load(id: string) {}\nexport { load };", "function load(id: string, t: string) {}\nexport { load };"), one("load", What::Call(2, 2)));
    assert_eq!(what("js", "function load(id) {}\nmodule.exports = { load };", "function load(id, t) {}\nmodule.exports = { load };"), one("load", What::Call(2, 2)));
    assert_eq!(what("ts", "export const users = { load(id: string) {}, all: 1 };", "export const users = { find(id: string) {}, all: 1 };"), one("load", What::Drop("load".into())));
    assert_eq!(what("ts", "export const users = { all: 1 };", "export const users = { all: 1, load(id: string) {} };"), vec![]);
    assert_eq!(what("py", "LIMIT = 10\n", "MAX = 10\n"), one("LIMIT", What::Drop("LIMIT".into())));
}

#[test]
fn formatting_is_no_change_of_an_api() {
    for (ext, old, new) in [
        ("ts", "export interface L { a: string; b: { c: number } }", "export interface L {\n  a: string\n  b: {\n    c: number,\n  }\n}"),
        ("ts", "export type R = 'a' | 'b'", "export type R = \"a\" | \"b\";"),
        ("ts", "export type P = { a: string, b?: number }", "export type P = {\n  a: string;\n  b?: number;\n};"),
        ("ts", "export const f = x => x", "export const f = (x) => x"),
        ("py", "def f(a='x'): pass\n", "def f(a=\"x\"): pass\n"),
        ("go", "package p\ntype S interface { Get() int; Put(x int) }", "package p\ntype S interface {\n\tGet() int\n\tPut(x int)\n}"),
    ] {
        let (removed, added, _) = diff(ext, old, new);
        assert!(removed.is_empty() && added.is_empty(), "{removed:?} {added:?}");
    }
}

#[test]
fn a_change_is_only_the_business_of_a_file_that_uses_what_changed() {
    let two = "export function loadUser(id: string): User {}\nexport function countUsers(): number {}";
    let changed = asked("ts", two, "export function loadUser(id: string): User {}\nexport function countUsers(org: string): number {}");
    let (v, why, concerned) = verdict(&changed, "import { loadUser } from './users'\nloadUser('1')", true);
    assert_eq!((v.as_str(), concerned), ("ok", false), "{why}");
    assert!(verdict(&changed, "import { countUsers } from './users'\ncountUsers()", true).2);
    // another route of the same file
    let moved = asked("ts", "app.get('/api/users', h); app.post('/api/login', h)", "app.get('/api/v2/users', h); app.post('/api/login', h)");
    assert!(!verdict(&moved, "fetch('/api/login')", false).2);
    assert!(verdict(&moved, "fetch('/api/users')", false).2);
    // a type reaches code through a function that takes it
    let ty = asked("ts", "export interface L { a: string }\nexport function login(l: L): void {}", "export interface L { a: string; tenant: string }\nexport function login(l: L): void {}");
    assert_eq!(verdict(&ty, "import { login } from './auth'\nlogin({ a })", true).0, "missing");
    assert_eq!(verdict(&ty, "import { logout } from './auth'\nlogout()", true).0, "ok");
    assert_eq!(verdict(&ty, "fetch('/api/login', { body: { a } })", false).0, "missing", "a caller of its route does not name the type");
    // a new field is for who builds the struct, a new function for who implements the trait
    let field = asked("rs", "pub struct Login { pub email: String }", "pub struct Login { pub email: String, pub tenant: String }");
    assert!(!verdict(&field, "fn show(l: &Login) -> Login { l.email }\nimpl Login { fn x() {} }\nimpl Show for Login {}", true).2);
    assert_eq!(verdict(&field, "let l = auth::Login { email };", true).0, "missing");
    assert_eq!(verdict(&field, "let l = auth::Login { email, tenant };", true).0, "ok");
    let func = asked("rs", "pub trait Store { fn get(&self) -> u8; }", "pub trait Store { fn get(&self) -> u8; fn put(&self, x: u8); }");
    assert!(!verdict(&func, "fn f(s: &dyn Store) { s.get(); for x in y {} }", true).2);
    assert_eq!(verdict(&func, "impl<T: Clone> store::Store for Mem<T> { fn get(&self) -> u8 { 1 } }", true).0, "missing");
    let method = asked("ts", "export abstract class Repo { abstract find(id: string): X; }", "export abstract class Repo { abstract find(id: string): X; abstract save(x: X): void; }");
    assert!(!verdict(&method, "import { Repo } from './repo'\nfunction f(r: Repo) { r.find('1') }", true).2);
    assert_eq!(verdict(&method, "class Mem extends Repo {\n find(id: string) {} }", true).0, "missing");
}

/// A type is built and extended under another name, with type arguments, or through a subclass.
#[test]
fn whoever_builds_a_type_uses_it_however_it_is_written() {
    let db = asked("ts", "export class Db<T> { q(): void {} }", "export class Db<T> { constructor(url: string) {} q(): void {} }");
    for text in ["import { Db as Store } from './db'\nnew Store()", "import { Db } from './db'\nnew Db<string>()", "import { Db } from './db'\nconst d = new Db;", "import { Db } from './db'\nexport class Pg extends Db<string> {}"] {
        assert!(verdict(&db, text, true).2, "{text}");
    }
    assert!(!verdict(&db, "import { Db } from './db'\nfunction f(d: Db<string>) { d.q() }", true).2);
    let default = asked("ts", "export default class Db { }", "export default class Db { constructor(url: string) {} }");
    assert!(verdict(&default, "import Store from './db'\nnew Store()", true).2);
    let base = asked("py", "class Base(BaseModel):\n    a: str\nclass New(Base):\n    b: str\nclass Old(New):\n    c: str\n", "class Base(BaseModel):\n    a: str\n    t: str\nclass New(Base):\n    b: str\nclass Old(New):\n    c: str\n");
    for text in ["from m import Base as B\nB(a=1)\n", "from m import New\nNew(a=1, b=2)\n", "import m\nm.Old(a=1, b=2, c=3)\n"] {
        assert_eq!(verdict(&base, text, true).0, "missing", "{text}");
    }
    let (v, _, concerned) = verdict(&base, "from m import Base\nclass C(Base):\n    b: str\n", true);
    assert_eq!((v.as_str(), concerned), ("unknown", true), "who builds a subclass gives the field, not who writes it");
    let own = asked("py", "class Db:\n    def __init__(self): pass\nclass Mem(Db):\n    def __init__(self): pass\n", "class Db:\n    def __init__(self, url): pass\nclass Mem(Db):\n    def __init__(self): pass\n");
    assert!(!verdict(&own, "from db import Mem\nMem()\n", true).2, "it has a constructor of its own");
    let login = asked("rs", "pub struct Login { pub email: String }", "pub struct Login { pub email: String, pub tenant: String }");
    assert_eq!(verdict(&login, "use auth::Login as L;\nfn f() { g(L { email }) }", true).0, "missing");
    let store = asked("rs", "pub trait Store { fn get(&self); }", "pub trait Store { fn get(&self); fn put(&self); }");
    assert_eq!(verdict(&store, "use store::Store as S;\nimpl S for Mem {}", true).0, "missing");
}

/// A name of the file's own that is given as a field, and one that only stands between braces.
#[test]
fn a_field_in_shorthand_is_told_from_a_name_between_braces() {
    let gone = asked("ts", "export interface Login { email: string; org: string }", "export interface Login { email: string }");
    let v = |text: &str| verdict(&gone, &format!("import {{ login }} from './auth';\nconst org = 1;\n{text}"), true).2;
    for text in ["login({ email, org })", "login({\n  email,\n  org,\n})", "const l: Login = { org, email };", "const { org, email } = l;", "return { org }", "let l = Login { email, org };", "login({ email, org: 1 })", "save({ user: { org } })"] {
        assert!(v(text), "{text}");
    }
    for text in ["f(email, org)", "<Input value={org} />", "<b>{org}</b>", "`${org}`", "format!(\"{email}: {org}\")", "format!(\"a \\\"b\\\": {org}\")", "if (a) { org } else { org }", "[email, org]", "export { org }", "import { org } from './x'", "interface Own { org: string }", "f(a ? org : 1)"] {
        assert!(!v(text), "{text}");
    }
}

/// The word alone stands in a comment or a text, or is something else of that name.
#[test]
fn a_member_of_a_rust_type_is_not_a_word_of_the_text() {
    for (gone, new) in [("pub struct Live { pub urgent: u8, pub id: u8 }", "pub struct Live { pub id: u8 }"), ("pub struct Live { pub id: u8 }\nimpl Live { pub fn urgent(&self) {} }", "pub struct Live { pub id: u8 }")] {
        let gone = asked("rs", gone, new);
        for text in ["fn f(l: &Live) { l.urgent; }", "fn f(l: &Live) { l\n    .urgent() }", "Live::urgent(&l)", "Live { id: 1, urgent: 2 }", "let Live { urgent, .. } = l;", "Live { urgent }"] {
            assert_eq!(verdict(&gone, text, true).0, "missing", "{text}");
        }
        for text in ["// it is not urgent: it waits", "/// what is urgent, and more", "println!(\"{n} of them urgent\");", "let urgent = 1; f(urgent)", "crate::news::load(urgent)"] {
            assert_eq!(verdict(&gone, text, true).0, "ok", "{text}");
        }
    }
}

/// What names cannot tell is not claimed: a problem said to be there for ever is worse than none.
#[test]
fn a_name_that_is_still_offered_is_not_called_gone() {
    // one overload of two, and a field that another type has too
    let overload = asked("ts", "export function f(a: string): A;\nexport function f(a: number): B;\nexport function f(a: any): any {}", "export function f(a: string): A;\nexport function f(a: any): any {}");
    assert_eq!(verdict(&overload, "import { f } from './f'\nf('x')", true).0, "unknown");
    let total = asked("py", "class Order:\n    total: float = 0\nclass Bill:\n    total: float\n", "class Order:\n    cents: int = 0\nclass Bill:\n    total: float\n");
    assert_eq!(verdict(&total, "from shop import Order, Bill\nprint(order.cents, bill.total)\n", true).0, "unknown");
    let id = asked("ts", "export interface A { id: string; x: string }\nexport interface B { id: string }", "export interface A { x: string }\nexport interface B { id: string }");
    assert_eq!(verdict(&id, "import { B } from './m'\nshow(b.id)", true).0, "unknown");
}

#[test]
fn only_calls_of_the_function_itself_are_counted() {
    let more = asked("ts", "export function send(to: string): void {}", "export function send(to: string, body: string): void {}");
    let v = |text: &str| verdict(&more, &format!("import {{ send }} from './mail'\n{text}"), true).0;
    assert_eq!(v("send(to, body)\nsocket.send(data)"), "ok", "a method of something else");
    assert_eq!(v("class Mailer {\n  async send(to: string): Promise<void> {\n    return send(to, this.body)\n  }\n}"), "ok", "a method of its own");
    assert_eq!(v("if (send(to)) {}\nmail.send(to, body)"), "missing");
    assert_eq!(verdict(&more, "import * as mail from './mail'\nmail.send(to)", true).0, "missing");
}

#[test]
fn a_file_that_was_adapted_is_told_from_one_that_was_not() {
    // names that are gone, and fields to give
    let old = "export interface LoginRequest { email: string; password: string; remember?: boolean }\nexport function legacyLogin(u: string) {}\napp.post('/api/v1/login', h)";
    let gone = asked("ts", old, "export interface LoginRequest { email: string; password: string; tenantId: string; sso?: string }");
    let t = |s: &str| verdict(&gone, &format!("import {{ LoginRequest }} from './auth'\n{s}"), true);
    assert_eq!(t("send({ email, password, tenantId })").0, "ok");
    assert_eq!(t("send({ email, password, tenantIdx })").0, "missing", "whole words only");
    let (v, why, _) = t("legacyLogin(u); fetch('/api/v1/login')");
    assert_eq!(v, "missing");
    assert!(why.contains("still uses `legacyLogin`") && why.contains("still uses `/api/v1/login`") && why.contains("does not use `tenantId` yet"), "{why}");
    // a renamed Python field, and a Rust one
    let py = asked("py", "class Order(BaseModel):\n    total: float\n", "class Order(BaseModel):\n    total_cents: int\n");
    assert!(can_check(&py));
    assert_eq!(verdict(&py, "from shop import Order\nprint(o.total)", true).0, "missing");
    assert_eq!(verdict(&py, "from shop import Order\nOrder(total_cents=1)", true).0, "ok");
    assert_eq!(verdict(&py, "from shop import Order\ndef total(o): return o.total\n", true).0, "missing");
    assert_eq!(verdict(&py, "from shop import Order\ndef total(o): return o.total_cents\nprint(total(o))\n", true).0, "ok", "its own `total`");
    let rs = asked("rs", "pub struct Order { pub total: f64 }", "pub struct Order { pub total_cents: u64 }");
    assert_eq!(verdict(&rs, "o.total", true).0, "missing");
    assert_eq!(verdict(&rs, "o.total_cents", true).0, "ok");
    // a variant that changed is not one that went
    let variant = asked("rs", "pub enum Body { A { id: String }, B(u8), C }", "pub enum Body { A { id: String, #[serde(default)] at: u64 }, #[serde(rename = \"b\")] B(u8) }");
    assert_eq!(variant.into_iter().map(|a| (a.users, a.what)).collect::<Vec<_>>(), [(vec!["Body".to_string()], What::Fit), (vec!["C".into()], What::Drop("C".into()))]);
    // a parameter more: calls are counted
    let more = asked("ts", "export function send(to: string): void {}", "export function send(to: string, body: string): void {}");
    assert!(can_check(&more));
    let (v, why, _) = verdict(&more, "import { send } from './mail'\nsend(f(1, 2))", true);
    assert_eq!((v.as_str(), why.as_str()), ("missing", "calls `send` with 1 argument, and it takes 2"));
    assert_eq!(verdict(&more, "send(f(1, 2), 'a, b')", true).0, "ok");
    assert_eq!(verdict(&more, "send(...all)", true).0, "unknown");
    // a change names do not show is not guessed at, and opens no problem
    let fit = asked("ts", "export function send(to: string): void {}", "export function send(to: number): void {}");
    assert!(!can_check(&fit));
    assert_eq!(verdict(&fit, "send(1)", true).0, "unknown");
    // the type is gone: its members are not looked for one by one
    let class = asked("ts", "export class Session { user: User }\nexport const x = 1", "export const x = 1");
    assert_eq!(verdict(&class, "const user = 1", true).0, "ok");
}

/// Lines of a machine that withholds its API are fingerprints: only an addition is known for one.
#[test]
fn fingerprints_say_nothing_but_that_something_went() {
    let v = |x: &[&str]| x.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert!(asks_nothing(&[], &v(&["api#1"]), &v(&["api#1"])));
    let a = asks(&v(&["api#1"]), &v(&["api#2"]), &v(&["api#2"]));
    assert!(!a.is_empty() && !can_check(&a) && verdict(&a, "x", true).2);
    assert!(!asks_nothing(&[], &[], &[]), "a change State cannot spell out");
}

/// A machine of the last release, or a log it wrote, knows some lines of a surface in another form, or not
/// at all: a line it never had is not told as gone.
#[test]
fn a_line_the_last_release_did_not_write_is_no_break_for_it() {
    let cases: &[(&str, &str, &str, &[&str])] = &[
        ("py", "class Order(Model):\n    total = F()\n", "class Order(Model):\n    amount = F()\n", &["class Order(Model)"]),
        ("ts", "interface P { a: string }\nexport function f(p: P) {}", "interface P { a: string; b: string }\nexport function f(p: P) {}", &["export function f(p: P)"]),
        ("ts", "export const { a, b } = api", "export const { a } = api", &["export const { a, b }"]),
        ("ts", "function B(p: P) {}\nexport default memo(B)", "function B(p: Q) {}\nexport default memo(B)", &["export default"]),
    ];
    for (ext, old, new, theirs) in cases {
        let (removed, added, now) = diff(ext, old, new);
        assert!(!removed.is_empty());
        let cc = crate::changes::ContractChange { removed, added, exports: now.clone(), ..Default::default() };
        let theirs: BTreeSet<String> = theirs.iter().map(|l| l.to_string()).collect();
        let (gone, new) = cc.news(Some(&theirs), &BTreeSet::new(), Some(&now.iter().cloned().collect()), None);
        assert!(asks(&gone, &new, &now).is_empty(), "{old}: {gone:?} {new:?}");
    }
}

/// The check runs inside the hook of the edit: a long test file must not hold it up.
#[test]
fn a_long_file_is_checked_in_one_pass() {
    let more = asked("ts", "export function send(to: string): void {}", "export function send(to: string, body: string): void {}");
    let text = "it('sends', () => { const r = send(address, 'hello'); expect(r).toEqual({ a: 1, b: [1, 2, 3] }) })\n".repeat(3000);
    let start = std::time::Instant::now();
    assert_eq!(verdict(&more, &text, true).0, "ok");
    assert!(start.elapsed().as_secs() < 3, "{:?}", start.elapsed());
}

/// A file that has the changed type only through `save` and `current` of a file in between.
#[test]
fn a_type_from_a_file_in_between_asks_only_what_the_text_shows() {
    let between: Lines = ["export function current(): User", "export function save(user: User): void", "export function rename(id: string, name: string): void"].map(String::from).into();
    let old = "export interface User { id: string; name: string; nick?: string }";
    let (renamed, required, optional) = (old.replace("name:", "full:"), old.replace(" }", "; mail: string }"), old.replace(" }", "; mail?: string }"));
    let concerned = |new: &str, text: &str| {
        let (removed, added, now) = diff("ts", old, new);
        let mut has = BTreeSet::new();
        names(text, &mut |n| {
            has.insert(n.to_string());
        });
        !of_type_between(asks(&removed, &added, &now), &now, &between.iter().collect::<Vec<_>>(), &|n| has.contains(n)).is_empty()
    };
    assert!(concerned(&renamed, "show(current().name)"));
    assert!(!concerned(&renamed, "const name = 1; show(current())"));
    assert!(concerned(&required, "save({ id: '1', name })"));
    assert!(!concerned(&optional, "save({ id: '1', name })"));
    // it hands on what it has, reads one, calls something that takes none, or leaves out a field
    for text in ["save(current())", "const u = current(); show(u.id, u.name)", "rename(id, name)", "save({ id: '1', ...rest })"] {
        assert!(!concerned(&required, text), "{text}");
    }
}

/// A record that takes what it does not name from another one has every new field already; that a
/// field became private it feels all the same.
#[test]
fn a_new_field_asks_nothing_of_a_record_that_takes_the_rest() {
    let more = asked("rs", "pub struct Login { pub email: String }", "pub struct Login { pub email: String, pub tenant: String }");
    let v = |text: &str| verdict(&more, text, true);
    assert_eq!(v("let l = Login { email };").0, "missing");
    let (verdict_, why, concerned) = v("let l = Login { email: f(a, b), ..Default::default() };");
    assert!(verdict_ == "ok" && !concerned, "{why}");
    assert_eq!(v("let l = Login { email, ..base }; let m = Login { email };").0, "missing", "one of the two lacks it");
    let private = asked("rs", "pub struct Login { pub email: String }", "pub struct Login { pub email: String, tenant: String }");
    assert!(verdict(&private, "let l = Login { email, ..base };", true).2, "nobody else can build one now");
}

/// One more field to give is asked of who writes the record, not of everybody who calls something that
/// the type leads to: most of them have the record from elsewhere and only read it.
#[test]
fn a_new_field_is_asked_of_who_writes_the_record() {
    let old = "export interface Face { id: string; area: number; flat: boolean }\nexport function faces(k: Kernel): Face[] {}\nexport function draw(f: Face): void {}";
    let more = asked("ts", old, &old.replace("flat: boolean", "flat: boolean; carried: boolean"));
    let v = |text: &str| verdict(&more, text, true);
    assert_eq!(v("import { faces } from './kernel'\nexpect(faces(k).length).toBe(6)\nexpect(faces(k)[0].area).toBe(2)"), ("ok".into(), "does not use `Face`".into(), false));
    assert!(!v("import { draw, faces } from './kernel'\nfaces(k).forEach(draw)").2);
    assert_eq!(v("import { draw } from './kernel'\ndraw({ id: 'f1', area: 2, flat: true })").0, "missing");
    assert_eq!(v("import { draw } from './kernel'\ndraw({ id: 'f1', area: 2, flat: true, carried: false })").0, "ok");
    assert_eq!(v("import { Face } from './kernel'\nconst f: Face = { id: 'f1', area: 2, flat: true }").0, "missing");
}

/// Changes that a compiler lets pass wherever the old API was used, each beside one that it does not.
#[test]
fn what_takes_more_or_gives_more_asks_nothing() {
    let told = |ext: &str, old: &str, new: &str| !asked(ext, old, new).is_empty();
    let cases = [
        ("ts", "export function f(a: string, b: 'x' | 'y'): void {}", "export function f(a: string | null, b: 'x' | 'y' | 'z'): void {}", "export function f(a: string, b: 'x' | 'z'): void {}"),
        ("ts", "export function f(a: Rest & { id: string }) {}", "export function f(a: Rest & { id?: string; on?: boolean }) {}", "export function f(a: Rest & { id: string; on: boolean }) {}"),
        ("ts", "export function f(a: Partial<Pick<Song, 'title' | 'key'>>) {}", "export function f(a: Partial<Pick<Song, 'title' | 'bpm' | 'key'>>) {}", "export function f(a: Partial<Pick<Song, 'title'>>) {}"),
        ("ts", "export async function f(): Promise<{ a: string }> {}", "export async function f(): Promise<{ a: string; b: number }> {}", "export async function f(): Promise<{ b: number }> {}"),
        ("ts", "export function f(): { error: string } | { id: string } {}", "export function f(): { error: string } | { id: string; undo?: string } {}", "export function f(): { error: string } | { id: string } | null {}"),
        ("ts", "export function f(): void {}", "export function f(): boolean {}", "export async function f(): Promise<void> {}"),
        ("ts", "export const f = z.object({ v: z.enum(['a', 'b']) })", "export const f = z.object({ v: z.enum(['a', 'c', 'b']) })", "export const f = z.object({ v: z.enum(['a']) })"),
        ("ts", "export interface P { on(e: 'a'): void; on(e: 'b'): void }", "export interface P { on(e: 'a'): void; on(e: 'c'): void; on(e: 'b'): void }", "export interface P { on(e: 'a'): void; on(e: 'c'): void }"),
        ("py", "def f(a: int, b: str) -> None: pass", "def f(a: int | float, b: str | list[str]) -> bool: pass", "def f(a: int, b: list[str]) -> None: pass"),
    ];
    for (ext, old, more, other) in cases {
        assert!(!told(ext, old, more), "{more}");
        assert!(told(ext, old, other), "{other}");
    }
    // a value that a function gives has no more to be one of these
    assert!(told("ts", "export function f(): string {}", "export function f(): string | null {}"));
    assert!(told("go", "package a\nfunc F(a int) {}", "package a\nfunc F(a int) error {}"));
}

/// A file that has a record from elsewhere names a field or two of it; one that writes a whole one names
/// them all, and of one that names none it cannot be told.
#[test]
fn a_new_field_is_nothing_to_who_only_reads_the_record() {
    let old = "export interface Settings { size: number; dark: boolean; name: string }";
    let more = asked("ts", old, &old.replace("}", "; snap: number }"));
    let concerned = |text: &str| verdict(&more, &format!("import type {{ Settings }} from './types';\n{text}"), true).2;
    assert!(!concerned("export function show(s: Settings) { draw(s.size); }"));
    assert!(concerned("const s: Settings = { size: 1, dark: true, name };"));
    assert!(concerned("const s: Settings = load();"));
    // two fields at once: the record names neither yet
    let two = asked("ts", old, &old.replace("}", "; snap: number; grid: number }"));
    assert!(verdict(&two, "import type { Settings } from './types';\nconst s: Settings = { size: 1, dark: true, name };", true).2);
    assert!(!verdict(&two, "import type { Settings } from './types';\nexport function show(s: Settings) { draw(s.size); }", true).2);
}

/// The word of a member in a comment, in a sentence or as a name of the file's own is no use of it.
#[test]
fn a_member_is_used_where_something_has_it() {
    let shape = "export interface Board { plan(id: string): string; width: number; id: string }";
    let gone = asked("ts", shape, "export interface Board { id: string }");
    let uses = |text: &str| verdict(&gone, &format!("import type {{ Board }} from './board';\n{text}"), true).2;
    for text in ["show(b.width);", "show(b?.width);", "const { width } = b;", "const b = {\n  id, // as it is\n  width: 1,\n};", "<Panel width={1} />", "b['width']", "type W = Pick<Board, 'width'>;", "class Own implements Board {\n  plan(id: string) { return id; }\n}"] {
        assert!(uses(text), "{text}");
    }
    for text in ["// the width of it, by plan", "edge('survey-plan');", "say('no plan yet');", "const width = 1;\nshow(width);"] {
        assert!(!uses(text), "{text}");
    }
    let py = asked("py", "class Job:\n    def run(self, a): pass\n", "class Job:\n    def run(self, a, b): pass\n");
    let uses = |text: &str| verdict(&py, &format!("from job import Job\n{text}"), true).2;
    assert!(uses("class Own(Job):\n    def run(self, a): pass\n") && uses("job.run(1)\n"));
    assert!(!uses("# a run of it\nrun = 1\nprint(run)\n"));
    // of a record that came from elsewhere: nothing it imports leads to the type
    let py = asked("py", "class Mark(TypedDict):\n    cite: str\ndef other(): pass\n", "class Mark(TypedDict):\n    pass\ndef other(): pass\n");
    let uses = |text: &str| {
        let mut all = BTreeSet::new();
        names(text, &mut |n| {
            all.insert(n.to_string());
        });
        !concerning(py.clone(), &Uses { has: &|n| all.contains(n), takes: &|n| Some(n == "other"), imports: true }).is_empty()
    };
    assert!(uses("item['cite']") && uses("item.get('cite')") && uses("item.cite") && !uses("[\"cite\", 1]") && !uses("# cite it"));
}
