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

/// What was read of a line so far.
#[derive(Default)]
struct Reader {
    done: Vec<Command>,
    command: Command,
    /// the word it is in; "" is a word too (`''`)
    word: Option<String>,
    /// the next word is a redirection's: whether the output goes to that file
    redirects: Option<bool>,
    /// the folder it has gone to, and the one before (`cd -`)
    dir: PathBuf,
    left: PathBuf,
    /// the folders outside the brackets it is in: a `cd` between brackets ends with them
    outside: Vec<PathBuf>,
}

impl Reader {
    fn word(&mut self) -> &mut String {
        self.word.get_or_insert_with(String::new)
    }

    fn end_word(&mut self) {
        let Some(word) = self.word.take() else { return };
        match self.redirects.take() {
            None => self.command.words.push(word),
            Some(true) if is_path(&word) => self.command.into.push(word),
            Some(_) => {}
        }
    }

    fn end_command(&mut self) {
        self.end_word();
        self.redirects = None;
        let command = Command { dir: self.dir.clone(), ..std::mem::take(&mut self.command) };
        if command.program() == "cd" {
            let to = match command.words[1..].iter().find(|w| *w == "-" || !w.starts_with('-')).map(String::as_str) {
                Some("-") => self.left.clone(),
                to => self.dir.join(at_home(to.unwrap_or("~"))),
            };
            self.left = std::mem::replace(&mut self.dir, to);
        }
        if !command.words.is_empty() || !command.into.is_empty() {
            self.done.push(command);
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

/// The commands of a line, in order: quotes, backslashes, `&&`, `||`, `;`, `|`, `&`, newlines and
/// brackets are read, `$(...)`, globs and variables are left as they are. What `bash -lc "…"` is given
/// to run is read in its place (Codex runs everything this way).
pub fn commands(line: &str) -> Vec<Command> {
    let mut r = Reader::default();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => r.word().extend(chars.by_ref().take_while(|c| *c != '\'')),
            '"' => {
                r.word();
                while let Some(c) = chars.next().filter(|c| *c != '"') {
                    r.word().extend(if c == '\\' { chars.next() } else { Some(c) });
                }
            }
            '\\' => {
                if let Some(c) = chars.next().filter(|c| *c != '\n') {
                    r.word().push(c);
                }
            }
            ' ' | '\t' => r.end_word(),
            '&' if chars.peek() == Some(&'>') => {
                r.end_word();
                r.word().push('&');
            }
            ';' | '\n' | '|' | '&' => r.end_command(),
            '(' => {
                r.end_command();
                r.outside.push(r.dir.clone());
            }
            ')' => {
                r.end_command();
                if let Some(dir) = r.outside.pop() {
                    r.dir = dir;
                }
            }
            '>' | '<' => {
                // `2>f`, `&>f`: what is redirected is no word of the command
                if r.word.as_ref().is_some_and(|w| w.chars().all(|d| d.is_ascii_digit() || d == '&')) {
                    r.word = None;
                }
                r.end_word();
                let mut operator = String::from(c);
                while let Some(c) = chars.next_if(|n| matches!(n, '>' | '<' | '|') || *n == '&' && c == '>') {
                    operator.push(c);
                }
                // (`2>&1` goes to no file)
                r.redirects = Some(!operator.contains('<') && !operator.ends_with(">&"));
            }
            _ => r.word().push(c),
        }
    }
    r.end_command();
    let mut out = Vec::new();
    for c in r.done {
        match c.words.as_slice() {
            [_, how, inner, ..] if matches!(c.program(), "bash" | "sh" | "zsh") && how.starts_with('-') && how.contains('c') && inner != line => {
                // (its output's file is named from the folder it is in, not from where `inner` goes)
                out.extend((!c.into.is_empty()).then(|| Command { words: vec![], ..c.clone() }));
                out.extend(commands(inner).into_iter().map(|i| Command { dir: c.dir.join(&i.dir), ..i }));
            }
            _ => out.push(c),
        }
    }
    out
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

/// The text without its here-documents, whose lines are data, not commands.
pub fn without_heredocs(cmd: &str) -> String {
    let mut out = Vec::new();
    let mut until: Option<String> = None;
    for line in cmd.lines() {
        if let Some(d) = &until {
            if line.trim() == d {
                until = None;
            }
            continue;
        }
        out.push(line);
        if let Some(pos) = line.find("<<") {
            let rest = line[pos + 2..].trim_start_matches('-').trim_start();
            let d: String = rest.trim_start_matches(['\'', '"']).chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
            if !d.is_empty() && !rest.starts_with('<') {
                until = Some(d);
            }
        }
    }
    out.join("\n")
}

/// The commands of a text, each with the folder it runs in (`cd ../shop && npm test`).
pub fn commands_in(text: &str, cwd: &str) -> Vec<(PathBuf, Command)> {
    let all = commands(&without_heredocs(text)).into_iter().filter(|c| c.program() != "cd");
    all.map(|c| (Path::new(cwd).join(&c.dir).components().collect(), c)).collect()
}

/// Files a text of shell visibly writes: redirections, `tee`, in-place editors, `mv`/`cp`/`rm`/
/// `touch`/`truncate`/`ln`, `git checkout|restore` of paths. A script that writes on its own
/// (`python x.py`) is not seen here: the file watcher catches what it changed, after the fact.
/// Relative paths start in the folder the text does.
pub fn writes(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (dir, c) in commands_in(text, "") {
        let files = c.into.iter().map(String::as_str).chain(files_changed(&c.words));
        out.extend(files.map(|f| dir.join(f).to_string_lossy().to_string()));
    }
    out.sort();
    out.dedup();
    out
}

fn paths<'a>(args: &[&'a str]) -> Vec<&'a str> {
    args.iter().copied().filter(|a| is_path(a)).collect()
}

/// The files a command changes by what it is: `rm a b`, `sed -i s/x/y/ a`.
fn files_changed(words: &[String]) -> Vec<&str> {
    let runner = |w: &str| w.contains('=') && !w.starts_with('-') || matches!(w, "sudo" | "command" | "exec" | "nohup" | "time" | "xargs");
    let mut words = words.iter().map(String::as_str).skip_while(|w| runner(w));
    let program = base(words.next().unwrap_or(""));
    let args: Vec<&str> = words.collect();
    match program {
        "tee" | "rm" | "touch" | "truncate" | "shred" | "unlink" | "rmdir" | "mv" => paths(&args),
        "cp" | "ln" | "install" | "rsync" => paths(&args).pop().into_iter().collect(),
        "sed" | "gsed" if args.iter().any(|a| a.starts_with("-i") || *a == "--in-place" || a.starts_with("--in-place=")) => {
            // the script is the first plain word unless given with -e/-f (then the word after each)
            let gives = |a: &str| matches!(a, "-e" | "-f" | "--expression");
            if args.iter().any(|a| gives(a)) {
                let kept: Vec<&str> = (0..args.len()).filter(|i| *i == 0 || !gives(args[i - 1])).map(|i| args[i]).collect();
                paths(&kept)
            } else {
                // (whatever is in it: `s/x$/y/`)
                let script = args.iter().position(|a| !a.is_empty() && !a.starts_with('-'));
                script.map(|at| paths(&args[at + 1..])).unwrap_or_default()
            }
        }
        "perl" if args.iter().any(|a| a.starts_with("-i") || a.starts_with('-') && !a.starts_with("--") && a.contains('i') && a.contains('p')) => {
            // perl -pi -e 'script' files…: words after the script
            let script = args.iter().position(|a| a.starts_with('-') && a.ends_with('e'));
            script.map(|e| paths(args.get(e + 2..).unwrap_or(&[]))).unwrap_or_default()
        }
        "git" => match args.split_first() {
            Some((&("checkout" | "restore"), rest)) if rest.contains(&"--") => paths(&rest[rest.iter().position(|a| *a == "--").unwrap_or(0) + 1..]),
            Some((&("restore" | "rm" | "mv"), rest)) => paths(rest),
            _ => vec![],
        },
        "dd" => args.iter().filter_map(|a| a.strip_prefix("of=")).collect(),
        _ => vec![],
    }
}

/// Files a text of shell obviously reads (cat/head/tail/sed -n/less/bat…): of the arguments of such
/// a program, those that have a file's extension.
pub fn reads(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (dir, c) in commands_in(text, "") {
        if matches!(c.program(), "cat" | "head" | "tail" | "less" | "bat" | "nl" | "sed" | "rg" | "grep" | "awk") {
            let named = |w: &&String| w.contains('.') && !w.starts_with('-') && (w.starts_with('/') || !w.contains(','));
            out.extend(c.words[1..].iter().filter(named).map(|w| dir.join(w).to_string_lossy().to_string()));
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
    fn what_a_command_reads_is_seen() {
        assert_eq!(reads("cat a.ts | head -5"), ["a.ts"]);
        assert_eq!(reads("cd web && sed -n 1,20p src/a.ts > b.ts; cat /w/c.ts"), ["web/src/a.ts", "/w/c.ts"]);
        assert_eq!(reads("bash -lc \"grep -n 'x' 'a b.md'\""), ["a b.md"]);
        assert!(reads("npm test && cat <<'EOF'\ncat a.ts\nEOF").is_empty());
    }
}
