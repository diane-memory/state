//! What a line of shell does, as far as it can be seen without running it: the commands in it, the
//! folder each runs in, the files they read and write.

/// Shell words, split on separators: quotes, backslashes and `&&`/`||`/`;`/`|`/newlines handled;
/// `$(...)`, globs and variables are left as they are (a path we cannot read is not a path).
pub fn shell_segments(cmd: &str) -> Vec<Vec<String>> {
    let mut segs: Vec<Vec<String>> = vec![vec![]];
    let mut cur = String::new();
    let mut has = false;
    let mut chars = cmd.chars().peekable();
    let (mut sq, mut dq) = (false, false);
    let push = |segs: &mut Vec<Vec<String>>, cur: &mut String, has: &mut bool| {
        if *has {
            segs.last_mut().unwrap().push(std::mem::take(cur));
            *has = false;
        }
    };
    while let Some(c) = chars.next() {
        if sq {
            if c == '\'' { sq = false } else { cur.push(c) }
            continue;
        }
        if dq {
            match c {
                '"' => dq = false,
                '\\' => {
                    if let Some(n) = chars.next() {
                        cur.push(n)
                    }
                }
                _ => cur.push(c),
            }
            continue;
        }
        match c {
            '\'' => {
                sq = true;
                has = true
            }
            '"' => {
                dq = true;
                has = true
            }
            '\\' => {
                if let Some(n) = chars.next() {
                    if n != '\n' {
                        cur.push(n);
                        has = true
                    }
                }
            }
            ' ' | '\t' => push(&mut segs, &mut cur, &mut has),
            ';' | '\n' | '|' | '&' | '(' | ')' => {
                push(&mut segs, &mut cur, &mut has);
                // `2>&1` and `&>` are redirections, not separators
                if c == '&' && (chars.peek() == Some(&'>')) {
                    cur.push('&');
                    has = true;
                    continue;
                }
                if !segs.last().map(|x| x.is_empty()).unwrap_or(true) {
                    segs.push(vec![]);
                }
            }
            '>' | '<' => {
                // `x>f`, `2>f`, `>>f`: the operator becomes its own word
                let fd = cur.chars().all(|d| d.is_ascii_digit() || d == '&') && has;
                if !fd {
                    push(&mut segs, &mut cur, &mut has);
                }
                let mut op = std::mem::take(&mut cur);
                has = false;
                op.push(c);
                while let Some(&n) = chars.peek() {
                    if n == '>' || n == '<' || n == '|' || (n == '&' && c == '>') {
                        op.push(n);
                        chars.next();
                    } else {
                        break;
                    }
                }
                segs.last_mut().unwrap().push(op);
            }
            _ => {
                cur.push(c);
                has = true
            }
        }
    }
    push(&mut segs, &mut cur, &mut has);
    segs.retain(|x| !x.is_empty());
    // `bash -lc "…"`, `sh -c '…'` (Codex runs everything this way): look inside
    let mut out = Vec::new();
    for seg in segs {
        let inner = (seg.len() >= 3 && matches!(seg[0].rsplit('/').next().unwrap_or(""), "bash" | "sh" | "zsh") && seg[1].starts_with('-') && seg[1].contains('c')).then(|| seg[2].clone());
        match inner {
            Some(i) if i != cmd => out.extend(shell_segments(&i)),
            _ => out.push(seg),
        }
    }
    out
}

/// A here-document's lines are data, not commands.
pub(crate) fn strip_heredocs(cmd: &str) -> String {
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

/// The commands of a shell line, each with the folder it runs in (`cd ../shop && npm test`).
pub(crate) fn commands_in(cmd: &str, cwd: &str) -> Vec<(std::path::PathBuf, Vec<String>)> {
    let mut dir = std::path::PathBuf::from(cwd);
    let mut out = Vec::new();
    for seg in shell_segments(&strip_heredocs(cmd)) {
        if seg[0] == "cd" {
            dir = dir.join(seg.get(1).map(String::as_str).unwrap_or("~"));
        } else {
            out.push((dir.clone(), seg));
        }
    }
    out
}

/// Files a shell command visibly writes: redirections, `tee`, in-place editors, `mv`/`cp`/`rm`/
/// `touch`/`truncate`/`ln`, `git checkout|restore` of paths. A script that writes on its own
/// (`python x.py`) is not seen here: the file watcher catches what it changed, after the fact.
pub fn shell_writes(cmd: &str) -> Vec<String> {
    let cmd = &strip_heredocs(cmd);
    let mut out = Vec::new();
    let path_like = |t: &str| !t.is_empty() && !t.starts_with('-') && !t.starts_with('&') && !t.starts_with("/dev/") && !t.contains('$') && !t.contains('`');
    for seg in shell_segments(cmd) {
        // redirections anywhere in the segment
        let mut i = 0;
        while i < seg.len() {
            let t = &seg[i];
            if t.contains('>') || t.contains('<') {
                if t.contains('>') && !t.contains('<') && !t.ends_with(">&") {
                    if let Some(f) = seg.get(i + 1).filter(|f| path_like(f)) {
                        out.push(f.clone());
                    }
                }
                i += 2;
                continue;
            }
            i += 1;
        }
        // the command and its plain arguments (redirections and their targets removed)
        let mut words: Vec<&str> = Vec::new();
        let mut skip = false;
        for t in &seg {
            if skip {
                skip = false;
                continue;
            }
            if t.contains('>') || t.contains('<') {
                skip = true;
                continue;
            }
            words.push(t);
        }
        // leading env assignments, sudo, command, xargs
        while let Some(w) = words.first() {
            if w.contains('=') && !w.starts_with('-') || matches!(*w, "sudo" | "command" | "exec" | "nohup" | "time" | "xargs") {
                words.remove(0);
            } else {
                break;
            }
        }
        let Some(cmd0) = words.first().map(|w| w.rsplit('/').next().unwrap_or(w)) else { continue };
        let args: Vec<&str> = words[1..].to_vec();
        let plain: Vec<&str> = args.iter().copied().filter(|a| path_like(a)).collect();
        match cmd0 {
            "tee" | "rm" | "touch" | "truncate" | "shred" | "unlink" | "rmdir" => out.extend(plain.iter().map(|s| s.to_string())),
            "mv" => out.extend(plain.iter().map(|s| s.to_string())),
            "cp" | "ln" | "install" | "rsync" => {
                if let Some(d) = plain.last() {
                    out.push(d.to_string());
                }
            }
            "sed" | "gsed" if args.iter().any(|a| *a == "-i" || a.starts_with("-i") || *a == "--in-place" || a.starts_with("--in-place=")) => {
                // the script is the first plain word unless given with -e/-f (then the word after each)
                let scripted = args.iter().any(|a| *a == "-e" || *a == "-f" || *a == "--expression");
                let files: Vec<&str> = if scripted {
                    let mut v = Vec::new();
                    let mut skip = false;
                    for a in &args {
                        if skip {
                            skip = false;
                        } else if *a == "-e" || *a == "-f" || *a == "--expression" {
                            skip = true;
                        } else if path_like(a) {
                            v.push(*a);
                        }
                    }
                    v
                } else {
                    plain.iter().skip(1).copied().collect()
                };
                out.extend(files.iter().map(|s| s.to_string()));
            }
            "perl" if args.iter().any(|a| a.starts_with("-i") || (a.starts_with('-') && !a.starts_with("--") && a.contains('i') && a.contains('p'))) => {
                // perl -pi -e 'script' files…: words after the script
                if let Some(e) = args.iter().position(|a| *a == "-e" || a.ends_with('e') && a.starts_with('-')) {
                    out.extend(args.iter().skip(e + 2).filter(|a| path_like(a)).map(|s| s.to_string()));
                }
            }
            "git" => {
                let sub = args.first().copied().unwrap_or("");
                if matches!(sub, "checkout" | "restore") {
                    if let Some(dd) = args.iter().position(|a| *a == "--") {
                        out.extend(args.iter().skip(dd + 1).filter(|a| path_like(a)).map(|s| s.to_string()));
                    } else if sub == "restore" {
                        out.extend(args.iter().skip(1).filter(|a| path_like(a)).map(|s| s.to_string()));
                    }
                } else if sub == "rm" || sub == "mv" {
                    out.extend(args.iter().skip(1).filter(|a| path_like(a)).map(|s| s.to_string()));
                }
            }
            "dd" => out.extend(args.iter().filter_map(|a| a.strip_prefix("of=")).map(|s| s.to_string())),
            _ => {}
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Files a shell command obviously reads (cat/head/tail/sed -n/less/bat).
pub fn shell_reads(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in cmd.split(['|', ';', '&', '\n']) {
        let mut toks: Vec<&str> = part.split_whitespace().map(|t| t.trim_matches(['\'', '"'])).collect();
        // `bash -lc "cat x"` (Codex runs everything this way)
        while toks.len() > 2 && matches!(toks[0], "bash" | "sh" | "zsh" | "/bin/bash" | "/bin/zsh" | "/bin/sh") && toks[1].starts_with('-') {
            toks.drain(..2);
        }
        let Some(first) = toks.first() else { continue };
        if matches!(*first, "cat" | "head" | "tail" | "less" | "bat" | "nl" | "sed" | "rg" | "grep" | "awk") {
            for t in &toks[1..] {
                let t = t.trim_matches(['\'', '"']);
                if !t.starts_with('-') && t.contains('.') && !t.contains(',') && !t.starts_with('/') || t.starts_with('/') && t.contains('.') {
                    out.push(t.to_string());
                }
            }
        }
    }
    out
}

/// A command that runs the project's code or checks it, from the program on (`CI=1 timeout -k 5 60
/// npm test` is `npm test`).
pub(crate) fn runs_code(seg: &[String]) -> Option<&[String]> {
    const RUN: &[&str] = &["npm", "npx", "pnpm", "yarn", "bun", "deno", "node", "tsc", "jest", "vitest", "cargo", "go", "make", "just", "pytest", "python", "python3", "tox", "uv", "ruff", "mypy", "mvn", "gradle", "gradlew", "dotnet", "rspec", "rake", "bundle", "mix", "phpunit", "swift", "zig", "ctest", "bazel"];
    let before = |w: &str| w.contains('=') || w.starts_with('-') || w.starts_with(|c: char| c.is_ascii_digit()) || matches!(w, "timeout" | "time" | "env" | "nice");
    let at = seg.iter().position(|w| !before(w))?;
    RUN.contains(&seg[at].rsplit('/').next().unwrap_or(&seg[at])).then(|| &seg[at..])
}
