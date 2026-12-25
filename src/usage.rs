//! What each command takes. The words of a command line are checked here before anything runs: a
//! question (`--help`) is only answered, and a word a command does not know stops it.

struct Command {
    name: &'static str,
    usage: &'static str,
    what: &'static str,
    /// its options; one that ends in "=" takes the next word as its value
    options: &'static [&'static str],
    /// how many other words it takes; None: anything goes (hooks and MCP never fail on a word)
    words: Option<usize>,
}

const fn c(name: &'static str, usage: &'static str, what: &'static str, options: &'static [&'static str], words: Option<usize>) -> Command {
    Command { name, usage, what, options, words }
}

const COMMANDS: &[Command] = &[
    c("up", "up [URL] [--all] [--local] [--dry-run] [--no-service] [--no-operator]", "Start State in the background and wire the agents on this machine.\n\n  URL            connect to this workspace server and share the current repository with it\n  --all          share every repository, not only this one\n  --local        keep the current repository on this machine\n  --dry-run      say what it would do, change nothing\n  --no-service   a plain background process instead of a login service\n  --no-operator  do not add the state-operator MCP server (your own assistant acting as you)", &["--all", "--local", "--dry-run", "--no-service", "--no-operator"], Some(1)),
    c("down", "down [--unwire]", "Stop the daemon. --unwire also takes State's hooks and MCP servers out of the agents' configs.", &["--unwire", "--remove"], Some(0)),
    c("status", "status", "Whether State runs, which agents are wired, and who it has heard from. Exits with 1 when it does not run.", &[], Some(0)),
    c("open", "open", "Open the dashboard, signed in as you.", &[], Some(0)),
    c("serve", "serve [--local | --cloud | --upstream URL --token T]", "Run the daemon in this terminal; --cloud runs a server for many workspaces.", &["--local", "--cloud", "--upstream=", "--token="], Some(0)),
    c("login", "login [URL] [--all]", "Connect this machine to a workspace server, confirmed in the browser.", &["--all"], Some(1)),
    c("join", "join LINK [--all]", "Connect with a workspace link (https://…/w/team#token=…).", &["--all"], Some(1)),
    c("logout", "logout [URL]", "Forget one workspace, or all of them.", &[], Some(1)),
    c("install", "install [REPO]", "Wire one repository (default: this folder) in its own .claude, .mcp.json and .codex files.\n`state up` wires every repository at once.", &[], Some(1)),
    c("mcp", "mcp KIND", "The MCP server over stdio, for an agent (claude, codex, …), an operator or a supervisor.", &[], None),
    c("hook", "hook KIND", "The hook command: reads an agent's hook payload on stdin.", &[], None),
    c("value", "value [DAYS]", "What State caught in the last DAYS (7) and what it cost the agents.", &[], Some(1)),
    c("watch", "watch [--until] [--json] [--every MIN]", "Print what happens among the agents. --until stops after the first news.", &["--until", "--json", "--every="], Some(0)),
    c("check", "check [FOLDER] [--base BRANCH] [--all] [--json]", "Try the merges of all branches before you make them. Changes nothing.", &["--base=", "--all", "--json"], Some(1)),
    c("land", "land [--check CMD] [--into BRANCH] [--push] [--update-folder]", "Bring this branch onto the branch that all work goes to, in one step. It merges what is new there, checks the\nresult again only if something of it concerns your branch (or nobody saw your branch pass its check), and\nmoves the branch before others come in between. When it stops, it says why, and nothing was moved.\n\n  --check CMD      the check. Else: git config state.check, else the one State saw pass in this folder\n  --into BRANCH    the branch to land on (default: the main branch)\n  --push           push it to the remote, too\n  --update-folder  if BRANCH is checked out in another folder without changes, bring that folder along", &["--check=", "--into=", "--push", "--update-folder"], Some(0)),
    c("recall", "recall [FILE#FUNCTION [WHY] [--tell]] | recall ID | recall --close ID [NOTE]", "Call a function back that others already build on. It only shows who calls it, copied it or read it, until you add\n--tell with the reason: then each agent whose work has it hears so at its next step, and whoever begins to use or copy\nit later, until you close the recall. Without a function: the open recalls and how far each is.\n\n  FILE#FUNCTION   src/net.ts#retry, src/net.ts#Client.send; #retry@BRANCH for the version on that branch\n  --tell          recall it: tell those it concerns\n  --close ID      end a recall\n  --json          the answer as data", &["--tell", "--json", "--close="], Some(2)),
    c("rpc", "rpc METHOD [JSON]", "Call the daemon's API.", &[], Some(2)),
    c("cloud", "cloud init NAME | cloud token WS NAME [ROLE] | cloud tokens WS | cloud revoke WS ID|NAME | cloud list", "Manage workspaces and tokens in this server's storage.", &[], Some(4)),
    c("bench", "bench [N] | bench scale [FILES WORKTREES AGENTS OPS] | bench swarm | bench chaos", "Benchmarks and load tests (docs/cli.md).", &["--agents=", "--minutes=", "--pace=", "--files=", "--edges=", "--repo=", "--url=", "--setup=", "--out=", "--only="], Some(5)),
    c("version", "version", "Print the version.", &[], Some(0)),
];

fn all() -> String {
    let lines: String = COMMANDS.iter().map(|c| format!("  {}\n", c.usage)).collect();
    format!("usage: state <command>\n\n{lines}\nMore on one: state help COMMAND\nDocs: https://github.com/one-state/state/tree/main/docs")
}

fn one(c: &Command) -> String {
    format!("usage: state {}\n\n{}", c.usage, c.what)
}

/// What to say instead of running the command, and the exit code.
fn answer(args: &[String]) -> Option<(String, i32)> {
    let asks = |a: &str| matches!(a, "--help" | "-h");
    let Some(name) = args.first().map(|s| s.as_str()) else { return Some((all(), 0)) };
    let find = |n: &str| COMMANDS.iter().find(|c| c.name == n);
    if asks(name) || name == "help" {
        return Some((args.get(1).and_then(|n| find(n)).map(one).unwrap_or_else(all), 0));
    }
    if matches!(name, "--version" | "-V") {
        return None;
    }
    let Some(c) = find(name) else { return Some((format!("unknown command: {name}\n\n{}", all()), 2)) };
    let rest = &args[1..];
    let Some(max) = c.words else { return rest.first().filter(|a| asks(a)).map(|_| (one(c), 0)) };
    let (mut words, mut i) = (0, 0);
    while let Some(a) = rest.get(i) {
        let refuse = |why: String| Some((format!("{why}: nothing was done\n\n{}", one(c)), 2));
        if asks(a) {
            return Some((one(c), 0));
        } else if c.options.contains(&format!("{a}=").as_str()) {
            i += 1;
            if rest.get(i).is_none_or(|v| v.starts_with("--")) {
                return refuse(format!("{a} needs a value"));
            }
        } else if a.starts_with('-') && a.len() > 1 && !c.options.contains(&a.as_str()) {
            return refuse(format!("unknown option {a}"));
        } else if !a.starts_with('-') {
            words += 1;
            if words > max {
                return refuse(format!("unexpected \"{a}\""));
            }
        }
        i += 1;
    }
    None
}

/// Ends here when the command line is a question or a mistake.
pub fn check(args: &[String]) {
    match answer(args) {
        None => {}
        Some((text, 0)) => {
            println!("{text}");
            std::process::exit(0)
        }
        Some((text, code)) => {
            eprintln!("{text}");
            std::process::exit(code)
        }
    }
}

/// A command that cannot go on with what it was given.
pub fn stop(command: &str, why: &str) -> ! {
    let c = COMMANDS.iter().find(|c| c.name == command);
    eprintln!("{why}\n\n{}", c.map(one).unwrap_or_else(all));
    std::process::exit(2)
}

/// A command that was asked right and cannot do it.
pub fn fail(why: impl std::fmt::Display) -> ! {
    eprintln!("{why}");
    std::process::exit(1)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_question_or_a_mistake_runs_nothing() {
        let code = |line: &str| super::answer(&line.split_whitespace().map(str::to_string).collect::<Vec<_>>()).map(|a| a.1);
        for ok in ["up", "up https://x --all --no-service", "install .", "serve --upstream https://x --token -t", "check /r --base main --json", "watch --every 5", "value 3", "hook claude --anything", "mcp claude", "rpc a.b {\"x\":-1}", "recall", "recall a.ts#f why --tell", "recall --close r1 done", "bench swarm --agents 5 --minutes 1", "--version", "cloud token a b agent"] {
            assert_eq!(code(ok), None, "{ok}");
        }
        for asked in ["", "help", "--help", "help up", "up --help", "install -h", "mcp --help", "cloud token --help", "up --all --help"] {
            assert_eq!(code(asked), Some(0), "{asked}");
        }
        for wrong in ["upp", "up --bogus", "up a b", "down now", "open foo", "serve --upstream", "serve --upstream --token", "install --force", "status -v", "recall a b c", "recall --close"] {
            assert_eq!(code(wrong), Some(2), "{wrong}");
        }
    }
}
