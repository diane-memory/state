use super::*;

fn prints(ext: &str, src: &str) -> Vec<Func> {
    facts(ext, src).unwrap().functions.all.into_vec()
}

fn one(ext: &str, src: &str) -> Func {
    let mut all = prints(ext, src);
    assert_eq!(all.len(), 1, "{all:?}");
    all.remove(0)
}

#[test]
fn a_function_goes_by_its_class_and_where_it_is_made() {
    let names = |ext: &str, src: &str| prints(ext, src).into_iter().map(|f| f.name.clone()).collect::<Vec<_>>();
    let ts = "export function load(id) { function inner() {} }\nexport class Store { get = () => 1; async put(x) { return x } static #own() {} }\nconst users = { load: async () => 1, save() {} };\nexport const page = memo(() => <a/>);\nexport default function () {}\nexports.run = function (a) { return a };\ndeclare function not(a): void;\n";
    assert_eq!(names("tsx", ts), ["load", "load.inner", "Store.get", "Store.put", "Store.own", "users.load", "users.save", "page", "default", "run"]);
    assert_eq!(names("py", "def a():\n    def b(): pass\nclass C(D):\n    @property\n    def x(self): return 1\n    async def y(self): pass\n"), ["a", "a.b", "C.x", "C.y"]);
    assert_eq!(names("rs", "fn a() {}\nimpl<T> Store<T> { pub fn get(&self) {} }\nimpl Drop for Engine { fn drop(&mut self) {} }\ntrait T { fn has(&self) -> bool { true } fn not(&self); }\nmod tests { fn t() {} }\n"), ["a", "Store.get", "Engine.drop", "T.has", "t"]);
    assert_eq!(names("go", "package a\nfunc Run() {}\nfunc (s *Store[T]) Get(id string) int { return 0 }\nfunc (Store) Put() {}\n"), ["Run", "Store.Get", "Store.Put"]);
    assert!(names("pyi", "def a(): ...\n").is_empty());
}

#[test]
fn spaces_comments_and_what_a_formatter_does_change_nothing() {
    let same = |ext: &str, a: &str, b: &str| {
        let (a, b) = (one(ext, a), one(ext, b));
        assert_eq!((a.exact, a.shape, a.tokens), (b.exact, b.shape, b.tokens), "{ext}");
    };
    same("ts", "export function f(a: number, b = 'x') { return g(a, b); }", "// why\nfunction f(\n  a: number, // one\n  b = \"x\",\n) {\n  /* two */\n  return g(a, b)\n}");
    same("ts", "function f(a) { return a + 1 }", "const f = (a) => { return a + 1 };");
    same("py", "def f(a, b='x'):\n    return g(a, b)\n", "def f(\n    a,\n    b=\"x\",\n):\n    \"\"\"What it does.\"\"\"\n    # why\n    return g(a, b)\n");
    same("rs", "fn f(a: u32) -> u32 { a + 1 }", "/// It adds.\npub(crate) fn f(a: u32,) -> u32 {\n    // one\n    a + 1\n}");
    same("go", "package a\nfunc f(a int) int { return a + 1 }", "package a\n\n// f adds.\nfunc f(a int) int {\n\treturn a + 1 // one\n}\n");
    // the indentation is the code
    let py = |s: &str| one("py", s).exact;
    assert_ne!(py("def f(a):\n    if a:\n        g()\n        h()\n"), py("def f(a):\n    if a:\n        g()\n    h()\n"));
}

#[test]
fn own_names_do_not_count_and_what_it_calls_does() {
    let shape = |ext: &str, s: &str| one(ext, s).shape;
    for (ext, a, renamed, other) in [
        ("ts", "function sum(all: Item[]) { let n = 0; for (const { price } of all) { n += price; } return round(n); }", "function total(items: Item[]) { let t = 0; for (const { price } of items) { t += price; } return round(t); }", "function sum(all: Item[]) { let n = 0; for (const { price } of all) { n += price; } return floor(n); }"),
        ("ts", "function f(send) { return send().then((r) => r.json()) }", "function g(call) { return call().then((x) => x.json()) }", "function f(send) { return send().then((r) => r.text()) }"),
        ("py", "def f(xs):\n    n = 0\n    for x in xs:\n        n += x.price\n    return n\n", "def g(items):\n    t = 0\n    for i in items:\n        t += i.price\n    return t\n", "def g(items):\n    t = 0\n    for i in items:\n        t += i.cost\n    return t\n"),
        ("rs", "fn f(xs: &[u32]) -> u32 { let mut n = 0; for x in xs { n += x; } if let Some(y) = xs.first() { n += y } n }", "fn g(all: &[u32]) -> u32 { let mut t = 0; for i in all { t += i; } if let Some(z) = all.first() { t += z } t }", "fn g(all: &[u32]) -> u32 { let mut t = 0; for i in all { t += i; } if let Some(z) = all.last() { t += z } t }"),
        ("go", "package a\nfunc f(xs []int) (int, error) { n, err := g(xs); for _, x := range xs { n += x }; return n, err }", "package a\nfunc h(all []int) (int, error) { t, e := g(all); for _, i := range all { t += i }; return t, e }", "package a\nfunc h(all []int) (int, error) { t, e := g(all); for _, i := range all { t -= i }; return t, e }"),
    ] {
        assert_eq!(shape(ext, a), shape(ext, renamed), "{a}");
        assert_ne!(shape(ext, a), shape(ext, other), "{other}");
        assert_ne!(one(ext, a).exact, one(ext, renamed).exact);
    }
    // names that change places are no renaming, nor is another text or number
    assert_ne!(shape("ts", "function f(a, b) { return a - b }"), shape("ts", "function f(a, b) { return b - a }"));
    assert_ne!(shape("ts", "function f() { return get('/a', 3) }"), shape("ts", "function f() { return get('/b', 3) }"));
    assert_ne!(shape("py", "def f(): return b'x'\n"), shape("py", "def f(): return 'x'\n"));
    // it calls itself, as the copy does
    assert_eq!(shape("ts", "function f(n) { return n ? f(n - 1) : 0 }"), shape("ts", "function g(n) { return n ? g(n - 1) : 0 }"));
}

/// The prints of a text that was read lately are taken as they were, wherever it stands now.
#[test]
fn a_text_read_before_has_the_same_prints_in_another_place() {
    let store = "class Store {\n  get(id) {\n    const inner = (x) => { return this.all[x] };\n    return inner(id);\n  }\n}\n";
    let first = prints("ts", store);
    let below = prints("ts", &format!("// one\nfunction one(a) {{ return a }}\n{store}"));
    assert_eq!(first.iter().map(|f| (f.name.as_str(), f.line)).collect::<Vec<_>>(), [("Store.get", 2), ("Store.get.inner", 3)]);
    assert_eq!(below.iter().map(|f| (f.name.as_str(), f.line)).collect::<Vec<_>>(), [("one", 2), ("Store.get", 4), ("Store.get.inner", 5)]);
    assert!(std::ptr::eq(&*first[0], &*below[1]), "kept once");
    // the same text in another class goes by that one's name
    let other = prints("ts", &store.replace("Store", "Shelf"));
    assert_eq!((other[1].name.as_str(), other[1].shape), ("Shelf.get.inner", first[1].shape));
    // two functions side by side at the end of a class, an object and a file
    let all = prints("py", "class A:\n    def a(self): return 1\n    def b(self): return 2\n\ndef c(): return 3\ndef d(): return 4\n");
    assert_eq!(prints("py", "class A:\n    def a(self): return 1\n    def b(self): return 2\n\ndef c(): return 3\ndef d(): return 4\n"), all);
    assert_eq!(all.len(), 4);
}

#[test]
fn what_a_function_uses_by_name() {
    let f = one("tsx", "async function f(send) { const x = await send(); log(x.status); return net.retry(LIMIT, <Row/>) }");
    let has = |n: &str| f.names(name_hash(n));
    assert!(has("log") && has(".retry") && has("LIMIT") && has("Row") && has("net"));
    assert!(!has("send") && !has("x") && !has(".status") && !has("retry") && !has("f"));
}

#[test]
fn prints_travel_as_text_and_a_broken_one_is_left_out() {
    let all = facts("rs", include_str!("../index.rs")).unwrap().functions;
    assert!(all.all.len() > 60);
    let v = serde_json::to_value(&all).unwrap();
    assert_eq!(serde_json::from_value::<Functions>(v).unwrap(), all);
    let odd: Functions = serde_json::from_value(serde_json::json!([1, ["f 1 2 a b - -", "f 1 2 a b zz -", "", "f 1", "é 1 2 a b éééé -", "f 1 2 a b 0000000200000001 -"]])).unwrap();
    assert_eq!(odd.all.len(), 1);
    assert!(!serde_json::from_value::<Functions>(serde_json::json!([9, []])).unwrap().readable());
}

/// The functions of every code file below a folder: (file, function).
fn corpus(dir: &std::path::Path) -> Vec<(String, Func)> {
    let mut out = Vec::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let (p, name) = (e.path(), e.file_name().to_string_lossy().to_string());
            if p.is_dir() {
                if !name.starts_with('.') && !["target", "node_modules", "vendor"].contains(&name.as_str()) {
                    todo.push(p);
                }
                continue;
            }
            let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_string();
            let Ok(text) = std::fs::read_to_string(&p) else { continue };
            let rel = p.strip_prefix(dir).unwrap().to_string_lossy().to_string();
            out.extend(facts(&ext, &text).into_iter().flat_map(|f| f.functions.all.into_vec()).map(|f| (rel.clone(), f)));
        }
    }
    out
}

/// What the finder calls copies in real code: `STATE_CORPUS=folder:folder cargo test --release
/// prints_of_real_code -- --ignored --nocapture`.
#[test]
#[ignore]
fn prints_of_real_code() {
    for dir in std::env::var("STATE_CORPUS").unwrap().split(':') {
        let all = corpus(std::path::Path::new(dir));
        println!("== {dir}: {} functions, {} of at least {MIN_COPY} tokens", all.len(), all.iter().filter(|f| f.1.tokens >= MIN_COPY).count());
        for min in [15, 20, 30, 40, 60] {
            let mut by: HashMap<u64, Vec<&(String, Func)>> = HashMap::new();
            all.iter().filter(|f| f.1.tokens >= min).for_each(|f| by.entry(f.1.shape).or_default().push(f));
            let groups: Vec<_> = by.values().filter(|g| g.len() > 1).collect();
            let other_name = groups.iter().filter(|g| g.iter().any(|f| f.1.last_name() != g[0].1.last_name())).count();
            println!("  same shape, >= {min:>3} tokens: {:>4} groups, {:>4} functions, {other_name} groups with different names", groups.len(), groups.iter().map(|g| g.len()).sum::<usize>());
        }
        let long: Vec<&(String, Func)> = all.iter().filter(|f| !f.1.sketch.is_empty()).collect();
        let mut near: Vec<(f32, usize, usize)> = Vec::new();
        for i in 0..long.len() {
            for j in i + 1..long.len() {
                let (a, b) = (long[i], long[j]);
                let inside = |x: &(String, Func), y: &(String, Func)| x.0 == y.0 && y.1.name.starts_with(&format!("{}.", x.1.name));
                let l = a.1.alike(&b.1);
                if l >= 0.3 && a.1.shape != b.1.shape && !inside(a, b) && !inside(b, a) {
                    near.push((l, i, j));
                }
            }
        }
        // (tests of one thing are alike on purpose)
        let is_test = |f: &(String, Func)| f.0.contains("test") || f.1.name.contains("test");
        if std::env::var("NO_TESTS").is_ok() {
            near.retain(|(l, i, j)| !is_test(long[*i]) && !is_test(long[*j]) && *l >= 0.4);
        }
        let with: BTreeSet<usize> = near.iter().filter(|n| n.0 >= ALIKE).flat_map(|n| [n.1, n.2]).collect();
        println!("  {} of the {} with a sketch have another one that is alike (>= {ALIKE})", with.len(), long.iter().filter(|f| std::env::var("NO_TESTS").is_err() || !is_test(f)).count());
        let pairs = long.len() * long.len().saturating_sub(1) / 2;
        for t in [0.4, 0.5, 0.6, 0.7] {
            println!("  alike >= {t}: {} of {pairs} pairs", near.iter().filter(|n| n.0 >= t).count());
        }
        near.sort_by(|a, b| b.0.total_cmp(&a.0));
        let show = std::env::var("SHOW").ok().and_then(|n| n.parse().ok()).unwrap_or(0);
        let step = (near.len() / show.max(1)).max(1);
        for (l, i, j) in near.iter().step_by(step).take(show) {
            let (a, b) = (long[*i], long[*j]);
            println!("    {l:.2} {}:{} {} ({}) ~ {}:{} {} ({})", a.0, a.1.line, a.1.name, a.1.tokens, b.0, b.1.line, b.1.name, b.1.tokens);
        }
        if show > 0 {
            let mut by: HashMap<u64, Vec<&(String, Func)>> = HashMap::new();
            all.iter().filter(|f| f.1.tokens >= 15).for_each(|f| by.entry(f.1.shape).or_default().push(f));
            let mut g: Vec<_> = by.values().filter(|g| g.len() > 1).collect();
            g.sort_by_key(|g| std::cmp::Reverse(g[0].1.tokens));
            if std::env::var("OTHER_NAMES").is_ok() {
                g.retain(|g| g[0].1.tokens >= MIN_COPY && g.iter().any(|f| f.1.last_name() != g[0].1.last_name()));
            }
            for g in g.iter().take(show) {
                println!("    same: {}", g.iter().take(4).map(|f| format!("{}:{} {} ({})", f.0, f.1.line, f.1.name, f.1.tokens)).collect::<Vec<_>>().join(" = "));
            }
        }
    }
}

/// The prints one by one, to look at.
#[test]
#[ignore]
fn prints_of_a_file() {
    let p = std::env::var("STATE_FILE").unwrap();
    for f in facts(p.rsplit('.').next().unwrap(), &std::fs::read_to_string(&p).unwrap()).unwrap().functions.all.iter() {
        println!("{}", f.write());
    }
}

/// How alike a function is to itself after some of its lines were taken out or others put in.
#[test]
#[ignore]
fn prints_of_changed_copies() {
    let mut seed = 7u64;
    let mut next = |n: usize| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) as usize % n
    };
    // (size, changes) -> how alike
    let mut found: BTreeMap<(&str, usize), Vec<f32>> = BTreeMap::new();
    for dir in std::env::var("STATE_CORPUS").unwrap().split(':') {
        for (rel, f) in corpus(std::path::Path::new(dir)).into_iter().step_by(3) {
            let ext = rel.rsplit('.').next().unwrap().to_string();
            let text = std::fs::read_to_string(std::path::Path::new(dir).join(&rel)).unwrap();
            let all: Vec<&str> = text.lines().collect();
            let at = f.line as usize - 1;
            let indent = |l: &str| l.len() - l.trim_start().len();
            // (to the line that is indented as the first: its end)
            let Some(len) = all[at + 1..].iter().position(|l| !l.trim().is_empty() && indent(l) <= indent(all[at])) else { continue };
            if f.sketch.is_empty() || len < 3 || ext == "py" && all[at].trim_end().ends_with('(') {
                continue;
            }
            for changes in 1..=4 {
                let mut lines: Vec<&str> = all[at..=at + 1 + len].to_vec();
                for _ in 0..changes {
                    let i = 1 + next(lines.len() - 2);
                    if next(2) == 0 && lines.len() > 5 { lines.remove(i); } else { lines.insert(i, all[next(all.len())]); }
                }
                let Some(new) = facts(&ext, &lines.join("\n")).and_then(|x| x.functions.all.iter().find(|g| g.last_name() == f.last_name()).cloned()) else { continue };
                let size = if f.tokens < 80 { "a: 40 to 80" } else if f.tokens < 200 { "b: 80 to 200" } else { "c: over 200" };
                found.entry((size, changes)).or_default().push(f.alike(&new));
            }
        }
    }
    for ((size, changes), all) in found {
        let share = |t: f32| 100 * all.iter().filter(|a| **a >= t).count() / all.len();
        println!("{size} tokens, {changes} lines changed ({}): at least 0.4 {}%, 0.5 {}%, 0.6 {}%, 0.7 {}%", all.len(), share(0.4), share(0.5), share(0.6), share(0.7));
    }
}

/// How long the prints of a file take, beside reading it as before.
#[test]
#[ignore]
fn profile_prints() {
    for p in std::env::var("STATE_FILE").unwrap().split(',') {
        let (ext, text) = (p.rsplit('.').next().unwrap(), std::fs::read_to_string(p).unwrap());
        let lang = match ext { "rs" => Lang::Rs, "py" => Lang::Py, "go" => Lang::Go, _ => Lang::Tsx };
        let time = |f: &dyn Fn()| {
            let mut all: Vec<_> = (0..150).map(|_| { let t = std::time::Instant::now(); f(); t.elapsed().as_micros() }).collect();
            all.sort_unstable();
            all[0]
        };
        let tree = parse(lang, &text).unwrap();
        println!("{p}: {} lines, parse {} µs, all of facts {} µs, of these the prints (of what was read before) {} µs", text.lines().count(), time(&|| drop(parse(lang, &text))), time(&|| drop(facts(ext, &text))), time(&|| drop(read(tree.root_node(), text.as_bytes(), lang))));
    }
}
