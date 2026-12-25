//! Whether two changes of one repository meet: what one altered and the other uses, by names, function
//! by function. Nothing is run and no type is worked out, so this is a judgement: it warns of a name that
//! only happens to be the same, and it does not see what goes through several calls, through data, or
//! through a name that is put together at run time.

use super::kinds::{kind, Family, Kind};
use crate::analyze::MAX_FILE;
use crate::git::{command, git};
use crate::index::fnv64;
use crate::syntax::functions::last_name;
use crate::syntax::parts::{parts, Kind as Item, Parts, Use};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock};

/// More code than this in one change is not read: an agent does not wait for it.
const MOST_FILES: usize = 400;
const MOST_BYTES: usize = 12 * 1024 * 1024;

/// Two states of a repository. `to`: None is what lies in the folder.
#[derive(Clone, Copy, Debug)]
pub struct Change<'a> {
    pub from: &'a str,
    pub to: Option<&'a str>,
}

#[derive(Debug, PartialEq)]
pub enum Verdict {
    /// nothing that one alters is changed or used by the other
    Clear,
    Meet(Vec<Meeting>),
    /// State cannot tell. Some: a file that can matter to all code, what it is, and whether it is the
    /// other side's.
    Unsure(Option<(String, &'static str, bool)>),
}

/// How two changes meet at one name.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum How {
    /// they altered it, and `mine` (a function or type; empty: the file) uses it
    TheyAltered,
    /// mine altered it, and theirs uses it
    IAltered,
    /// both altered it
    Both,
    /// both made one of this name
    BothNew,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Meeting {
    pub how: How,
    /// `grouper()`, `Stats`, `.minimum`
    pub what: String,
    pub name: String,
    /// its path in its file, and that file
    pub path: String,
    pub file: String,
    /// it is there no more
    pub gone: bool,
    /// what uses it, and where
    pub user: String,
    pub user_file: String,
}

/// A file as one change has it before and after.
struct Changed {
    path: String,
    old: Option<Text>,
    new: Option<Text>,
}

struct Text {
    lines: Vec<u64>,
    parts: Arc<Parts>,
}

/// One side: the code files it changed, and the others.
struct Side {
    code: Vec<(Family, Changed)>,
    everywhere: Option<(String, &'static str)>,
    unknown: bool,
}

impl Side {
    fn is_empty(&self) -> bool {
        self.code.is_empty() && self.everywhere.is_none() && !self.unknown
    }
}

/// (path, blob before, blob after); an empty id: no file. `-`: what lies in the folder.
pub type Raw = (String, String, String);

pub fn raw(root: &str, c: Change) -> Option<Vec<Raw>> {
    let mut args = vec!["diff", "--raw", "-z", "--no-renames", "--no-abbrev", "--ignore-submodules", "--no-ext-diff", c.from];
    args.extend(c.to);
    args.push("--");
    let out = git(root, &args)?;
    let mut fields = out.split('\0').filter(|f| !f.is_empty());
    let mut all = Vec::new();
    while let (Some(head), Some(path)) = (fields.next(), fields.next()) {
        let h: Vec<&str> = head.split(' ').collect();
        let [_, _, old, new, status] = h[..] else { return None };
        let id = |s: &str| if s.bytes().all(|b| b == b'0') { String::new() } else { s.to_string() };
        let new = if c.to.is_none() && id(new).is_empty() && !status.starts_with('D') { "-".into() } else { id(new) };
        all.push((path.to_string(), id(old), new));
    }
    Some(all)
}

/// The texts of these blobs. One that is too large to be read is left out.
pub fn blobs(root: &str, ids: BTreeSet<&str>) -> Option<HashMap<String, String>> {
    if ids.is_empty() {
        return Some(HashMap::new());
    }
    let mut child = command(root).args(["cat-file", "--batch"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let asked = ids.iter().map(|i| format!("{i}\n")).collect::<String>();
    let mut stdin = child.stdin.take()?;
    // (git answers while it is asked)
    let writer = std::thread::spawn(move || stdin.write_all(asked.as_bytes()));
    let mut out = BufReader::new(child.stdout.take()?);
    let (mut all, mut bytes) = (HashMap::new(), 0);
    for id in &ids {
        let mut head = String::new();
        out.read_line(&mut head).ok()?;
        let Some(size) = head.trim_end().rsplit(' ').next().and_then(|n| n.parse::<u64>().ok()) else { continue };
        let mut text = Vec::new();
        if size > MAX_FILE {
            std::io::copy(&mut out.by_ref().take(size + 1), &mut std::io::sink()).ok()?;
            continue;
        }
        out.by_ref().take(size + 1).read_to_end(&mut text).ok()?;
        text.pop();
        bytes += text.len();
        if bytes > MOST_BYTES {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        all.insert(id.to_string(), String::from_utf8_lossy(&text).into_owned());
    }
    let _ = writer.join();
    let _ = child.wait();
    Some(all)
}

/// The parts of texts that were read lately: twelve agents that merge one main read the same files.
fn read(ext: &str, text: &str) -> Option<Arc<Parts>> {
    static LATELY: OnceLock<Mutex<(HashMap<u64, Arc<Parts>>, usize)>> = OnceLock::new();
    const KEPT: usize = 6 * 1024 * 1024;
    let key = fnv64(text.as_bytes()) ^ fnv64(ext.as_bytes()).rotate_left(7);
    let lately = LATELY.get_or_init(Default::default);
    let known = lately.lock().unwrap_or_else(|e| e.into_inner()).0.get(&key).cloned();
    if known.is_some() {
        return known;
    }
    let p = Arc::new(parts(ext, text)?);
    let mut l = lately.lock().unwrap_or_else(|e| e.into_inner());
    if l.1 + text.len() > KEPT {
        *l = Default::default();
    }
    l.1 += text.len();
    l.0.insert(key, p.clone());
    Some(p)
}

fn side(root: &str, files: Vec<Raw>, texts: &HashMap<String, String>) -> Side {
    let mut s = Side { code: vec![], everywhere: None, unknown: false };
    for (path, old, new) in files {
        let family = match kind(&path) {
            Kind::Harmless => continue,
            Kind::Everywhere(what) => {
                s.everywhere.get_or_insert((path, what));
                continue;
            }
            Kind::Unknown => {
                s.unknown = true;
                continue;
            }
            Kind::Code(f) => f,
        };
        let ext = path.rsplit('.').next().unwrap_or("");
        let mut lost = false;
        let mut text = |id: &str| -> Option<Text> {
            let disk;
            let t = match id {
                "" => return None,
                "-" => {
                    disk = std::fs::read_to_string(Path::new(root).join(&path)).ok().filter(|t| t.len() as u64 <= MAX_FILE);
                    disk.as_ref()
                }
                id => texts.get(id),
            };
            let read = t.and_then(|t| Some(Text { lines: t.lines().map(|l| fnv64(l.trim().as_bytes())).collect(), parts: read(ext, t)? }));
            lost |= read.as_ref().is_none_or(|t| t.parts.broken);
            read
        };
        let (old, new) = (text(&old), text(&new));
        // (one that does not parse, or is too large, may say less than there is)
        s.unknown |= lost;
        s.code.push((family, Changed { path, old, new }));
    }
    s
}

/// A name that a change altered.
struct Altered<'a> {
    name: &'a str,
    /// it is a method or a field: it is used behind a dot
    member: bool,
    /// it is no longer imported: that matters in its own file only
    here_only: bool,
    path: String,
    call: bool,
    gone: bool,
    family: Family,
    file: &'a str,
}

/// What stands for its class when it is altered: who makes one calls the class.
fn makes(name: &str) -> bool {
    matches!(name, "new" | "constructor") || name.starts_with("__") && name.ends_with("__")
}

fn altered<'a>(family: Family, c: &'a Changed) -> Vec<Altered<'a>> {
    static NONE: OnceLock<Parts> = OnceLock::new();
    let Some(old) = c.old.as_ref().map(|t| &*t.parts) else { return vec![] };
    let new = c.new.as_ref().map(|t| &*t.parts).unwrap_or_else(|| NONE.get_or_init(Default::default));
    let mut out: BTreeMap<String, Altered> = BTreeMap::new();
    let mut add = |path: &'a str, gone: bool, call: bool| {
        let (class, last) = path.rsplit_once('.').map(|(c, l)| (Some(last_name(c)), l)).unwrap_or((None, path));
        let (name, member) = match class {
            Some(class) if makes(last) => (class, false),
            Some(_) => (last, true),
            None => (last, false),
        };
        let a = out.entry(path.to_string()).or_insert(Altered { name, member, here_only: false, path: path.to_string(), call, gone, family, file: &c.path });
        a.gone |= gone;
    };
    for (path, prints) in &old.functions {
        let now = new.functions.get(path);
        if now != Some(prints) {
            add(path, now.is_none(), true);
        }
    }
    for ((kind, path), tokens) in &old.others {
        let now = new.others.get(&(*kind, path.clone()));
        if now == Some(tokens) {
            continue;
        }
        match kind {
            Item::Head if new.functions.contains_key(path) || !old.functions.contains_key(path) => add(path, false, old.functions.contains_key(path)),
            // (it went with its function)
            Item::Head => {}
            Item::Type => add(path, now.is_none(), false),
            Item::Impl => add(path.split(' ').next().unwrap_or(""), false, false),
            // a list that only grew is as good as it was
            Item::Value if now.is_some_and(|n| grew(tokens, n)) => {}
            Item::Value => add(path, now.is_none(), false),
        }
    }
    let have: HashSet<&str> = out.values().map(|a| a.name).collect();
    let loose = |name: &'a String, member: bool, here_only: bool| Altered { name, member, here_only, path: name.clone(), call: false, gone: true, family, file: &c.path };
    let mut more: Vec<Altered> = old.fields.difference(&new.fields).filter(|f| !have.contains(f.as_str())).map(|f| loose(f, true, false)).collect();
    more.extend(old.exported.difference(&new.exported).filter(|n| !have.contains(n.as_str())).map(|n| loose(n, false, false)));
    // what catches an error by its name waits for one that no longer comes
    let errors = old.errors.iter().filter(|e| !new.errors.contains(e) && new.functions.contains_key(&e.0));
    more.extend(errors.map(|(of, error)| Altered { name: error, member: false, here_only: false, path: format!("{of} {error}"), call: false, gone: true, family, file: &c.path }));
    let imports = |p: &'a Parts| p.imported.iter().map(|(n, _)| n).collect::<BTreeSet<&'a String>>();
    if c.new.is_some() {
        let now: BTreeSet<&str> = new.imported.iter().map(|(n, _)| n.as_str()).collect();
        more.extend(imports(old).into_iter().filter(|n| !now.contains(n.as_str())).map(|n| loose(n, false, true)));
    } else {
        // the module itself
        let stem = c.path.rsplit('/').next().and_then(|f| f.split('.').next()).unwrap_or("");
        more.push(Altered { name: stem, member: false, here_only: false, path: stem.to_string(), call: false, gone: true, family, file: &c.path });
    }
    out.into_values().chain(more).filter(|a| !a.name.is_empty()).collect()
}

fn all_altered(s: &Side) -> Vec<Altered<'_>> {
    s.code.iter().flat_map(|(family, c)| altered(*family, c)).collect()
}

/// Whether `new` has all of `old` in its order.
fn grew(old: &[u64], new: &[u64]) -> bool {
    let mut new = new.iter();
    old.iter().all(|t| new.any(|n| n == t))
}

/// The lines of the new text that the old one has not (or not as often).
fn added(c: &Changed) -> HashSet<u32> {
    let mut count: HashMap<u64, i32> = HashMap::new();
    let Some(new) = &c.new else { return HashSet::new() };
    new.lines.iter().for_each(|l| *count.entry(*l).or_default() += 1);
    c.old.iter().flat_map(|o| &o.lines).for_each(|l| *count.entry(*l).or_default() -= 1);
    new.lines.iter().enumerate().filter(|(_, l)| count[l] > 0).map(|(i, _)| i as u32 + 1).collect()
}

/// What a side uses in the lines it added.
struct Uses<'a> {
    family: Family,
    file: &'a str,
    parts: &'a Parts,
    by_name: HashMap<&'a str, Vec<&'a Use>>,
}

fn uses(s: &Side) -> Vec<Uses<'_>> {
    let all = s.code.iter().filter_map(|(family, c)| Some((*family, c, &*c.new.as_ref()?.parts)));
    all.map(|(family, c, parts)| {
        let lines = added(c);
        let mut by_name: HashMap<&str, Vec<&Use>> = HashMap::new();
        for u in parts.uses.iter().chain(&parts.methods).filter(|u| lines.contains(&u.line)) {
            by_name.entry(&u.name).or_default().push(u);
        }
        Uses { family, file: &c.path, parts, by_name }
    }).collect()
}

/// Names that the types of the languages themselves have: `.get(` says little of whose it is.
fn common(name: &str) -> bool {
    const ALL: &[&str] = &[
        "add", "all", "any", "append", "apply", "args", "as_mut", "as_ref", "as_str", "bind", "build", "call", "catch", "clear", "clone", "close", "cmp", "code", "collect", "concat", "contains", "copy", "count", "create", "data", "decode", "default", "delete", "drop", "dump", "dumps", "emit",
        "encode", "end", "endswith", "entries", "eq", "error", "every", "execute", "exists", "exit", "expect", "extend", "fetch", "fill", "filter", "find", "first", "flush", "fmt", "forEach", "format", "from", "get", "group", "has", "hash", "head", "id", "includes", "index", "indexOf",
        "info", "init", "insert", "into", "is_empty", "items", "iter", "join", "key", "keys", "kind", "last", "len", "length", "level", "line", "lines", "list", "load", "loads", "log", "main", "map", "match", "max", "message", "min", "name", "new", "next", "now", "ok", "on", "open",
        "options", "parent", "parse", "path", "pop", "post", "print", "push", "put", "query", "read", "reduce", "remove", "render", "replace", "reset", "result", "reverse", "root", "run", "save", "search", "seek", "send", "set", "setup", "shape", "size", "slice", "some", "sort",
        "source", "split", "start", "startswith", "state", "status", "stop", "strip", "sub", "sum", "tail", "test", "text", "then", "title", "toString", "to_string", "trim", "type", "unwrap", "update", "url", "value", "values", "warn", "width", "write", "Close", "Error", "Errorf", "Get", "Len", "New", "Print", "Printf", "Println", "Read", "Run", "Set", "String", "Write",
    ];
    name.len() < 3 || ALL.contains(&name)
}

/// Whether this use may mean what was altered.
fn means(a: &Altered, by: &Uses, u: &Use) -> bool {
    if a.here_only {
        return a.file == by.file && !u.member;
    }
    if a.member && !u.member {
        return false;
    }
    if a.file == by.file {
        return true;
    }
    // a file that has one of this name itself means that (in Go the whole package shares its names)
    if !u.member && a.family != Family::Go && (by.parts.functions.contains_key(a.name) || [Item::Type, Item::Value].iter().any(|k| by.parts.others.contains_key(&(*k, a.name.to_string())))) {
        return false;
    }
    if u.member && common(a.name) {
        // its class, or its module, has to be known there
        let class = a.path.rsplit_once('.').map(|(c, _)| last_name(c));
        let module = || a.file.trim_end_matches(".py").split(['/', '.']).filter(|p| p.len() > 2);
        let known = |n: &str| by.parts.uses.iter().any(|u| &*u.name == n);
        return match class {
            Some(class) => known(class),
            None => module().any(known),
        };
    }
    true
}

fn shown(a: &Altered) -> String {
    if let Some((of, error)) = a.path.split_once(' ') {
        return format!("{error} in {}()", last_name(of));
    }
    match (a.call, a.member) {
        (true, _) if makes(last_name(&a.path)) => a.name.to_string(),
        (true, _) => format!("{}()", a.name),
        (_, true) => format!(".{}", a.name),
        _ => a.name.to_string(),
    }
}

/// One side's altered names in the lines the other added.
fn crossings(altered: &[Altered], uses: &[Uses], how: How) -> Vec<Meeting> {
    let mut out = Vec::new();
    for a in altered {
        for by in uses.iter().filter(|u| u.family == a.family) {
            // (a function that calls it says more than the import)
            let Some(u) = by.by_name.get(a.name).and_then(|all| all.iter().filter(|u| means(a, by, u)).max_by_key(|u| !u.holder.is_empty())) else { continue };
            let user = if by.parts.functions.contains_key(&*u.holder) { format!("{}()", u.holder) } else { u.holder.to_string() };
            out.push(Meeting { how, what: shown(a), name: a.name.into(), path: a.path.clone(), file: a.file.into(), gone: a.gone, user, user_file: by.file.into() });
        }
    }
    out
}

/// The names that a side made: functions, types and values that were not there.
fn born(family: Family, c: &Changed) -> BTreeSet<&str> {
    let Some(new) = c.new.as_ref().map(|t| &t.parts) else { return BTreeSet::new() };
    let old = c.old.as_ref().map(|t| &t.parts);
    let functions = new.functions.keys().filter(|k| old.is_none_or(|o| !o.functions.contains_key(*k)));
    let others = new.others.keys().filter(|(k, _)| matches!(k, Item::Type | Item::Value)).filter(|k| old.is_none_or(|o| !o.others.contains_key(k))).map(|(_, p)| p);
    // (Go: each file may have its own)
    functions.chain(others).map(String::as_str).filter(|n| family != Family::Go || !matches!(*n, "init" | "main" | "_")).collect()
}

/// The names both make in one place: the later one hides the other, or it does not build.
fn both_new(mine: &Side, theirs: &Side) -> Vec<Meeting> {
    let place = |family: Family, path: &str| if family == Family::Go { path.rsplit_once('/').map(|x| x.0).unwrap_or("").to_string() } else { path.to_string() };
    let mut out = Vec::new();
    for (f, c) in &mine.code {
        for (_, t) in theirs.code.iter().filter(|(g, t)| g == f && place(*g, &t.path) == place(*f, &c.path)) {
            let (a, b) = (born(*f, c), born(*f, t));
            let twice = twice_imported(*f, c, t);
            for name in a.intersection(&b).copied().chain(twice) {
                out.push(Meeting { how: How::BothNew, what: name.to_string(), name: name.to_string(), path: name.to_string(), file: t.path.clone(), gone: false, user: name.to_string(), user_file: c.path.clone() });
            }
        }
    }
    out
}

/// A name that both import now, on lines that git does not see as one: outside Python that does not build.
fn twice_imported<'a>(family: Family, mine: &'a Changed, theirs: &Changed) -> Option<&'a str> {
    if family == Family::Py || mine.path != theirs.path {
        return None;
    }
    let (new, other) = (mine.new.as_ref()?, theirs.new.as_ref()?);
    let made = |t: &Text, old: Option<&Text>, name: &str| {
        let line = t.parts.imported.iter().find(|(n, _)| n == name)?.1 as usize;
        let was = old.is_some_and(|o| o.parts.imported.iter().any(|(n, _)| n == name));
        let near = |i: usize| t.lines.get(i).copied();
        (!was).then(|| (line.checked_sub(2).and_then(near), near(line - 1), near(line)))
    };
    new.parts.imported.iter().map(|(n, _)| n.as_str()).find(|n| {
        let (a, b) = (made(new, mine.old.as_ref(), n), made(other, theirs.old.as_ref(), n));
        a.is_some() && b.is_some() && a != b
    })
}

/// What both altered: the same function of the same file, in places that git could put together.
fn both_altered(mine: &[Altered], theirs: &[Altered]) -> Vec<Meeting> {
    let same = |a: &&Altered| theirs.iter().find(|t| !a.here_only && !t.here_only && t.file == a.file && t.path == a.path);
    mine.iter().filter_map(|a| same(&a).map(|t| (a, t))).map(|(a, t)| Meeting { how: How::Both, what: shown(a), name: a.name.into(), path: a.path.clone(), file: a.file.into(), gone: t.gone, user: a.path.clone(), user_file: a.file.into() }).collect()
}

/// Holds what landed against what a branch has of its own.
pub fn judge(root: &str, theirs: Change, mine: Change) -> Verdict {
    let (Some(t), Some(m)) = (raw(root, theirs), raw(root, mine)) else { return Verdict::Unsure(None) };
    let is_code = |r: &&Raw| matches!(kind(&r.0), Kind::Code(_));
    // (one of them with nothing but texts and pictures: whatever the other did)
    if [&t, &m].iter().any(|s| s.iter().all(|r| kind(&r.0) == Kind::Harmless)) {
        return Verdict::Clear;
    }
    if [&t, &m].iter().any(|s| s.iter().filter(is_code).count() > MOST_FILES) {
        return Verdict::Unsure(None);
    }
    let ids = t.iter().chain(&m).filter(is_code).flat_map(|r| [r.1.as_str(), r.2.as_str()]).filter(|i| i.len() > 1).collect();
    let Some(texts) = blobs(root, ids) else { return Verdict::Unsure(None) };
    let (t, m) = (side(root, t, &texts), side(root, m, &texts));
    drop(texts);
    let meetings = compare(&t, &m);
    if !meetings.is_empty() {
        return Verdict::Meet(meetings);
    }
    match (&t.everywhere, &m.everywhere) {
        _ if t.is_empty() || m.is_empty() => Verdict::Clear,
        (Some((f, what)), _) => Verdict::Unsure(Some((f.clone(), what, true))),
        (_, Some((f, what))) => Verdict::Unsure(Some((f.clone(), what, false))),
        _ if t.unknown || m.unknown => Verdict::Unsure(None),
        _ => Verdict::Clear,
    }
}

fn compare(theirs: &Side, mine: &Side) -> Vec<Meeting> {
    let (ta, ma) = (all_altered(theirs), all_altered(mine));
    let (tu, mu) = (uses(theirs), uses(mine));
    let mut out = crossings(&ta, &mu, How::TheyAltered);
    out.extend(crossings(&ma, &tu, How::IAltered));
    out.extend(both_altered(&ma, &ta));
    out.extend(both_new(mine, theirs));
    let mut said = HashSet::new();
    // (a stub says what its module says)
    out.retain(|m| said.insert((m.path.clone(), m.user_file.trim_end_matches('i').to_string())));
    out
}

/// Which of these commits, the last one first, altered what a meeting is about.
pub fn altered_by<'a>(root: &str, commits: impl Iterator<Item = &'a str>, m: &Meeting) -> Option<&'a str> {
    let commits: Vec<&str> = commits.take(12).collect();
    if commits.len() < 2 {
        return commits.first().copied();
    }
    let spec = |c: &str, before: bool| format!("{c}{}:{}", if before { "^" } else { "" }, m.file);
    let specs: Vec<String> = commits.iter().flat_map(|c| [spec(c, true), spec(c, false)]).collect();
    let texts = blobs(root, specs.iter().map(String::as_str).collect())?;
    let family = match kind(&m.file) {
        Kind::Code(f) => f,
        _ => return None,
    };
    let ext = m.file.rsplit('.').next().unwrap_or("");
    let text = |spec: String| texts.get(&spec).and_then(|t| Some(Text { lines: t.lines().map(|l| fnv64(l.trim().as_bytes())).collect(), parts: read(ext, t)? }));
    commits.into_iter().find(|c| {
        let one = Changed { path: m.file.clone(), old: text(spec(c, true)), new: text(spec(c, false)) };
        match m.how {
            How::TheyAltered | How::Both => altered(family, &one).iter().any(|a| a.path == m.path),
            How::IAltered => uses(&Side { code: vec![(family, one)], everywhere: None, unknown: false })[..].iter().any(|u| u.by_name.contains_key(m.name.as_str())),
            How::BothNew => born(family, &one).contains(m.path.as_str()),
        }
    })
}
