//! Which file of the repository an import names: relative paths, a TypeScript project's `paths`,
//! workspace packages, Python packages, Cargo and Go modules, as the repository's own config files
//! say (`Configs`).

use crate::analyze::{FileInfo, MAX_FILE};
use crate::sync::Mutex;
use regex::Regex;
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

fn normalize_path(p: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

/// The first file a module path names: itself, with a TS/JS extension (`./db.js` also stands
/// for `./db.ts`, `./db.mjs` for `./db.mts`), or a folder's index file.
fn probe_js(base: &str, exists: &dyn Fn(&str) -> bool) -> Option<String> {
    let base = normalize_path(base);
    let written = [(".js", &["ts", "tsx"][..]), (".jsx", &["tsx"]), (".mjs", &["mts"]), (".cjs", &["cts"])];
    let sources = written.iter().find_map(|(js, ts)| Some((base.strip_suffix(js)?, *ts))).into_iter().flat_map(|(stem, ts)| ts.iter().map(move |e| format!("{stem}.{e}")));
    let with = |stem: String| ["ts", "tsx", "js", "jsx", "mjs", "d.ts"].map(|e| format!("{stem}.{e}"));
    let candidates = std::iter::once(base.clone()).chain(sources).chain(with(base.clone())).chain(with(format!("{base}/index")));
    candidates.into_iter().find(|c| Path::new(c).extension().is_some() && exists(c))
}

/// A path the way a package declares it, found in the repository: the file or its TS source,
/// or for a build output the repository does not hold (`dist/x.js`) its source (`src/x.ts`).
fn locate_js(path: &str, exists: &dyn Fn(&str) -> bool) -> Option<String> {
    probe_js(path, exists).or_else(|| from_dist(&normalize_path(path)).and_then(|s| probe_js(&s, exists)))
}

/// `ui/dist/button.js` → `ui/src/button` (extension dropped, also `.d.ts`, `.mjs`, `.cjs`).
fn from_dist(p: &str) -> Option<String> {
    let src = match p.strip_prefix("dist/") {
        Some(rest) => format!("src/{rest}"),
        None if p.contains("/dist/") => p.replacen("/dist/", "/src/", 1),
        None => return None,
    };
    let exts = [".d.ts", ".d.mts", ".d.cts", ".js", ".mjs", ".cjs", ".jsx"];
    Some(exts.iter().find_map(|e| src.strip_suffix(e)).unwrap_or(&src).to_string())
}

/// `a/b` + `c` → `a/b/c`; an empty folder is the repository root.
fn join_rel(dir: &str, rel: &str) -> String {
    if dir.is_empty() {
        rel.to_string()
    } else {
        format!("{dir}/{rel}")
    }
}

/// The folder holding a repository path (`""` for the root), or None for the root itself.
fn parent_dir(rel: &str) -> Option<String> {
    match rel.rsplit_once('/') {
        Some((d, _)) => Some(d.to_string()),
        None if rel.is_empty() => None,
        None => Some(String::new()),
    }
}

/// What a `prefix*suffix` pattern (or an exact one) captures of `spec`.
fn star_match<'a>(pattern: &str, spec: &'a str) -> Option<&'a str> {
    match pattern.split_once('*') {
        None => (pattern == spec).then_some(""),
        Some((pre, suf)) => {
            let fits = spec.len() >= pre.len() + suf.len() && spec.starts_with(pre) && spec.ends_with(suf);
            fits.then(|| &spec[pre.len()..spec.len() - suf.len()])
        }
    }
}

/// JSONC (comments and trailing commas, as tsconfig allows) reduced to plain JSON.
fn strip_jsonc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.trim_start_matches('\u{feff}').chars().peekable();
    let mut in_str = false;
    while let Some(c) = chars.next() {
        if in_str {
            out.push(c);
            if c == '\\' {
                out.extend(chars.next());
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_str = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                while chars.next_if(|n| *n != '\n').is_some() {}
            }
            ('/', Some('*')) => {
                chars.next();
                let mut prev = ' ';
                for n in chars.by_ref() {
                    if prev == '*' && n == '/' {
                        break;
                    }
                    prev = n;
                }
                out.push(' ');
            }
            ('}' | ']', _) => {
                let end = out.trim_end().len();
                if out[..end].ends_with(',') {
                    out.truncate(end - 1);
                }
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

/// The `packages:` globs of a pnpm-workspace.yaml (a block or a flow list).
fn pnpm_packages(yaml: &str) -> Vec<String> {
    let unquote = |s: &str| s.trim().trim_matches(['\'', '"']).to_string();
    let mut out = Vec::new();
    let mut inside = false;
    for line in yaml.lines() {
        let t = line.split(" #").next().unwrap_or(line).trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if !line.starts_with([' ', '\t', '-']) {
            inside = false;
            if let Some(rest) = t.strip_prefix("packages:").map(str::trim) {
                if rest.starts_with('[') {
                    out.extend(rest.trim_matches(['[', ']']).split(',').map(unquote).filter(|s| !s.is_empty()));
                } else {
                    inside = true;
                }
            }
        } else if let Some(item) = t.strip_prefix('-').filter(|_| inside) {
            out.push(unquote(item));
        }
    }
    out
}

/// The text of a TOML value: `key = …` under `[section]`, a list up to its closing bracket.
/// Enough for a Cargo.toml, which State reads for crate names and folders only.
fn toml_raw(toml: &str, section: &str, key: &str) -> Option<String> {
    let header = format!("[{section}]");
    let mut lines = toml.lines().map(|l| l.split(" #").next().unwrap_or(l).trim()).filter(|l| !l.starts_with('#')).skip_while(|l| *l != header).skip(1).take_while(|l| !l.starts_with('[') || l.starts_with("[\""));
    let mut out = lines.by_ref().find_map(|l| l.strip_prefix(key).and_then(|r| r.trim_start().strip_prefix('=')).map(|v| v.trim().to_string()))?;
    while out.starts_with('[') && !out.contains(']') {
        out.push_str(lines.next()?);
    }
    Some(out)
}

fn toml_value(toml: &str, section: &str, key: &str) -> Option<String> {
    toml_raw(toml, section, key)?.split(['"', '\'']).nth(1).map(String::from)
}

fn toml_list(toml: &str, section: &str, key: &str) -> Vec<String> {
    toml_raw(toml, section, key).map(|v| v.split(['"', '\'']).skip(1).step_by(2).map(String::from).collect()).unwrap_or_default()
}

/// `@scope/name/sub/path` → (`@scope/name`, `sub/path`); `name/sub` → (`name`, `sub`).
fn split_package(spec: &str) -> Option<(&str, &str)> {
    let parts = if spec.starts_with('@') { 2 } else { 1 };
    let cut = spec.match_indices('/').nth(parts - 1).map(|(i, _)| i).unwrap_or(spec.len());
    let (name, rest) = spec.split_at(cut);
    let valid = !name.is_empty() && (parts == 1 || name.contains('/'));
    valid.then(|| (name, rest.trim_start_matches('/')))
}

/// An `exports` target flattened: a string, a list, or conditions (import, default, types,
/// require); `*` in a target takes what a pattern key captured.
fn export_conditions(v: &Value, star: &str, out: &mut Vec<String>) {
    match v {
        Value::String(s) => out.push(s.replace('*', star)),
        Value::Array(a) => a.iter().for_each(|x| export_conditions(x, star, out)),
        Value::Object(m) => {
            for c in ["import", "default", "types", "require"] {
                if let Some(x) = m.get(c) {
                    export_conditions(x, star, out);
                }
            }
        }
        _ => {}
    }
}

/// The paths a package.json `exports` gives a subpath (`.` or `./x`, also through `./*` keys).
fn export_targets(exports: &Value, key: &str) -> Vec<String> {
    let mut out = Vec::new();
    let map = exports.as_object().filter(|m| m.keys().any(|k| k.starts_with('.')));
    let Some(map) = map else {
        if key == "." {
            export_conditions(exports, "", &mut out);
        }
        return out;
    };
    if let Some(v) = map.get(key) {
        export_conditions(v, "", &mut out);
    } else if let Some((v, star)) = map.iter().filter(|(k, _)| k.contains('*')).find_map(|(k, v)| star_match(k, key).map(|s| (v, s))) {
        export_conditions(v, star, &mut out);
    }
    out
}

/// Module resolution settings of a tsconfig/jsconfig after `extends`: `baseUrl`, and `paths`
/// with the folder they are relative to when there is no `baseUrl` (repository-relative).
#[derive(Default)]
struct TsPaths {
    base_url: Option<String>,
    paths: Vec<(String, Vec<String>)>,
    paths_dir: String,
}

impl TsPaths {
    /// Settings a config inherits through `extends`, overriding what came before.
    fn inherit(&mut self, from: TsPaths) {
        if from.base_url.is_some() {
            self.base_url = from.base_url;
        }
        if !from.paths.is_empty() {
            self.paths = from.paths;
            self.paths_dir = from.paths_dir;
        }
    }

    /// Where `spec` may live: the `paths` entry that matches it (an exact key, else the longest
    /// prefix), then `baseUrl`/spec.
    fn targets(&self, spec: &str) -> Vec<String> {
        let base = self.base_url.as_deref().unwrap_or(&self.paths_dir);
        let best = self
            .paths
            .iter()
            .filter_map(|(k, t)| star_match(k, spec).map(|star| (if k.contains('*') { k.find('*').unwrap_or(0) } else { usize::MAX }, star, t)))
            .max_by_key(|(rank, _, _)| *rank);
        let mut out: Vec<String> = best.map(|(_, star, t)| t.iter().map(|t| join_rel(base, &t.replacen('*', star, 1))).collect()).unwrap_or_default();
        if let Some(b) = &self.base_url {
            out.push(join_rel(b, spec));
        }
        out
    }
}

/// A workspace package: its folder and its package.json.
struct Package {
    dir: String,
    manifest: Value,
}

/// What a repository's config files say about module paths (tsconfig/jsconfig `paths` and
/// `baseUrl`, package.json `workspaces`, pnpm-workspace.yaml, Cargo.toml), read from disk under
/// `root` like `exists` checks files there, each parsed once. Make one per index build, so the next build sees edited configs.
pub struct Configs {
    root: PathBuf,
    /// folder -> the nearest config above it, resolved
    tsconfigs: Mutex<HashMap<String, Option<Arc<TsPaths>>>>,
    /// folder of a workspace's root -> its packages by name; None: no workspace begins there
    packages: Mutex<HashMap<String, Option<Arc<HashMap<String, Package>>>>>,
    /// folder of a Rust file -> the crates code there can name -> the folder of their lib.rs
    crates: Mutex<HashMap<String, Arc<HashMap<String, String>>>>,
    /// (folder, first part of a module name) -> whether that folder holds such a module
    py_modules: Mutex<HashMap<(String, String), bool>>,
}

impl Configs {
    pub fn new(root: &Path) -> Self {
        Configs { root: root.to_path_buf(), tsconfigs: Mutex::new(HashMap::new()), packages: Mutex::new(HashMap::new()), crates: Mutex::new(HashMap::new()), py_modules: Mutex::new(HashMap::new()) }
    }

    /// The text of a repository file, if it is there and not huge.
    fn read(&self, rel: &str) -> Option<String> {
        let p = self.root.join(rel);
        let meta = std::fs::metadata(&p).ok()?;
        if !meta.is_file() || meta.len() > MAX_FILE {
            return None;
        }
        std::fs::read_to_string(p).ok()
    }

    /// The base URL of the HTTP client that the file `rel` offers as `name`.
    pub fn base_url(&self, rel: &str, name: &str) -> Option<String> {
        crate::syntax::base_url(Path::new(rel).extension()?.to_str()?, &self.read(rel)?, name)
    }

    /// A JSON or JSONC file parsed; None when missing or malformed.
    fn json(&self, rel: &str) -> Option<Value> {
        serde_json::from_str(&strip_jsonc(&self.read(rel)?)).ok()
    }

    /// One config's `baseUrl` and `paths` over those of the configs it `extends` (relative ones,
    /// a few levels deep). One that has none itself and only refers to others (as Vite writes it) has
    /// those of the first that does.
    fn load_tsconfig(&self, rel: &str, depth: u8) -> Option<TsPaths> {
        let v = self.json(rel)?;
        let dir = parent_dir(rel).unwrap_or_default();
        let mut out = TsPaths::default();
        let extends: Vec<&str> = match &v["extends"] {
            Value::String(s) => vec![s.as_str()],
            Value::Array(a) => a.iter().filter_map(|x| x.as_str()).collect(),
            _ => vec![],
        };
        for ext in extends.into_iter().filter(|e| e.starts_with('.') && depth < 8) {
            let mut p = normalize_path(&join_rel(&dir, ext));
            if !p.ends_with(".json") && !self.root.join(&p).is_file() {
                p.push_str(".json");
            }
            if let Some(parent) = self.load_tsconfig(&p, depth + 1) {
                out.inherit(parent);
            }
        }
        let co = &v["compilerOptions"];
        if let Some(b) = co["baseUrl"].as_str() {
            out.base_url = Some(normalize_path(&join_rel(&dir, b)));
        }
        if let Some(map) = co["paths"].as_object() {
            let list = |t: &Value| t.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
            out.paths = map.iter().map(|(k, t)| (k.clone(), list(t))).collect();
            out.paths_dir = dir.clone();
        }
        if out.base_url.is_none() && out.paths.is_empty() && depth < 8 {
            let to = v["references"].as_array().into_iter().flatten().filter_map(|r| r["path"].as_str()).map(|p| normalize_path(&join_rel(&dir, p)));
            let others = to.filter_map(|p| self.load_tsconfig(&if p.ends_with(".json") { p } else { join_rel(&p, "tsconfig.json") }, depth + 7));
            out = others.into_iter().find(|t| t.base_url.is_some() || !t.paths.is_empty()).unwrap_or(out);
        }
        Some(out)
    }

    /// The tsconfig.json or jsconfig.json nearest at or above `dir`, cached per folder.
    fn tsconfig_for(&self, dir: &str) -> Option<Arc<TsPaths>> {
        let cache = || self.tsconfigs.lock().unwrap();
        let mut walked = Vec::new();
        let mut at = Some(dir.to_string());
        let found = loop {
            let Some(cur) = at else { break None };
            if let Some(hit) = cache().get(&cur) {
                break hit.clone();
            }
            let file = ["tsconfig.json", "jsconfig.json"].map(|f| join_rel(&cur, f)).into_iter().find(|f| self.root.join(f).is_file());
            at = parent_dir(&cur);
            walked.push(cur);
            if let Some(f) = file {
                break self.load_tsconfig(&f, 0).map(Arc::new);
            }
        };
        let mut c = cache();
        for w in walked {
            c.insert(w, found.clone());
        }
        found
    }

    /// The folders a workspace glob names: `dir`, `dir/*` or `dir/**` (exclusions are skipped).
    fn expand(&self, glob: &str) -> Vec<String> {
        if glob.starts_with('!') {
            return vec![];
        }
        let g = normalize_path(glob.trim());
        let under = |suffix: &str| g.strip_suffix(suffix).filter(|d| d.is_empty() || d.ends_with('/')).map(|d| d.trim_end_matches('/').to_string());
        if let Some(dir) = under("**") {
            self.subdirs(&dir, 3)
        } else if let Some(dir) = under("*") {
            self.subdirs(&dir, 1)
        } else if g.contains('*') {
            vec![]
        } else {
            vec![g]
        }
    }

    /// Folders below `dir`, `depth` levels down, leaving out node_modules and hidden ones.
    fn subdirs(&self, dir: &str, depth: u8) -> Vec<String> {
        let mut out = Vec::new();
        let Ok(entries) = std::fs::read_dir(self.root.join(dir)) else { return out };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || name == "node_modules" || !e.path().is_dir() {
                continue;
            }
            let sub = join_rel(dir, &name);
            if depth > 1 {
                out.extend(self.subdirs(&sub, depth - 1));
            }
            out.push(sub);
        }
        out.sort();
        out
    }

    /// The packages by name of the workspace whose root is the folder `root`: its package.json has
    /// `workspaces` (a list, or an object with `packages`), or there is a pnpm-workspace.yaml.
    fn packages(&self, root: &str) -> Option<Arc<HashMap<String, Package>>> {
        if let Some(known) = self.packages.lock().unwrap().get(root) {
            return known.clone();
        }
        let mut globs: Vec<String> = Vec::new();
        if let Some(v) = self.json(&join_rel(root, "package.json")) {
            let ws = &v["workspaces"];
            let list = ws.as_array().or_else(|| ws["packages"].as_array());
            globs.extend(list.into_iter().flatten().filter_map(|g| g.as_str().map(String::from)));
        }
        globs.extend(self.read(&join_rel(root, "pnpm-workspace.yaml")).map(|y| pnpm_packages(&y)).unwrap_or_default());
        let mut out = HashMap::new();
        for dir in globs.iter().filter(|g| !g.starts_with('!')).flat_map(|g| self.expand(&join_rel(root, g))) {
            let Some(manifest) = self.json(&join_rel(&dir, "package.json")) else { continue };
            if let Some(name) = manifest["name"].as_str().map(String::from) {
                out.entry(name).or_insert(Package { dir, manifest });
            }
        }
        let out = (!globs.is_empty()).then(|| Arc::new(out));
        self.packages.lock().unwrap().insert(root.to_string(), out.clone());
        out
    }

    /// `@acme/ui` → the package's entry (`exports["."]`, `module`, `main`, `types`, then
    /// src/index, index); `@acme/ui/button` → that file inside it (`exports`, then the folder,
    /// then its src/).
    fn package_import(&self, dir: &str, spec: &str, exists: &dyn Fn(&str) -> bool) -> Option<String> {
        let (name, sub) = split_package(spec)?;
        let above = std::iter::successors(Some(dir.to_string()), |d| parent_dir(d));
        let packages = above.into_iter().filter_map(|root| self.packages(&root)).find(|p| p.contains_key(name))?;
        let pkg = packages.get(name)?;
        let m = &pkg.manifest;
        let key = if sub.is_empty() { ".".to_string() } else { format!("./{sub}") };
        let mut targets = export_targets(&m["exports"], &key);
        if sub.is_empty() {
            targets.extend(["module", "main", "types", "typings"].iter().filter_map(|f| m[*f].as_str().map(String::from)));
            targets.extend(["src/index", "index"].map(String::from));
        } else {
            targets.extend([sub.to_string(), format!("src/{sub}")]);
        }
        targets.iter().find_map(|t| locate_js(&join_rel(&pkg.dir, t), exists))
    }

    /// The crates of the Cargo workspace (or lone package) `rel` belongs to, by the name code
    /// uses (`shop-core` → shop_core), with the folder of each one's lib.rs.
    fn crates_for(&self, rel: &str) -> Arc<HashMap<String, String>> {
        let dir = parent_dir(rel).unwrap_or_default();
        if let Some(c) = self.crates.lock().unwrap().get(&dir) {
            return c.clone();
        }
        let mut out = HashMap::new();
        let mut at = Some(dir.clone());
        while let Some(cur) = at {
            if let Some(toml) = self.read(&join_rel(&cur, "Cargo.toml")) {
                let members = toml_list(&toml, "workspace", "members");
                let nearby = toml.lines().filter_map(|l| l.split_once("path")).filter_map(|(_, r)| r.trim_start().strip_prefix('=')).filter_map(|r| r.split('"').nth(1)).map(String::from);
                let globs: Vec<String> = members.iter().cloned().chain(nearby).map(|m| join_rel(&cur, &m)).chain([cur.clone()]).collect();
                for d in globs.iter().flat_map(|g| self.expand(g)) {
                    let Some(t) = self.read(&join_rel(&d, "Cargo.toml")) else { continue };
                    let lib = toml_value(&t, "lib", "path").unwrap_or("src/lib.rs".into());
                    if let Some(name) = toml_value(&t, "lib", "name").or_else(|| toml_value(&t, "package", "name")).filter(|_| self.root.join(&d).join(&lib).is_file()) {
                        out.entry(name.replace('-', "_")).or_insert(parent_dir(&normalize_path(&join_rel(&d, &lib))).unwrap_or_default());
                    }
                }
                if !members.is_empty() || toml.contains("[workspace]") {
                    break;
                }
            }
            at = parent_dir(&cur);
        }
        let out = Arc::new(out);
        self.crates.lock().unwrap().insert(dir, out.clone());
        out
    }

    /// Whether `dir` holds a Python module or package named `name`.
    fn has_py(&self, dir: &str, name: &str) -> bool {
        let key = (dir.to_string(), name.to_string());
        if let Some(hit) = self.py_modules.lock().unwrap().get(&key) {
            return *hit;
        }
        let p = self.root.join(dir).join(name);
        let is = p.is_dir() || p.with_extension("py").is_file();
        self.py_modules.lock().unwrap().insert(key, is);
        is
    }

    /// The folder of a Go package of this repository, as `package_of` names it: by an import path
    /// under the name of the module `rel` is in, of one its go.mod replaces with a folder, or of
    /// another in the go.work above; an empty path is the package of `rel` itself.
    fn go_package(&self, rel: &str, path: &str) -> Option<String> {
        if path.is_empty() {
            return Some(format!("{}/", parent_dir(rel)?));
        }
        let mut at = parent_dir(rel);
        while let Some(cur) = at {
            let text: String = ["go.mod", "go.work"].iter().filter_map(|f| self.read(&join_rel(&cur, f))).collect();
            let named = text.split_whitespace().filter(|w| w.starts_with("./") || w.starts_with("../")).map(|d| normalize_path(&join_rel(&cur, d)));
            for dir in std::iter::once(cur.clone()).chain(named) {
                let manifest = self.read(&join_rel(&dir, "go.mod")).unwrap_or_default();
                let Some(module) = manifest.lines().find_map(|l| l.trim().strip_prefix("module ")) else { continue };
                let Some(rest) = path.strip_prefix(module.trim().trim_matches('"')).filter(|r| r.is_empty() || r.starts_with('/')) else { continue };
                let folder = normalize_path(&join_rel(&dir, rest));
                return self.root.join(&folder).is_dir().then(|| format!("{folder}/"));
            }
            at = parent_dir(&cur);
        }
        None
    }

    /// A bare specifier through the nearest tsconfig (`paths`, `baseUrl`), then workspace packages.
    fn resolve(&self, from_rel: &str, spec: &str, exists: &dyn Fn(&str) -> bool) -> Option<String> {
        let dir = parent_dir(from_rel).unwrap_or_default();
        let via_ts = self.tsconfig_for(&dir).and_then(|cfg| cfg.targets(spec).iter().find_map(|t| locate_js(t, exists)));
        via_ts.or_else(|| self.package_import(&dir, spec, exists))
    }
}

/// The file whose imports are looked up, and the repository around it.
#[derive(Clone, Copy)]
pub struct Importer<'a> {
    pub rel: &'a str,
    /// whether a path is a file of the repository
    pub exists: &'a dyn Fn(&str) -> bool,
    pub cfg: Option<&'a Configs>,
}

impl Importer<'_> {
    fn is_file(&self, rel: &str) -> bool {
        (self.exists)(rel)
    }

    fn dir(&self) -> String {
        parent_dir(self.rel).unwrap_or_default()
    }

    /// The repository file a JS/TS import names: relative specs (`./x`, `../y`), then, with the
    /// repository's configs, tsconfig `paths`/`baseUrl` and workspace packages, then `@/` → `src/`.
    pub fn js(&self, spec: &str) -> Option<String> {
        if spec.starts_with('.') {
            return probe_js(&join_rel(&self.dir(), spec), self.exists);
        }
        if let Some(p) = self.cfg.and_then(|c| c.resolve(self.rel, spec, self.exists)) {
            return Some(p);
        }
        spec.strip_prefix("@/").and_then(|rest| probe_js(&format!("src/{rest}"), self.exists))
    }

    /// The folders an absolute Python import may start from: those above the importing file that are
    /// not packages themselves (`backend/`, a script's own folder, the repository), nearest first,
    /// each with its `src/`.
    fn py_roots(&self, first: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut at = parent_dir(self.rel);
        while let Some(dir) = at {
            if dir.is_empty() || !self.is_file(&join_rel(&dir, "__init__.py")) {
                out.extend([dir.clone(), join_rel(&dir, "src")]);
            }
            at = parent_dir(&dir);
        }
        out.retain(|d| self.cfg.is_none_or(|c| c.has_py(d, first)));
        out
    }

    /// The files a Python import names: the module (or a package's `__init__.py`) for the names it
    /// defines, and for `from package import module` that module, with its name.
    pub fn python<'n>(&self, dots: &str, module: &str, names: &[&'n str]) -> Vec<(String, Option<&'n str>)> {
        let path = module.replace('.', "/");
        let bases: Vec<String> = if dots.is_empty() {
            self.py_roots(path.split('/').next().unwrap_or("")).iter().map(|r| normalize_path(&join_rel(r, &path))).collect()
        } else {
            let up = "../".repeat(dots.len() - 1);
            vec![normalize_path(&format!("{}/{up}{path}", self.dir()))]
        };
        let module_at = |base: &str| [format!("{base}.py"), join_rel(base, "__init__.py")].into_iter().find(|c| self.is_file(c));
        for base in bases {
            let own = module_at(&base);
            let package = own.as_ref().map(|o| o.ends_with("__init__.py")).unwrap_or(true);
            let sub = |n: &&'n str| module_at(&join_rel(&base, n)).filter(|_| package && *n != "*").map(|m| (m, Some(*n)));
            let mut out: Vec<(String, Option<&str>)> = names.iter().filter_map(sub).collect();
            if names.is_empty() || out.len() < names.len() {
                out.extend(own.map(|o| (o, None)));
            }
            if !out.is_empty() {
                return out;
            }
        }
        vec![]
    }

    /// The folder of the crate a Rust file belongs to (the nearest one up with main.rs or lib.rs).
    pub fn crate_root(&self) -> Option<String> {
        let mut at = parent_dir(self.rel);
        while let Some(dir) = at {
            if ["main.rs", "lib.rs"].iter().any(|f| self.is_file(&join_rel(&dir, f))) {
                return Some(dir);
            }
            at = parent_dir(&dir);
        }
        None
    }

    /// `crate::git::resolve` used in `src/hooks.rs` → `src/git.rs` and what is left of the path
    /// (`resolve`): the longest module path that is a file (`a/b.rs`, `a/b/mod.rs`, then `a.rs`,
    /// `a/mod.rs`), else the lib.rs or main.rs of the crate in `root`. None when that is the file itself.
    pub fn rust(&self, root: &str, path: &[String]) -> Option<(String, Vec<String>)> {
        let me: Vec<String> = {
            let inner = self.rel.strip_prefix(root).unwrap_or(self.rel).trim_start_matches('/').trim_end_matches(".rs");
            let mut segs: Vec<String> = inner.split('/').map(|x| x.to_string()).collect();
            // (a test or an example is the root of a crate of its own)
            let alone = segs.len() == 1 && !["lib.rs", "main.rs"].iter().any(|f| self.is_file(&join_rel(root, f)));
            if alone || matches!(segs.last().map(|x| x.as_str()), Some("mod" | "main" | "lib")) {
                segs.pop();
            }
            segs
        };
        let supers = path.iter().take_while(|s| *s == "super").count();
        // a path into this crate, or into another one by its name
        let here = matches!(path.first().map(|s| s.as_str()), Some("crate" | "self" | "super"));
        let mut segs: Vec<String> = match path.first().map(|s| s.as_str()) {
            Some("self") => me,
            Some("super") => me[..me.len().saturating_sub(supers)].to_vec(),
            _ => vec![],
        };
        segs.extend(path[supers.max(1)..].iter().cloned());
        for n in (0..=segs.len()).rev() {
            let m = segs[..n].join("/");
            let files: Vec<String> = match n {
                0 if here => vec!["lib.rs".into(), "main.rs".into()],
                0 => vec!["lib.rs".into()],
                _ => vec![format!("{m}.rs"), format!("{m}/mod.rs")],
            };
            let files: Vec<String> = files.iter().map(|f| join_rel(root, f)).collect();
            if files.iter().any(|f| f == self.rel) {
                return None;
            }
            if let Some(f) = files.into_iter().find(|f| self.is_file(f)) {
                return Some((f, segs[n..].to_vec()));
            }
        }
        None
    }

    /// The Rust imports of a file: every `use`, and every path written out in the code.
    pub fn rust_imports(&self, fx: &crate::syntax::Facts, info: &mut FileInfo) {
        use crate::syntax::Module;
        let root = self.crate_root().unwrap_or_else(|| self.dir());
        let find = |path: &[String]| -> Option<(String, Vec<String>)> {
            let mut path = path.to_vec();
            for _ in 0..4 {
                let first = path.first()?.clone();
                if matches!(first.as_str(), "crate" | "self" | "super") {
                    return self.rust(&root, &path);
                }
                if matches!(first.as_str(), "std" | "core" | "alloc") {
                    return None;
                }
                // a name this file gave: `mod user;`, `use crate::user;`; else a crate next door
                match fx.local.get(&first).filter(|p| p.first() != Some(&first)) {
                    Some(p) => path.splice(0..1, p.iter().cloned()),
                    None => {
                        let lib = self.cfg?.crates_for(self.rel).get(&first)?.clone();
                        return self.rust(&lib, &path);
                    }
                };
            }
            None
        };
        // `crate::late::go`, before late.rs is there
        let module = |rest: &[String]| rest.first().filter(|m| rest.len() > 1 && m.starts_with(|c: char| c.is_ascii_lowercase())).cloned();
        for i in &fx.imports {
            let Module::Rs(path) = &i.from else { continue };
            if let Some((file, rest)) = find(path) {
                let there = rest.first().cloned();
                info.missing.extend(module(&rest));
                let passes: Vec<(String, String)> = i.passes.keys().map(|here| (here.clone(), there.clone().unwrap_or("*".into()))).collect();
                info.import(file, there, passes);
            }
        }
        let code = fx.code_only.as_deref().unwrap_or_default();
        for m in rs_path().find_iter(code) {
            let path: Vec<String> = m.as_str().split("::").map(String::from).collect();
            let depth = fx.inline_mods.iter().filter(|(a, z)| *a <= m.start() && m.start() < *z).count();
            if let Some((file, rest)) = crate::syntax::rs_outside(&path, depth).and_then(|p| find(&p)) {
                info.missing.extend(module(&rest));
                info.import(file, rest.into_iter().next(), []);
            }
        }
    }

    /// The folder that stands for a Go package of this repository.
    pub fn go(&self, path: &str) -> Option<String> {
        self.cfg?.go_package(self.rel, path)
    }
}

/// A path in Rust code: `page::row::draw`.
fn rs_path() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"\b[A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)+").unwrap())
}

/// The name others import a file by: `ui/card.tsx`, `card/index.ts`, `card/__init__.py`, `./ui/card` → card.
pub fn module_name(path: &str) -> &str {
    let mut parts = path.rsplit('/').map(|p| p.split('.').next().unwrap_or(p));
    let last = parts.next().unwrap_or("");
    if matches!(last, "index" | "__init__" | "mod") { parts.next().unwrap_or(last) } else { last }
}

/// The other files that an import of this one may lead to, when it goes: `user.ts` → `user.tsx`,
/// `user/index.ts`; `user.py` → `user/__init__.py`; `user.rs` → `user/mod.rs`.
pub fn same_place(path: &str) -> Vec<String> {
    const JS: &[&str] = &["ts", "tsx", "js", "jsx", "mts", "cts", "mjs", "cjs", "d.ts"];
    let (folder, file) = path.rsplit_once('/').unwrap_or(("", path));
    let (name, ext) = file.split_once('.').unwrap_or((file, ""));
    let (exts, inside) = match ext {
        "py" => (&["py"][..], "__init__"),
        "rs" => (&["rs"][..], "mod"),
        _ if JS.contains(&ext) => (JS, "index"),
        _ => return vec![],
    };
    let module = if name == inside { folder.to_string() } else { join_rel(folder, name) };
    exts.iter().flat_map(|e| [format!("{module}.{e}"), format!("{module}/{inside}.{e}")]).filter(|p| p != path).collect()
}

/// What stands for the package of a Go file among imports: its folder, with a slash at the end.
/// Tests offer others nothing.
pub fn package_of(path: &str) -> Option<String> {
    let go = path.ends_with(".go") && !path.ends_with("_test.go");
    go.then(|| format!("{}/", parent_dir(path).unwrap_or_default()))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::analyze::{analyze, analyze_path};
    use std::collections::BTreeSet;

    /// Write `files` under a fresh temp folder named for the test.
    pub fn temp_repo(name: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
        let root = crate::scratch::dir(&format!("index-{name}"));
        for (rel, text) in files {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        root
    }

    #[test]
    fn ts_monorepo_paths_and_workspaces() {
        let page = r#"
import { Button } from "@acme/ui";
import { Card } from "@acme/ui/card";
import { fmt } from "@acme/utils";
import { money } from "@acme/utils/format";
import { serve } from "@acme/api";
import { Nav } from "@app/nav";
import { theme } from "~/theme";
import cfg from "config";
import React from "react";
export const Page = () => null;
"#;
        let root = temp_repo(
            "monorepo",
            &[
                ("package.json", r#"{ "private": true, "workspaces": { "packages": ["packages/*"] } }"#),
                ("pnpm-workspace.yaml", "# apps live here too\npackages:\n  - 'apps/*'\n  - \"!**/test/**\"\n"),
                (
                    "tsconfig.base.json",
                    "{\n  // shared by every app\n  \"compilerOptions\": {\n    \"baseUrl\": \".\",\n    \"paths\": {\n      \"@app/*\": [\"apps/web/src/app/*\"],\n      \"~/*\": [\"./apps/web/src/*\"],\n      \"config\": [\"apps/web/src/config.ts\"], /* exact key */\n    },\n  },\n}\n",
                ),
                ("apps/web/tsconfig.json", "{ \"extends\": \"./tsconfig.app\", // no .json\n  \"include\": [\"src\"], }"),
                ("apps/web/tsconfig.app.json", r#"{ "extends": "../../tsconfig.base.json", "compilerOptions": { "jsx": "react-jsx", "outDir": "http://not-a-comment" } }"#),
                ("apps/web/package.json", r#"{ "name": "web" }"#),
                ("apps/web/src/app/page.tsx", page),
                ("apps/web/src/app/nav.tsx", "export const Nav = 1;"),
                ("apps/web/src/theme.ts", "export const theme = 1;"),
                ("apps/web/src/config.ts", "export default {};"),
                ("apps/api/package.json", r#"{ "name": "@acme/api", "main": "src/server.ts" }"#),
                ("apps/api/tsconfig.json", r#"{ "compilerOptions": { "baseUrl": "src" } }"#),
                ("apps/api/src/server.ts", "import { db } from \"services/db\";\nimport { old } from \"@/legacy\";\nexport const serve = 1;"),
                ("apps/api/src/services/db.ts", "export const db = 1;"),
                ("src/legacy.ts", "export const old = 1;"),
                ("packages/ui/package.json", r#"{ "name": "@acme/ui", "exports": { ".": { "types": "./dist/index.d.ts", "import": "./dist/index.mjs" }, "./*": "./src/*.tsx" } }"#),
                ("packages/ui/src/index.ts", "export const Button = 1;"),
                ("packages/ui/src/card.tsx", "export const Card = 1;"),
                ("packages/utils/package.json", r#"{ "name": "@acme/utils", "main": "dist/index.js" }"#),
                ("packages/utils/src/index.ts", "export const fmt = 1;"),
                ("packages/utils/src/format.ts", "export const money = 1;"),
            ],
        );
        let f = analyze_path(&root, "apps/web/src/app/page.tsx").unwrap();
        let want: BTreeSet<String> = [
            "packages/ui/src/index.ts",
            "packages/ui/src/card.tsx",
            "packages/utils/src/index.ts",
            "packages/utils/src/format.ts",
            "apps/api/src/server.ts",
            "apps/web/src/app/nav.tsx",
            "apps/web/src/theme.ts",
            "apps/web/src/config.ts",
        ]
        .map(String::from)
        .into();
        assert_eq!(f.imports, want);
        // baseUrl of the nearest tsconfig, and "@/" → "src/" when no config maps it
        let g = analyze_path(&root, "apps/api/src/server.ts").unwrap();
        assert_eq!(g.imports, ["apps/api/src/services/db.ts", "src/legacy.ts"].map(String::from).into());
        // the regular-expression scan resolves the same way
        let cfg = Configs::new(&root);
        let exists = |r: &str| root.join(r).is_file();
        assert_eq!(crate::linescan::analyze_lines(Importer { rel: "apps/web/src/app/page.tsx", exists: &exists, cfg: Some(&cfg) }, page).imports, want);
    }

    #[test]
    fn malformed_js_configs_do_not_break_resolution() {
        let root = temp_repo(
            "badcfg",
            &[
                ("package.json", r#"{ "workspaces": ["packages/*""#),
                ("pnpm-workspace.yaml", "packages: [[[\n- :"),
                ("tsconfig.json", "{ \"extends\": \"./tsconfig.json\", \"compilerOptions\": { \"paths\": { \"@x/*\": 7, \"*\": [] } } }"),
                ("packages/a/package.json", "not json"),
                ("src/a.ts", "import { b } from './b';\nimport { c } from '@/c';\nimport x from '@x/y';\nimport z from 'zod';"),
                ("src/b.ts", "export const b = 1;"),
                ("src/c.ts", "export const c = 1;"),
            ],
        );
        let f = analyze_path(&root, "src/a.ts").unwrap();
        assert_eq!(f.imports, ["src/b.ts", "src/c.ts"].map(String::from).into());
    }

    #[test]
    fn js_config_helpers() {
        let v: Value = serde_json::from_str(&strip_jsonc("{\"a\": \"//x\", /* c */ \"b\": [1, 2,], // end\n}")).unwrap();
        assert_eq!(v["a"], "//x");
        assert_eq!(v["b"].as_array().map(|a| a.len()), Some(2));
        assert_eq!(split_package("@acme/ui/button"), Some(("@acme/ui", "button")));
        assert_eq!(split_package("lodash/fp"), Some(("lodash", "fp")));
        assert_eq!(split_package("@acme"), None);
        assert_eq!(star_match("@app/*", "@app/x/y"), Some("x/y"));
        assert_eq!(star_match("*.css", "a.css"), Some("a"));
        assert_eq!(star_match("config", "configs"), None);
        assert_eq!(from_dist("ui/dist/x/index.d.ts").as_deref(), Some("ui/src/x/index"));
        assert_eq!(pnpm_packages("packages: ['a/*', \"b\"]\nother: 1"), vec!["a/*", "b"]);
    }

    #[test]
    fn rust_module_paths() {
        let files = ["src/main.rs", "src/git.rs", "src/engine.rs", "src/model.rs", "src/net/mod.rs", "src/net/client.rs"];
        let exists = |p: &str| files.contains(&p);
        let src = "use crate::engine::Engine;\nuse crate::{model::Body, net::client};\nfn f() { crate::git::resolve(\"x\"); }\n";
        let f = analyze("src/hooks.rs", src, &exists, None);
        for want in ["src/engine.rs", "src/model.rs", "src/git.rs", "src/net/client.rs"] {
            assert!(f.imports.contains(want), "{want}: {:?}", f.imports);
        }
        // super:: from a nested module
        let g = analyze("src/net/client.rs", "use super::Conn;\nuse crate::model::Body;", &exists, None);
        assert!(g.imports.contains("src/net/mod.rs") && g.imports.contains("src/model.rs"), "{:?}", g.imports);
    }

    #[test]
    fn this_repository_links_its_modules() {
        let exists = |p: &str| Path::new(p).is_file();
        let f = analyze("src/hooks.rs", &std::fs::read_to_string("src/hooks.rs").unwrap(), &exists, None);
        assert!(f.imports.contains("src/engine.rs") && f.imports.contains("src/git.rs"), "{:?}", f.imports);
    }

    /// The files of `files` that `rel` imports, with the names it takes from each.
    fn uses(name: &str, files: &[(&str, &str)], rel: &str) -> Vec<String> {
        let root = temp_repo(name, files);
        let f = analyze_path(&root, rel).unwrap();
        assert!(f.imports.iter().eq(f.uses.keys()), "{f:?}");
        f.uses.iter().map(|(p, n)| format!("{p}: {}", n.iter().cloned().collect::<Vec<_>>().join(" "))).collect()
    }

    #[test]
    fn python_imports_find_the_module() {
        let shop = [("app/__init__.py", ""), ("app/models.py", ""), ("app/db/__init__.py", ""), ("app/logging.py", "")];
        let with = |rel: &'static str, src: &'static str| uses("py", &[&shop[..], &[(rel, src)]].concat(), rel);
        // a package's module is the module, though the package has an __init__.py
        assert_eq!(with("run.py", "from app import models as m, db, LIMIT\nm.load()\nm.User\n"), ["app/__init__.py: LIMIT", "app/db/__init__.py: ", "app/models.py: User load"]);
        assert_eq!(with("app/page.py", "from . import models\nfrom .models import *\n"), ["app/models.py: *"]);
        assert_eq!(with("run.py", "import app.models\nprint(app.models.load)\n"), ["app/models.py: load"]);
        // a module inside a package does not shadow the standard library
        assert_eq!(with("app/page.py", "import logging\n"), Vec::<String>::new());
        // src/ layout, an app in a folder of its own, a script beside its helper
        for (module, page) in [("src/shop/models.py", "src/shop/page.py"), ("src/shop/models.py", "tests/test_models.py"), ("backend/shop/models.py", "backend/shop/page.py"), ("backend/shop/models.py", "backend/tests/test_models.py")] {
            let init = module.replace("models", "__init__");
            assert_eq!(uses("py-root", &[(module, ""), (&init, ""), (page, "from shop.models import load\n")], page), [format!("{module}: load")], "{page}");
        }
        assert_eq!(uses("py-script", &[("tools/run.py", "import helper\n"), ("tools/helper.py", "")], "tools/run.py"), ["tools/helper.py: "]);
    }

    #[test]
    fn rust_imports_follow_the_module_tree() {
        let shop: &[(&str, &str)] = &[
            ("Cargo.toml", "[workspace]\nmembers = [\n  \"core\", # the library\n  \"apps/*\",\n]\n"),
            ("core/Cargo.toml", "[package]\nname = \"shop-core\"\n"),
            ("core/src/lib.rs", ""),
            ("core/src/user.rs", ""),
            ("apps/web/Cargo.toml", "[package]\nname = \"web\"\n"),
            ("apps/web/src/other.rs", ""),
            ("apps/web/src/page/mod.rs", ""),
            ("apps/web/src/page/row.rs", ""),
        ];
        let with = |rel: &'static str, src: &'static str| uses("rs", &[&[("apps/web/src/main.rs", "")], shop, &[(rel, src)]].concat(), rel);
        // a module declared here is used without `crate::`, also inside a macro
        assert_eq!(with("apps/web/src/main.rs", "mod other;\nmod page;\nfn main() { assert!(page::row::draw()); other::go() }"), ["apps/web/src/other.rs: go", "apps/web/src/page/row.rs: draw"]);
        assert_eq!(with("apps/web/src/other.rs", "use crate::{page::{row::{draw, Row as R}}, Config};\n"), ["apps/web/src/main.rs: Config", "apps/web/src/page/row.rs: Row draw"]);
        assert_eq!(with("apps/web/src/other.rs", "use shop_core::{load, user::{self, User}};\nuse serde::Serialize;\nfn f() { user::find() }"), ["core/src/lib.rs: load", "core/src/user.rs: User find"]);
        // `super` in an inline module is this file, one more is its parent
        assert_eq!(with("apps/web/src/page/row.rs", "mod tests {\n use super::*;\n use super::super::Page;\n fn t() { super::draw() }\n}"), ["apps/web/src/page/mod.rs: Page"]);
        assert_eq!(uses("rs-tests", &[("Cargo.toml", "[package]\nname = \"shop\"\n"), ("src/lib.rs", ""), ("tests/common/mod.rs", ""), ("tests/it.rs", "mod common;\nuse shop::load;\nfn t() { common::go() }")], "tests/it.rs"), ["src/lib.rs: load", "tests/common/mod.rs: go"]);
    }
}
