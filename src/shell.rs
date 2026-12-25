//! What a line of shell does, as far as it can be seen without running it: the commands in it, the
//! folder each runs in, the files they read and write.

use std::path::{Path, PathBuf};

/// One command of a line: `CI=1 npm test`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Command {
    /// its words, unquoted, without its redirections; none when it is only a redirection (`> f`)
    pub words: Vec<String>,
    /// the files its output goes to
    pub into: Vec<String>,
    /// its output goes to a file whose name cannot be read (`> "$f"`)
    pub blind: bool,
    /// the folder it runs in, seen from where the line begins (`cd web && npm test`)
    pub dir: PathBuf,
}

impl Command {
    /// The program it starts with, without its path.
    pub fn program(&self) -> &str {
        self.words.first().map(|w| base(w)).unwrap_or("")
    }
}

/// The name of a program: `/usr/bin/git` is `git`.
pub fn base(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

/// Whether a word can be a file's name. (A path we cannot read, with a variable in it, is not one.)
fn is_path(word: &str) -> bool {
    !word.is_empty() && !word.starts_with(['-', '&']) && !word.starts_with("/dev/") && !word.contains(['$', '`'])
}

type Chars<'a> = std::iter::Peekable<std::str::Chars<'a>>;

/// What the word after a redirection is.
#[derive(Clone, Copy)]
enum Redirected {
    /// the file the output goes to
    Into,
    /// where the input comes from, or a file descriptor
    Other,
    /// what ends a here-document (`<<-`: tabs may stand before it)
    Text { tabs: bool },
}

/// What was read of a line so far.
#[derive(Default)]
struct Reader {
    done: Vec<Command>,
    command: Command,
    /// the word it is in; "" is a word too (`''`)
    word: Option<String>,
    /// the next word is a redirection's
    redirects: Option<Redirected>,
    /// the here-documents whose lines come next: what ends each, and whether tabs may stand before it
    texts: Vec<(String, bool)>,
    /// the folder it has gone to, and the one before (`cd -`)
    dir: PathBuf,
    left: PathBuf,
    /// how many brackets it is in
    depth: usize,
}

/// What stands in a word for the output of a command: no file has this name.
const OUTPUT: &str = "$()";

impl Reader {
    fn word(&mut self) -> &mut String {
        self.word.get_or_insert_with(String::new)
    }

    fn end_word(&mut self) {
        let Some(word) = self.word.take() else { return };
        match self.redirects.take() {
            None => self.command.words.push(word),
            Some(Redirected::Into) if is_path(&word) => self.command.into.push(word),
            Some(Redirected::Into) => self.command.blind |= word.contains(['$', '`']),
            Some(Redirected::Text { tabs }) => self.texts.push((word, tabs)),
            Some(_) => {}
        }
    }

    fn end_command(&mut self) {
        self.end_word();
        self.redirects = None;
        let command = Command { dir: self.dir.clone(), ..std::mem::take(&mut self.command) };
        if let Some((_, args)) = run(&command.words).split_first().filter(|(program, _)| *program == "cd") {
            let to = match args.iter().find(|w| *w == "-" || !w.starts_with('-')).map(String::as_str) {
                Some("-") => self.left.clone(),
                to => self.dir.join(at_home(to.unwrap_or("~"))),
            };
            self.left = std::mem::replace(&mut self.dir, to);
        }
        if !command.words.is_empty() || !command.into.is_empty() {
            self.done.push(command);
        }
    }

    /// Reads up to `until`, or to the end.
    fn read(&mut self, chars: &mut Chars, until: Option<char>) {
        while let Some(c) = chars.next().filter(|c| Some(*c) != until) {
            match c {
                '\'' => self.word().extend(chars.by_ref().take_while(|c| *c != '\'')),
                '"' => self.quoted(chars),
                '\\' => {
                    if let Some(c) = chars.next().filter(|c| *c != '\n') {
                        self.word().push(c);
                    }
                }
                '$' => self.dollar(chars, false),
                '`' => self.backquoted(chars),
                '#' if self.word.is_none() => while chars.next_if(|c| *c != '\n').is_some() {},
                ' ' | '\t' => self.end_word(),
                '&' if chars.peek() == Some(&'>') => {
                    self.end_word();
                    self.word().push('&');
                }
                '\n' => {
                    self.end_command();
                    self.skip_texts(chars);
                }
                ';' | '|' | '&' | ')' => self.end_command(),
                // `list=(a b)`, `((n = 1 << 3))`: words and numbers, no commands
                '(' if self.word.as_ref().is_some_and(|w| w.ends_with('=')) || self.word.is_none() && chars.peek() == Some(&'(') => skip_brackets(chars),
                '(' if self.word.is_none() && self.redirects.take().is_some() => {
                    // `<(sort a)` is a file that holds what it prints
                    self.inside(chars, Some(')'));
                    self.command.words.push(OUTPUT.into());
                }
                '(' => {
                    self.end_command();
                    self.inside(chars, Some(')'));
                }
                '>' | '<' => {
                    // `2>f`, `&>f`: what is redirected is no word of the command
                    if self.word.as_ref().is_some_and(|w| w.chars().all(|d| d.is_ascii_digit() || d == '&')) {
                        self.word = None;
                    }
                    self.end_word();
                    let mut operator = String::from(c);
                    while let Some(c) = chars.next_if(|n| matches!(n, '>' | '<' | '|') || *n == '&' && c == '>') {
                        operator.push(c);
                    }
                    self.redirects = Some(match operator.as_str() {
                        "<<" => Redirected::Text { tabs: chars.next_if_eq(&'-').is_some() },
                        // (`2>&1` goes to no file)
                        o if o.contains('<') || o.ends_with(">&") => Redirected::Other,
                        _ => Redirected::Into,
                    });
                }
                _ => self.word().push(c),
            }
        }
        self.end_command();
    }

    /// Between double quotes only commands and variables are read.
    fn quoted(&mut self, chars: &mut Chars) {
        self.word();
        while let Some(c) = chars.next().filter(|c| *c != '"') {
            match c {
                '\\' => self.word().extend(chars.next()),
                '$' => self.dollar(chars, true),
                '`' => self.backquoted(chars),
                c => self.word().push(c),
            }
        }
    }

    /// `$(…)` and its like, `${…}`, `$'…'`, or a plain variable.
    fn dollar(&mut self, chars: &mut Chars, quoted: bool) {
        match chars.peek() {
            Some('(') => {
                chars.next();
                if chars.peek() == Some(&'(') { skip_brackets(chars) } else { self.inside(chars, Some(')')) }
                self.word().push_str(OUTPUT);
            }
            Some('{') => {
                let mut open = 0;
                self.word().push('$');
                for c in chars.by_ref() {
                    open += (c == '{') as i32 - (c == '}') as i32;
                    self.word().push(c);
                    if open == 0 {
                        break;
                    }
                }
            }
            Some('\'') if !quoted => {
                chars.next();
                self.word();
                while let Some(c) = chars.next().filter(|c| *c != '\'') {
                    self.word().extend(if c == '\\' { chars.next() } else { Some(c) });
                }
            }
            _ => self.word().push('$'),
        }
    }

    fn backquoted(&mut self, chars: &mut Chars) {
        let mut text = String::new();
        while let Some(c) = chars.next().filter(|c| *c != '`') {
            text.extend(if c == '\\' { chars.next() } else { Some(c) });
        }
        self.inside(&mut text.chars().peekable(), None);
        self.word().push_str(OUTPUT);
    }

    /// Commands between brackets: a `cd` there ends with them.
    fn inside(&mut self, chars: &mut Chars, until: Option<char>) {
        // (nobody writes that many, and each takes room on the stack)
        if self.depth > 50 {
            return;
        }
        let mut part = Reader { dir: self.dir.clone(), left: self.left.clone(), texts: std::mem::take(&mut self.texts), depth: self.depth + 1, ..Default::default() };
        part.read(chars, until);
        self.done.append(&mut part.done);
        self.texts = part.texts;
    }

    /// The lines of the here-documents that began in the line before: data, not commands.
    fn skip_texts(&mut self, chars: &mut Chars) {
        for (end, tabs) in std::mem::take(&mut self.texts) {
            while chars.peek().is_some() {
                let line: String = chars.by_ref().take_while(|c| *c != '\n').collect();
                let line = if tabs { line.trim_start_matches('\t') } else { &line };
                if line.trim_end() == end {
                    break;
                }
            }
        }
    }
}

/// To the end of what a bracket began.
fn skip_brackets(chars: &mut Chars) {
    let mut open = 1;
    for c in chars.by_ref() {
        open += (c == '(') as i32 - (c == ')') as i32;
        if open == 0 {
            break;
        }
    }
}

/// `~/shop` as the folder it is.
fn at_home(path: &str) -> PathBuf {
    match path.strip_prefix('~').filter(|rest| rest.is_empty() || rest.starts_with('/')) {
        Some(rest) => PathBuf::from(format!("{}{rest}", std::env::var("HOME").unwrap_or("~".into()))),
        None => path.into(),
    }
}

/// The commands of a line, in order, as the shell reads it: quotes, comments, here-documents, brackets.
/// What `bash -lc "…"` is given to run is read in its place (Codex runs everything this way), and what
/// `$(…)` runs before the command it stands in. Globs and variables are left as they are.
pub fn commands(line: &str) -> Vec<Command> {
    let mut r = Reader::default();
    r.read(&mut line.chars().peekable(), None);
    let mut out = Vec::new();
    for c in r.done {
        match script(&c.words) {
            Some(inner) if inner != line => {
                // (its output's file is named from the folder it is in, not from where `inner` goes)
                out.extend((!c.into.is_empty()).then(|| Command { words: vec![], ..c.clone() }));
                out.extend(commands(inner).into_iter().map(|i| Command { dir: c.dir.join(&i.dir), ..i }));
            }
            _ => out.push(c),
        }
    }
    out
}

/// What a shell is given to run: `bash -c '…'`, `timeout 60 bash -euo pipefail -c '…'`.
fn script(words: &[String]) -> Option<&str> {
    let (shell, args) = run(words).split_first()?;
    if !matches!(base(shell), "bash" | "sh" | "zsh" | "dash") {
        return None;
    }
    let (mut args, mut asked) = (args.iter(), false);
    while let Some(w) = args.next() {
        let Some(flags) = w.strip_prefix(['-', '+']) else { return asked.then_some(w) };
        if !flags.starts_with('-') {
            asked |= w.starts_with('-') && flags.contains('c');
            // `-o pipefail`
            if flags.ends_with(['o', 'O']) {
                args.next();
            }
        }
    }
    None
}

/// The program a command runs, with its arguments: after assignments, the shell's own words and the
/// programs that run another (`then rm f`, `env -u X npm test`, `timeout 5 rm f`).
pub fn run(words: &[String]) -> &[String] {
    const RUNNERS: &[&str] = &["env", "sudo", "command", "exec", "nohup", "time", "timeout", "xargs", "setsid", "nice", "stdbuf", "eval", "if", "elif", "then", "else", "while", "until", "do", "!", "{"];
    // the options that take the next word (`-u NAME`)
    let takes = |runner: &str| -> &[&str] {
        match runner {
            "env" => &["-u", "--unset", "-C", "--chdir"],
            "sudo" => &["-u", "--user", "-g", "--group", "-C", "-h", "-p", "-D", "-R", "-r", "-t", "-U"],
            "timeout" => &["-s", "--signal", "-k", "--kill-after"],
            "xargs" => &["-I", "-d", "-a", "-E", "-L", "-n", "-P", "-s"],
            "stdbuf" => &["-i", "-o", "-e"],
            "nice" => &["-n"],
            "exec" => &["-a"],
            "time" => &["-f", "-o"],
            _ => &[],
        }
    };
    let (mut i, mut runner) = (0, None);
    while let Some(w) = words.get(i) {
        if RUNNERS.contains(&base(w)) {
            runner = Some(base(w));
        } else if let Some(r) = runner.filter(|_| w.starts_with('-')) {
            i += takes(r).contains(&w.as_str()) as usize;
        } else if !(runner.is_some() && w.starts_with(|c: char| c.is_ascii_digit()) || w.contains('=') && !w.starts_with('-')) {
            break;
        }
        i += 1;
    }
    &words[i.min(words.len())..]
}

/// A word as a line of shell has it: quoted, when it would be read as something else.
pub fn quoted(word: &str) -> String {
    let plain = !word.is_empty() && word.chars().all(|c| c.is_alphanumeric() || "-_./=:,@%+".contains(c));
    if plain { word.into() } else { format!("'{}'", word.replace('\'', "'\\''")) }
}

/// A path or a name for a command that an agent may run as it is shown; None for one that a shell could
/// read as more than a name.
pub fn safe(name: &str) -> Option<String> {
    if name.chars().any(|c| c.is_control() || c == '\'' || c == '`') {
        return None;
    }
    let plain = name.chars().all(|c| c.is_alphanumeric() || "/._-@+:".contains(c));
    Some(if plain { name.to_string() } else { format!("'{name}'") })
}

/// The commands of a text, each with the folder it runs in (`cd ../shop && npm test`).
pub fn commands_in(text: &str, cwd: &str) -> Vec<(PathBuf, Command)> {
    let all = commands(text).into_iter().filter(|c| run(&c.words).first().is_none_or(|p| p != "cd"));
    all.map(|c| (Path::new(cwd).join(&c.dir).components().collect(), c)).collect()
}

/// What a command changes with a path it names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reach {
    /// that file
    File,
    /// a folder with all that is in it, if it is one (`rm -r`, `mv`)
    Below,
    /// of what is in a folder, the changes that are not committed (`git checkout .`)
    Edits,
}

/// The paths a text of shell visibly changes: redirections, `tee`, in-place editors, `mv`/`cp`/`rm`/
/// `touch`/`truncate`/`ln`, `git checkout|restore` of paths, `git reset --hard`. A script that writes on its own
/// (`python x.py`) is not seen here: the file watcher catches what it changed, after the fact.
/// `cwd`: the folder the text starts in, where it is looked up whether a path is a folder; "" when it
/// is not on this disk, and relative paths stay relative.
pub fn changes(text: &str, cwd: &str) -> Vec<(String, Reach)> {
    let mut out: Vec<(String, Reach)> = Vec::new();
    for (dir, c) in commands_in(text, cwd) {
        let into = c.into.iter().map(|f| (f.clone(), Reach::File));
        out.extend(into.chain(changed(run(&c.words), &dir)).map(|(f, reach)| (dir.join(f).to_string_lossy().to_string(), reach)));
    }
    out.sort();
    out.dedup();
    out
}

/// The same without a look at the disk.
pub fn writes(text: &str) -> Vec<String> {
    changes(text, "").into_iter().map(|(path, _)| path).collect()
}

/// Whether a path as a command names it (`*` and `?` stand for what they do in a shell) is `file`, or
/// with `below` a folder that holds it.
pub fn covers(path: &str, file: &str, below: bool) -> bool {
    let (mut path, mut file) = (path.split('/').filter(|p| !p.is_empty()), file.split('/'));
    loop {
        match (path.next(), file.next()) {
            (None, rest) => return below || rest.is_none(),
            (Some(p), Some(f)) if matches(p, f) => {}
            _ => return false,
        }
    }
}

/// One name of a path against a pattern. (`*` is no name that begins with a dot.)
fn matches(pattern: &str, name: &str) -> bool {
    let (p, n): (Vec<char>, Vec<char>) = (pattern.chars().collect(), name.chars().collect());
    if pattern.starts_with(['*', '?']) && name.starts_with('.') {
        return false;
    }
    let (mut i, mut j, mut star) = (0, 0, None);
    while j < n.len() {
        if p.get(i) == Some(&'*') {
            star = Some((i, j));
            i += 1;
        } else if p.get(i).is_some_and(|c| *c == '?' || *c == n[j]) {
            (i, j) = (i + 1, j + 1);
        } else if let Some((at, took)) = star {
            star = Some((at, took + 1));
            (i, j) = (at + 1, took + 1);
        } else {
            return false;
        }
    }
    p[i..].iter().all(|c| *c == '*')
}

fn paths<'a>(args: &[&'a str]) -> Vec<&'a str> {
    args.iter().copied().filter(|a| is_path(a)).collect()
}

/// Whether one of these short options is among the arguments, also joined to others (`-rf`).
fn has(args: &[&str], short: &[char], long: &str) -> bool {
    args.iter().take_while(|a| **a != "--").any(|a| *a == long || a.strip_prefix('-').is_some_and(|f| !f.starts_with('-') && f.contains(short)))
}

/// What a program changes by what it is, run in `dir`: `rm a b`, `sed -i s/x/y/ a`.
fn changed(words: &[String], dir: &Path) -> Vec<(String, Reach)> {
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let Some((program, args)) = words.split_first() else { return vec![] };
    let all = |files: Vec<&str>, reach: Reach| files.into_iter().map(|f| (f.to_string(), reach)).collect::<Vec<_>>();
    match base(program) {
        "rm" => all(paths(args), if has(args, &['r', 'R'], "--recursive") { Reach::Below } else { Reach::File }),
        "tee" | "touch" | "truncate" | "shred" | "unlink" | "rmdir" => all(paths(args), Reach::File),
        "mv" => moved(args, dir),
        // (a link of the same name, here)
        "ln" if paths(args).len() == 1 => all(paths(args).iter().map(|f| base(f)).collect(), Reach::File),
        "cp" | "ln" => all_files(copied(args, dir)),
        // (its `-t` names no folder)
        "rsync" => all_files(copied(&paths(args), dir)),
        // (`install -m 644 a b`)
        "install" => all_files(copied(&args.iter().copied().filter(|a| !a.chars().all(|c| c.is_ascii_digit())).collect::<Vec<_>>(), dir)),
        "sed" | "gsed" => all(sed_in_place(args).unwrap_or_default(), Reach::File),
        "perl" if args.iter().any(|a| a.starts_with("-i") || a.starts_with('-') && !a.starts_with("--") && a.contains('i') && a.contains('p')) => {
            // perl -pi -e 'script' files…: words after the script
            let script = args.iter().position(|a| a.starts_with('-') && a.ends_with('e'));
            script.map(|e| all(paths(args.get(e + 2..).unwrap_or(&[])), Reach::File)).unwrap_or_default()
        }
        "git" => git_changed(args, dir),
        "dd" => all(args.iter().filter_map(|a| a.strip_prefix("of=")).collect(), Reach::File),
        _ => vec![],
    }
}

fn all_files(files: Vec<String>) -> Vec<(String, Reach)> {
    files.into_iter().map(|f| (f, Reach::File)).collect()
}

/// Where `cp a b` writes: `b`, or `b/a` when that is a folder.
fn copied(args: &[&str], dir: &Path) -> Vec<String> {
    let (mut from, folder) = sorted_out(args);
    let Some(to) = folder.or_else(|| from.pop()) else { return vec![] };
    if folder.is_none() && from.len() < 2 && !to.ends_with('/') && !(dir.is_absolute() && dir.join(to).is_dir()) {
        return vec![to.to_string()];
    }
    from.iter().map(|f| format!("{}/{}", to.trim_end_matches('/'), base(f.trim_end_matches('/')))).collect()
}

/// The paths of `cp` or `mv`, and the folder that `-t` names (`cp -rt dir a b`).
fn sorted_out<'a>(args: &[&'a str]) -> (Vec<&'a str>, Option<&'a str>) {
    let at = args.iter().position(|a| *a == "--target-directory" || a.ends_with('t') && a.starts_with('-') && !a.starts_with("--"));
    let folder = at.and_then(|i| args.get(i + 1)).copied().or_else(|| args.iter().find_map(|a| a.strip_prefix("--target-directory=")));
    let rest: Vec<&str> = (0..args.len()).filter(|i| at.is_none_or(|t| *i != t + 1)).map(|i| args[i]).collect();
    (paths(&rest), folder)
}

fn moved(args: &[&str], dir: &Path) -> Vec<(String, Reach)> {
    let (named, folder) = sorted_out(args);
    let from = if folder.is_some() { &named[..] } else { named.split_last().map(|(_, from)| from).unwrap_or_default() };
    from.iter().map(|f| (f.to_string(), Reach::Below)).chain(all_files(copied(args, dir))).collect()
}

/// The files `sed` edits in place; None when it only prints.
pub fn sed_in_place<'a>(args: &[&'a str]) -> Option<Vec<&'a str>> {
    let (mut in_place, mut has_script, mut plain) = (false, false, Vec::new());
    let mut args = args.iter().copied();
    while let Some(a) = args.next() {
        if let Some(long) = a.strip_prefix("--") {
            in_place |= long == "in-place" || long.starts_with("in-place=");
            has_script |= long.starts_with("expression") || long.starts_with("file");
            if matches!(long, "expression" | "file") {
                args.next();
            }
        } else if let Some(short) = a.strip_prefix('-').filter(|s| !s.is_empty()) {
            // `-Ei`, `-ne`: the letters up to one that takes the rest, or the next word
            match short.find(['i', 'e', 'f', 'l']).map(|at| short.split_at(at)) {
                Some((_, rest)) if rest.starts_with('i') => in_place = true,
                Some((_, rest)) => {
                    has_script |= !rest.starts_with('l');
                    if rest.len() == 1 {
                        args.next();
                    }
                }
                None => {}
            }
        } else if !a.is_empty() {
            plain.push(a);
        }
    }
    // the first word is the script, whatever is in it (`s/x$/y/`), unless an option gave it
    in_place.then(|| paths(plain.get(!has_script as usize..).unwrap_or_default()))
}

/// The folder, the verb and the arguments of a command that calls git; `dir`: where it runs.
pub fn git_call<'a>(dir: &Path, words: &'a [String]) -> Option<(PathBuf, &'a str, Vec<&'a str>)> {
    let mut words = run(words).iter().map(String::as_str);
    if base(words.next()?) != "git" {
        return None;
    }
    let mut dir = dir.to_path_buf();
    while let Some(w) = words.next() {
        match w {
            "-C" => dir.push(words.next()?),
            "-c" | "--git-dir" | "--work-tree" => drop(words.next()),
            w if w.starts_with('-') => {}
            w => return Some((dir, w, words.collect())),
        }
    }
    None
}

/// The files `git checkout`, `restore`, `rm`, `mv` and `reset --hard` change.
fn git_changed(args: &[&str], dir: &Path) -> Vec<(String, Reach)> {
    let (mut at, mut i) = (PathBuf::new(), 0);
    while let Some(a) = args.get(i).filter(|a| a.starts_with('-')) {
        if *a == "-C" {
            at.push(args.get(i + 1).unwrap_or(&""));
        }
        i += if matches!(*a, "-C" | "-c" | "--git-dir" | "--work-tree") { 2 } else { 1 };
    }
    let Some((verb, args)) = args.get(i..).and_then(|a| a.split_first()) else { return vec![] };
    let dir = dir.join(&at);
    let there = |f: &&str| dir.is_absolute() && std::fs::symlink_metadata(dir.join(f)).is_ok();
    let named = match args.iter().position(|a| *a == "--") {
        Some(end) => paths(&args[end + 1..]),
        // a branch, a commit or a path: git takes a word for a path when it is one
        None if *verb == "checkout" => paths(args).into_iter().filter(there).collect(),
        // (`--source main`)
        None => paths(&(0..args.len()).filter(|i| *i == 0 || !matches!(args[i - 1], "-s" | "--source")).map(|i| args[i]).collect::<Vec<_>>()),
    };
    let reach = |f: &str| if dir.is_absolute() && dir.join(f).is_dir() { Reach::Edits } else { Reach::File };
    let out: Vec<(String, Reach)> = match *verb {
        "checkout" if has(args, &['b', 'B', 't', 'd'], "--orphan") => vec![],
        // out of the index only: the file stays as it is
        "restore" if has(args, &['S'], "--staged") && !has(args, &['W'], "--worktree") => vec![],
        "rm" if args.contains(&"--cached") => vec![],
        "checkout" | "restore" => named.into_iter().map(|f| (f.to_string(), reach(f))).collect(),
        "rm" => named.into_iter().map(|f| (f.to_string(), if has(args, &['r'], "") { Reach::Below } else { Reach::File })).collect(),
        "mv" => moved(args, &dir),
        // (all of the worktree, from whichever folder of it)
        "reset" if args.contains(&"--hard") => {
            let top = dir.ancestors().find(|d| dir.is_absolute() && d.join(".git").exists());
            vec![(top.map_or(".".into(), |t| t.to_string_lossy().to_string()), Reach::Edits)]
        }
        _ => vec![],
    };
    out.into_iter().map(|(f, reach)| (at.join(f).to_string_lossy().to_string(), reach)).collect()
}

/// Files a text of shell obviously reads (cat/head/tail/sed -n/less/bat…): of the arguments of such
/// a program, those that have a file's extension.
pub fn reads(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (dir, c) in commands_in(text, "") {
        let words = run(&c.words);
        if matches!(words.first().map(|w| base(w)), Some("cat" | "head" | "tail" | "less" | "bat" | "nl" | "sed" | "rg" | "grep" | "awk")) {
            let named = |w: &&String| w.contains('.') && !w.starts_with('-') && (w.starts_with('/') || !w.contains(','));
            out.extend(words[1..].iter().filter(named).map(|w| dir.join(w).to_string_lossy().to_string()));
        }
    }
    out
}

/// A command that runs the project's code or checks it, from the program on (`CI=1 timeout -k 5 60
/// npm test` is `npm test`).
pub fn runs_code(words: &[String]) -> Option<&[String]> {
    const RUN: &[&str] = &["npm", "npx", "pnpm", "yarn", "bun", "deno", "node", "tsc", "jest", "vitest", "cargo", "go", "make", "just", "pytest", "python", "python3", "tox", "uv", "ruff", "mypy", "mvn", "gradle", "gradlew", "dotnet", "rspec", "rake", "bundle", "mix", "phpunit", "swift", "zig", "ctest", "bazel"];
    let before = |w: &str| w.contains('=') || w.starts_with('-') || w.starts_with(|c: char| c.is_ascii_digit()) || matches!(w, "timeout" | "time" | "env" | "nice");
    let at = words.iter().position(|w| !before(w))?;
    RUN.contains(&base(&words[at])).then(|| &words[at..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_read_as_the_shell_does() {
        let said = |line: &str| commands(line).into_iter().map(|c| (c.words.join("|"), c.into.join("|"))).collect::<Vec<_>>();
        let of = |list: &[(&str, &str)]| list.iter().map(|(w, i)| (w.to_string(), i.to_string())).collect::<Vec<_>>();
        assert_eq!(said("a 'b c' \"d \\\" e\" f\\ g && h;i | j\nk"), of(&[("a|b c|d \" e|f g", ""), ("h", ""), ("i", ""), ("j", ""), ("k", "")]));
        assert_eq!(said("npm test > out.log 2>&1 &"), of(&[("npm|test", "out.log")]));
        assert_eq!(said("x &> all; y 2>err >>more; z >| f; > empty"), of(&[("x", "all"), ("y", "err|more"), ("z", "f"), ("", "empty")]));
        assert_eq!(said("sort < in <<< word"), of(&[("sort", "")]));
        // between quotes these are text
        assert_eq!(said("grep '>' a.ts && sed 's/<a>/b/' b.ts"), of(&[("grep|>|a.ts", ""), ("sed|s/<a>/b/|b.ts", "")]));
        assert_eq!(said("bash -lc 'cd web && cat a' > log"), of(&[("", "log"), ("cd|web", ""), ("cat|a", "")]));
        assert_eq!(said("rm \\\n  a"), of(&[("rm|a", "")]));
    }

    #[test]
    fn what_a_command_writes_is_seen() {
        let w = writes;
        assert_eq!(w("echo hi > server/auth.ts"), vec!["server/auth.ts"]);
        assert_eq!(w("cat a.txt >> b.txt 2>&1"), vec!["b.txt"]);
        assert_eq!(w("sed -i 's/a/b/' x.ts y.ts"), vec!["x.ts", "y.ts"]);
        assert_eq!(w("sed -i.bak -e 's/a/b/' x.ts"), vec!["x.ts"]);
        assert_eq!(w("bash -lc \"cd web && tee src/a.ts < /dev/null\""), vec!["web/src/a.ts"]);
        assert_eq!(w("mv old.ts new.ts && rm -f gone.ts"), vec!["gone.ts", "new.ts", "old.ts"]);
        assert_eq!(w("cp a.ts b/c.ts"), vec!["b/c.ts"]);
        assert_eq!(w("git checkout -- server/auth.ts"), vec!["server/auth.ts"]);
        assert_eq!(w("perl -pi -e 's/x/y/' f.rs"), vec!["f.rs"]);
        assert_eq!(w("FOO=1 sudo truncate -s0 log.txt"), vec!["log.txt"]);
        // reads, /dev/null and here-document bodies are not writes
        assert!(w("cat server/auth.ts | grep x > /dev/null").is_empty());
        assert!(w("rg foo src; ls -la").is_empty());
        assert_eq!(w("cat > notes.md <<'EOF'\nrm -rf important.ts\necho x > other.ts\nEOF"), vec!["notes.md"]);
        // from the folder it goes to, and whatever a quoted word holds
        assert_eq!(w("cd web && rm a.ts && cd /srv && rm b.ts"), vec!["/srv/b.ts", "web/a.ts"]);
        assert_eq!(w("sed -i 's/Vec<u8>/Bytes/' a.rs"), vec!["a.rs"]);
        assert_eq!(w("sed -i 's/1 -> \"$1\"/2/' a.ts b.ts; sed -i '' 's/x$/y/' c.ts"), vec!["a.ts", "b.ts", "c.ts"]);
        // a folder gone to in brackets, or by a shell of its own, is left with them
        assert_eq!(w("(cd web && npm run build) && rm a.ts"), vec!["a.ts"]);
        assert_eq!(w("cd srv; (cd web; rm a.ts); V=$(cd db && pwd); rm b.ts"), vec!["srv/b.ts", "srv/web/a.ts"]);
        assert_eq!(w("bash -c 'cd web && rm a.ts' && rm b.ts"), vec!["b.ts", "web/a.ts"]);
        assert_eq!(w("cd web && npm test; cd - && rm a.ts; cd -- db; rm b.sql"), vec!["a.ts", "db/b.sql"]);
        assert!(w("grep '>' a.ts; git commit -m 'a -> b' c.ts").is_empty());
    }

    #[test]
    fn what_stands_before_and_around_a_command_hides_nothing() {
        let w = writes;
        for c in ["if grep -q x a; then rm f; fi", "for i in 1 2; do rm f; done", "{ rm f; }", "! rm f", "env LC_ALL=C rm f", "timeout -k 5 60 rm f", "sudo -u me rm f", "ls | xargs -0 rm f", "bash -l -c 'rm f'", "bash -euo pipefail -c 'rm f'", "timeout 5 bash -c 'rm f'", "x=$(rm f)", "echo \"$(rm f)\"", "echo `rm f`", "diff <(sort a) <(rm f)", "case x in a) rm f;; esac", "echo $((1 << 3)); rm f", "((n = 1 << 3)); rm f", "echo ${a#b} ${a:-${b}}; rm f", "list=(a b); rm f", "echo $'it\\'s'; rm f", "# it doesn't work yet\nrm f", "cat <<-EOF\n\tit's\n\tEOF\nrm f", "cat <<END-OF-FILE | sort\nx > y\nEND-OF-FILE\nrm f", "cat <<A <<B\nrm x\nA\nrm y\nB\nrm f", "git commit -m \"$(cat <<'EOF'\nSay \"it's\" (`rm x`)\nEOF\n)\" && rm f"] {
            assert_eq!(w(c), ["f"], "{c}");
        }
        for c in ["ls # rm f", "echo 'rm f' \"; rm f\"", "cat <<\\EOF\nrm f\nEOF", "python3 - <<'EOF'\nx = 1 > 0\n  EOF\nrm = 'f'\nEOF", "for rm in f; do ls; done", "files=(rm f)", "git commit -m \"$(cat <<'EOF'\nuse \"rm f\"; rm f\nEOF\n)\"", "echo \"a \\`rm f\\` b\"", "git log --format='%h > %s' | head"] {
            assert!(w(c).is_empty(), "{c}: {:?}", w(c));
        }
        // (and brackets without an end take no more room than some)
        assert!(commands(&"( ".repeat(20_000)).is_empty() && commands(&"$( ".repeat(20_000)).len() < 100);
    }

    /// What only reads a file is not taken for a write of it.
    #[test]
    fn the_target_is_what_is_written() {
        let w = writes;
        assert_eq!(w("cp a.ts 1"), ["1"]);
        assert_eq!(w("cp -t /tmp a.ts b.ts"), ["/tmp/a.ts", "/tmp/b.ts"]);
        assert_eq!(w("cp --target-directory=/tmp a.ts; mv -t old b.ts"), ["/tmp/a.ts", "b.ts", "old/b.ts"]);
        assert_eq!(w("ln -s ../server/a.ts; ln -s ../server/b.ts c.ts"), ["a.ts", "c.ts"]);
        assert_eq!(w("install -m 644 a b; cp -rt d a; rsync -rt a c"), ["b", "c", "d/a"]);
        for c in ["sudo -s rm f", "stdbuf -o L rm f", "timeout -s KILL 5 rm f", "env -C . rm f", "xargs -d x -n 1 rm f", "nice -n 5 rm f"] {
            assert_eq!(w(c), ["f"], "{c}");
        }
    }

    #[test]
    fn a_folder_goes_with_what_is_in_it() {
        let d = crate::scratch::dir("shell-changes");
        std::fs::create_dir_all(d.join("server")).unwrap();
        std::fs::write(d.join("server/a.ts"), "").unwrap();
        let at = d.to_str().unwrap();
        let of = |c: &str| changes(c, at).into_iter().map(|(p, r)| (p.strip_prefix(at).unwrap().trim_start_matches('/').to_string(), r)).collect::<Vec<_>>();
        let want = |l: &[(&str, Reach)]| l.iter().map(|(p, r)| (p.to_string(), *r)).collect::<Vec<_>>();
        use Reach::*;
        assert_eq!(of("rm -rf server"), want(&[("server", Below)]));
        assert_eq!(of("mv server api; mv x server"), want(&[("api", File), ("server", Below), ("server/x", File), ("x", Below)]));
        assert_eq!(of("cp /tmp/a.ts server; cp a b new/; install -m 644 a c"), want(&[("c", File), ("new/a", File), ("new/b", File), ("server/a.ts", File)]));
        assert_eq!(of("git checkout server/a.ts"), want(&[("server/a.ts", File)]));
        assert_eq!(of("git -C server restore a.ts && cd server && git checkout HEAD a.ts"), want(&[("server/a.ts", File)]));
        assert_eq!(of("git checkout server"), want(&[("server", Edits)]));
        assert_eq!(of("git rm -rq server"), want(&[("server", Below)]));
        for c in ["git checkout main", "git checkout -b server/a.ts", "git restore --staged server/a.ts", "git rm --cached server/a.ts", "git commit -m x server/a.ts", "git --no-pager log server"] {
            assert_eq!(of(c), [], "{c}");
        }
        let c = |p: &str, f: &str, below| covers(p, f, below);
        assert!(c("server", "server/a.ts", true) && !c("server", "server/a.ts", false) && !c("serv", "server/a.ts", true));
        assert!(c("server/*.ts", "server/a.ts", false) && !c("server/*.ts", "server/a.js", false) && !c("*.ts", "server/a.ts", false) && c("s*/?.ts", "server/a.ts", false));
        assert!(c("", "a", true) && c("*", "server/a.ts", true) && !c("*", ".env", false));
    }

    #[test]
    fn sed_writes_in_place_however_it_is_asked_to() {
        for o in ["-i", "-Ei", "-ri", "-ni", "-n -i", "-i -E", "-i.bak", "--in-place", "--in-place=.bak", "-i ''"] {
            assert_eq!(writes(&format!("sed {o} 's/a/b/' f")), ["f"], "{o}");
        }
        for c in ["sed -i -e's/a/b/' f", "sed -i --expression='s/a/b/' f", "sed -i -e a -e b f", "sed -i -f x.sed f", "sed -ie 's/a/b/' f", "sed 's/a/b/' -i f"] {
            assert_eq!(writes(c), ["f"], "{c}");
        }
        for c in ["sed -n 1,5p f", "sed -e 'i x' f", "sed -ne '/i/p' f", "sed -f in.sed f"] {
            assert!(writes(c).is_empty(), "{c}");
        }
    }

    #[test]
    fn what_a_command_reads_is_seen() {
        assert_eq!(reads("cat a.ts | head -5"), ["a.ts"]);
        assert_eq!(reads("cd web && sed -n 1,20p src/a.ts > b.ts; cat /w/c.ts"), ["web/src/a.ts", "/w/c.ts"]);
        assert_eq!(reads("bash -lc \"grep -n 'x' 'a b.md'\""), ["a b.md"]);
        assert!(reads("npm test && cat <<'EOF'\ncat a.ts\nEOF").is_empty());
    }
}
