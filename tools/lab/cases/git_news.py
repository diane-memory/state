"""Is the news right? A labelled corpus of changes: whoever works on what a change touches must be
told, and nobody else. Every case is a small repository of its own with a State of its own and three
shimmed agents (real hooks, no model): A makes the change, B works on something the change breaks (or
does not), C works on something unrelated and must never hear anything.

    STATE_LAB_BIN=... python3 tools/lab/cases/git_news.py [--only REGEX] [--jobs 10] [--out DIR]

What is scored is the text that reached B and C (hook output), not what was queued. Labels for B:
  yes  its code breaks (or it holds a claim that is now false) once it meets the change: it must hear
       level: `act` when the change is in its own copy, `check` when it is on another branch
  may  nothing breaks but it is good to know: silence and [fyi] are both right, more is an urgency error
  no   nothing it works on is touched: any news is a false alarm
A must not be told of its own change.
On Linux the machine may have no inotify instance left (128 per user by default, and editors and agent
CLIs use them up): State then polls every 2 s, which hides what it does with file events. The script
then plays the file watcher itself (each change on disk becomes the nudge a Bash hook gives, the same
path in the scanner); --poll leaves State to poll. The last line says which it was.
Costs nothing: no model is called. Prints a table by category and every error with its text; writes
cases.json to --out.
"""
import argparse
import concurrent.futures
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import traceback

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))
import labkit  # noqa: E402

CASES = []
LEVEL = {"fyi": 1, "check": 2, "act": 3}
# not news about a change: the author's receipt, plans, messages
IGNORED = {"impact", "intention", "decision", "directive", "task", "check", "resolved"}


class Agent(labkit.Session):
    """A session that keeps every line of State's news its model would have seen."""

    def __init__(self, *a, **k):
        super().__init__(*a, **k)
        self.lines = []

    def hook(self, event, **fields):
        deny, ctx = super().hook(event, **fields)
        self.take(ctx)
        return deny, ctx

    def take(self, ctx):
        for l in (ctx or "").splitlines():
            m = re.match(r"\[(act|check|fyi)\] (.*)", l)
            if m:
                self.lines.append((m[1], m[2]))
            elif l.startswith("[state] ") and "edited recently by" in l:
                self.lines.append(("check", l[8:]))


class Ctx:
    """One case: its folder, repository, daemon and agents."""

    def __init__(self, root, case):
        self.root, self.case = pathlib.Path(root), case
        self.main = self.root / "shop"
        self.main.mkdir(parents=True)
        self.git("init", "-q", "-b", "main")
        for k, v in (("user.name", "Lab"), ("user.email", "lab@example.com"), ("commit.gpgsign", "false"), ("core.hooksPath", "/dev/null"), ("protocol.file.allow", "always")):
            self.git("config", k, v)
        for p, text in case["files"].items():
            f = self.main / p
            f.parent.mkdir(parents=True, exist_ok=True)
            f.write_text(text)
        if case.get("setup"):
            case["setup"](self)
        self.git("add", "-A")
        self.git("commit", "-qm", "base", "--allow-empty")
        self.born = time.time()
        self.daemon = labkit.Daemon(self.root / "daemon")
        self.agents = []
        self.done = threading.Event()
        self.watch = "inotify" if "File watching unavailable" not in (self.root / "daemon/daemon.log").read_text() else "polling" if case.get("poll") else "played"
        if self.watch == "played":
            threading.Thread(target=self.play_watcher, daemon=True).start()

    def play_watcher(self):
        """What inotify would tell the daemon: something changed in this worktree or its git folder."""
        def look(folder):
            seen = {}
            stack = [folder]
            while stack:
                try:
                    entries = list(os.scandir(stack.pop()))
                except OSError:
                    continue
                for e in entries:
                    try:
                        if e.is_dir(follow_symlinks=False):
                            if e.name not in ("objects", "worktrees", "node_modules"):
                                stack.append(e.path)
                        elif not e.name.endswith(".lock"):
                            st = e.stat(follow_symlinks=False)
                            seen[e.path] = (st.st_mtime_ns, st.st_size, st.st_ino)
                    except OSError:
                        pass
            return seen
        was = {}
        while not self.done.wait(0.02):
            for s in list(self.agents):
                if s.cwd in was and any(o is not s and o.cwd == s.cwd for o in self.agents[:self.agents.index(s)]):
                    continue  # one agent speaks for a shared folder
                now = {}
                for d in (s.cwd, str(self.main / ".git/worktrees" / pathlib.Path(s.cwd).name)):
                    now.update(look(d))
                if s.cwd in was and was[s.cwd] != now:
                    p = subprocess.run([str(s.bin / "state-hook"), s.kind], input=json.dumps({"hook_event_name": "PostToolUse", "session_id": s.session, "cwd": s.cwd, "tool_name": "Bash", "tool_input": {"command": "true"}, "tool_response": {}}), capture_output=True, text=True, env=labkit.clean_env(STATE_URL=s.url, STATE_PROCESS=s.process), cwd=self.root)
                    s.take(json.loads(p.stdout or "{}").get("hookSpecificOutput", {}).get("additionalContext", ""))
                was[s.cwd] = now

    def git(self, *args, cwd=None, ok=False):
        p = subprocess.run(["git", *args], cwd=cwd or self.main, capture_output=True, text=True, env=labkit.clean_env(HOME=self.root, GIT_CONFIG_GLOBAL="/dev/null", GIT_ALLOW_PROTOCOL="file"))
        if p.returncode and not ok:
            raise RuntimeError(f"git {' '.join(args)}: {p.stderr}")
        return p.stdout

    def agent(self, name, folder=False):
        """An agent in a worktree of its own on branch `name`, or in the main checkout."""
        d = self.main
        if not folder:
            d = self.root / name
            self.git("worktree", "add", "-q", "-b", name, str(d), ok=(d.exists()))
        s = Agent(d, self.daemon.url, shell_env={"HOME": str(self.root), "GIT_CONFIG_GLOBAL": "/dev/null"}, log=self.root / f"{name}.jsonl")
        s.name = name
        s.start(f"work on part {name}")
        self.agents.append(s)
        return s

    def settle(self, quiet=1.0, least=1.6, most=20):
        """Until the daemon has written nothing for `quiet` seconds."""
        t0, last, seen = time.time(), time.time(), -1
        while time.time() - t0 < most:
            n = len(self.daemon.events())
            if n != seen:
                seen, last = n, time.time()
            if time.time() - last >= quiet and time.time() - t0 >= least:
                return
            time.sleep(0.1)

    def phase(self, at):
        """Wait for a moment `at` seconds after one of the daemon's 5 s ticks (see overlap-before-tick)."""
        time.sleep((at - (time.time() - self.born)) % 5)

    def hear(self, s):
        """The agent's next turn: everything pending is delivered."""
        s.prompt("go on")

    def mark(self):
        """What was said so far is not scored."""
        self.settle()
        for s in self.agents:
            self.hear(s)
            s.lines.clear()

    def file(self, s, p):
        return (pathlib.Path(s.cwd) / p).read_text()


def case(name, cat, files, change, dep="src/page.ts", link="edit", want="yes", level="check", folder=False, wait=0, setup=None, says=None, never=None, why="", known="", other="src/other.ts", before=None, others_act=False):
    CASES.append(dict(name=name, cat=cat, files=files, change=change, dep=dep, link=link, want=want, level=level, folder=folder, wait=wait, setup=setup, says=says, never=never, why=why, known=known, other=other, before=before, others_act=others_act))


def sub(path, *pairs):
    """A change made with the Edit tool: each (old, new) in turn."""
    def go(x):
        for old, new in pairs:
            r = x.a.edit(path, old, new)
            assert "error:" not in r.splitlines()[0], r
    return go


def write(path, text):
    return lambda x: x.a.write(path, text)


def sh(cmd):
    def go(x):
        out = x.a.sh(cmd)
        assert "[exit " not in out, out
    return go


def run(c, base, keep):
    root = pathlib.Path(base) / c["name"]
    shutil.rmtree(root, ignore_errors=True)
    root.mkdir(parents=True)
    x = None
    out = {k: c[k] for k in ("name", "cat", "want", "level", "why", "known", "folder", "link")}
    try:
        x = Ctx(root, c)
        x.a, x.b, x.c = (x.agent(n, c["folder"]) for n in "abc")
        x.settle()
        comment = "# " if c["dep"].endswith(".py") else "// "
        if c["link"] == "edit":
            x.b.read(c["dep"])
            x.b.write(c["dep"], x.file(x.b, c["dep"]) + f"{comment}b is at work here\n")
        elif c["link"] == "read":
            x.b.read(c["dep"])
        if c["other"]:
            x.c.write(c["other"], x.file(x.c, c["other"]) + "\n")
        x.settle()
        if c["before"]:
            c["before"](x)
        x.mark()
        x.t0 = len(x.daemon.events())
        if c["cat"] in ("overlap", "whose change"):
            x.phase(c.get("at") or 0.6)
        c["change"](x)
        x.settle(least=max(1.6, c["wait"]), most=max(20, c["wait"] + 10))
        for s in x.agents:
            x.hear(s)
        ev = x.daemon.events()
        kinds = {b["n"]["text"]: b["n"]["kind"] for _, _, k, _, b in ev if k == "notified"}
        for who in ("a", "b", "c"):
            s = getattr(x, who)
            out[who] = [(lv, kinds.get(t, "pre-edit"), t) for lv, t in s.lines if kinds.get(t, "pre-edit") not in IGNORED]
            out[who + "_also"] = [(lv, kinds.get(t), t) for lv, t in s.lines if kinds.get(t, "pre-edit") in IGNORED]
        out["problems_open"] = sum(1 for e in ev if e[2] == "conflict_opened") - sum(1 for e in ev if e[2] == "conflict_resolved")
        out["api_events"] = [{"removed": b["removed"], "added": b["added"], "by": b.get("agent")} for _, _, k, _, b in ev[x.t0:] if k == "contract_changed"]
        out.update(verdict(c, out))
    except Exception as e:
        out["error"] = f"{e}\n{traceback.format_exc()}"
    finally:
        if x:
            x.done.set()
            out["watch"] = x.watch
            for s in x.agents:
                try:
                    s.end()
                except Exception:
                    pass
            x.daemon.stop()
        if not keep:
            shutil.rmtree(root, ignore_errors=True)
    return out


def verdict(c, out):
    """right | missed | false alarm | too loud | too quiet | says little | says false"""
    top = max((LEVEL[l] for l, _, _ in out["b"]), default=0)
    want = c["want"]
    wrong = c["never"] and any(re.search(c["never"], t) for _, _, t in out["b"])
    if wrong:
        v = "says false"
    elif want == "yes":
        v = "missed" if not top else "too quiet" if top < LEVEL[c["level"]] else "too loud" if top > LEVEL[c["level"]] else "right"
        if v == "right" and c["says"] and not any(re.search(c["says"], t) for _, _, t in out["b"]):
            v = "says little"
    elif want == "may":
        v = "too loud" if top > 1 else "right"
    else:
        v = "false alarm" if top else "right"
    if c["others_act"]:  # C (or B) changes files too: A and C have news of their own
        return {"b_verdict": v, "a_verdict": "right", "c_verdict": "right"}
    own = [t for _, kind, t in out["a"] if kind in ("contract_changed", "changed")]
    return {"b_verdict": v, "a_verdict": "false alarm" if own else "right", "c_verdict": "false alarm" if out["c"] else "right"}


# ---------------------------------------------------------------- the corpus: TypeScript

USER = """export interface User {
  id: string;
  name: string;
  nick?: string;
}

export const MAX_USERS = 10;

export function loadUser(id: string): User {
  const found = { id, name: "x" };
  return found;
}

export function countUsers(list: User[]): number {
  return list.length;
}

function secret(a: number): number {
  return a + 1;
}

export class UserStore {
  items: User[] = [];
  add(u: User): void {
    this.items.push(u);
  }
}
"""
PAGE = """import { loadUser } from "./user";

export function page(id: string): string {
  return loadUser(id).name;
}
"""
OTHER = "export function other(): number {\n  return 1;\n}\n"
TS = {"src/user.ts": USER, "src/page.ts": PAGE, "src/other.ts": OTHER}
U = "src/user.ts"
SIG = ("export function loadUser(id: string): User {", "export function loadUser(id: string, tenant: string): User {")

# more to use, nothing to change
case("ts-add-export", "additive", TS, sub(U, ("export const MAX_USERS = 10;", "export const MAX_USERS = 10;\nexport const MIN_USERS = 1;")), want="may")
case("ts-add-optional-param", "additive", TS, sub(U, (SIG[0], "export function loadUser(id: string, tenant?: string): User {")), want="may", why="every call still compiles")
case("ts-add-default-param", "additive", TS, sub(U, (SIG[0], 'export function loadUser(id: string, tenant = "main"): User {')), want="may", why="every call still compiles")
case("ts-add-optional-field", "additive", TS, sub(U, ("  nick?: string;", "  nick?: string;\n  email?: string;")), want="may")
case("ts-add-optional-field-beside-method", "additive", {**TS, U: USER.replace("  name: string;", "  name: string;\n  rename(to: string): void;")}, sub(U, ("  nick?: string;", "  nick?: string;\n  email?: string;")), want="may", why="the interface has a method")
case("ts-add-optional-field-no-semicolons", "additive", {**TS, U: USER.replace("string;\n", "string\n")}, sub(U, ("  nick?: string\n", "  nick?: string\n  email?: string\n")), want="may", why="the repository's style has no semicolons")
case("ts-add-method", "additive", TS, sub(U, ("  add(u: User)", "  clear(): void {}\n  add(u: User)")), want="may")
case("ts-add-export-same-folder", "additive", TS, sub(U, ("export const MAX_USERS = 10;", "export const MAX_USERS = 10;\nexport const MIN_USERS = 1;")), want="may", folder=True)

# something B uses went away or changed
case("ts-rename", "breaking", TS, sub(U, ("function loadUser", "function fetchUser")), says="fetchUser")
case("ts-remove", "breaking", TS, sub(U, (USER[USER.index("export function loadUser"):USER.index("export function countUsers")], "")), says="loadUser")
case("ts-signature", "breaking", TS, sub(U, SIG), says="tenant")
case("ts-return-type", "breaking", TS, sub(U, (SIG[0], "export async function loadUser(id: string): Promise<User> {")), says="Promise")
case("ts-field-removed", "breaking", TS, sub(U, ("  name: string;\n", "")), says="name")
case("ts-field-now-optional", "breaking", TS, sub(U, ("  name: string;", "  name?: string;")), says="name")
case("ts-field-now-required", "breaking", {**TS, "src/page.ts": 'import type { User } from "./user";\n\nexport const guest: User = { id: "0", name: "guest" };\n'}, sub(U, ("  nick?: string;", "  nick: string;")), says="nick")
case("ts-field-type", "breaking", TS, sub(U, ("  name: string;", "  name: { first: string; last: string };")), says="name")
case("ts-class-method", "breaking", {**TS, "src/page.ts": 'import { UserStore } from "./user";\n\nexport const store = new UserStore();\nstore.add({ id: "1", name: "a" });\n'}, sub(U, ("  add(u: User): void {", "  add(u: User, at: number): void {")), says="at: number")
case("ts-signature-same-folder", "breaking", TS, sub(U, SIG), folder=True, level="act", says="tenant")
case("ts-signature-read-same-folder", "breaking", TS, sub(U, SIG), folder=True, link="read", level="act", says="tenant")
case("ts-signature-read", "breaking", TS, sub(U, SIG), link="read", says="tenant")
case("ts-signature-late-reader", "breaking", TS, lambda x: (sub(U, SIG)(x), x.settle(), x.b.read("src/page.ts")), link="none", says="tenant", why="B opens the dependent after the change")

DEFAULT = "export default function loadUser(id: string): string {\n  return id;\n}\n"
case("ts-default-export", "breaking", {**TS, U: DEFAULT, "src/page.ts": PAGE.replace("{ loadUser }", "loadUser").replace(".name", "")}, sub(U, ("(id: string)", "(id: string, tenant: string)")), says="tenant")
case("ts-default-export-by-name", "export forms", {**TS, U: DEFAULT.replace("export default ", "") + "\nexport default loadUser;\n", "src/page.ts": PAGE.replace("{ loadUser }", "loadUser").replace(".name", "")}, sub(U, ("(id: string)", "(id: string, tenant: string)")), says="tenant", why="function f(…){…} export default f")
case("ts-export-clause", "export forms", {**TS, U: "function loadUser(id: string): { name: string } {\n  return { name: id };\n}\n\nexport { loadUser };\n"}, sub(U, ("(id: string)", "(id: string, tenant: string)")), says="tenant", why="function f(…){…} export { f }")
case("ts-export-object", "export forms", {**TS, U: "export const users = {\n  load(id: string): string {\n    return id;\n  },\n};\n", "src/page.ts": 'import { users } from "./user";\n\nexport const page = (id: string): string => users.load(id);\n'}, sub(U, ("  load(id: string)", "  fetch(id: string)")), says="fetch|load", why="export const users = { load() {} }")
case("ts-zod-schema", "export forms", {**TS, U: 'import { z } from "zod";\n\nexport const User = z.object({\n  id: z.string(),\n  name: z.string(),\n});\n', "src/page.ts": 'import { User } from "./user";\n\nexport const page = (raw: unknown): string => User.parse(raw).name;\n'}, sub(U, ("  name: z.string(),", "  fullName: z.string(),")), says="ame", why="the shape is a value, z.object({…})")
CJS = {"src/user.js": "function loadUser(id) {\n  return { id };\n}\n\nmodule.exports = { loadUser };\n", "src/page.js": 'const { loadUser } = require("./user");\n\nmodule.exports = { page: (id) => loadUser(id).id };\n', "src/other.ts": OTHER}
case("js-commonjs-signature", "export forms", CJS, sub("src/user.js", ("loadUser(id)", "loadUser(tenant, id)")), dep="src/page.js", says="tenant", why="module.exports = { f }")
case("js-commonjs-removed", "breaking", CJS, sub("src/user.js", ("function loadUser", "function fetchUser"), ("{ loadUser }", "{ fetchUser }")), dep="src/page.js", says="loadUser")

# B imports the file and uses nothing of what changed
case("ts-other-symbol-removed", "unused symbol", TS, sub(U, ("export const MAX_USERS = 10;\n", "")), want="no", why="B imports only loadUser")
case("ts-other-symbol-signature", "unused symbol", TS, sub(U, ("countUsers(list: User[])", "countUsers(list: User[], max: number)")), want="no", why="B imports only loadUser")
case("ts-other-symbol-same-folder", "unused symbol", TS, sub(U, ("countUsers(list: User[])", "countUsers(list: User[], max: number)")), want="no", folder=True, why="B imports only loadUser")
case("ts-other-class-method", "unused symbol", TS, sub(U, ("  add(u: User): void {", "  add(u: User, at: number): void {")), want="no", why="B imports only loadUser")

# no change of the API
case("ts-body", "no API change", TS, sub(U, ('name: "x"', 'name: "y"')), want="no")
case("ts-body-same-folder", "no API change", TS, sub(U, ('name: "x"', 'name: "y"')), want="no", folder=True)
case("ts-comment", "no API change", TS, sub(U, ("export function loadUser", "/** Loads one user. */\nexport function loadUser")), want="no")
case("ts-private-function", "no API change", TS, sub(U, ("secret(a: number)", "secret(a: number, b: number)")), want="no")
case("ts-format-signature", "no API change", TS, sub(U, (SIG[0], "export function loadUser(\n  id: string,\n): User {")), want="no")
case("ts-format-semicolons", "no API change", {**TS, U: USER.replace("string;\n", "string\n")}, sub(U, ("  id: string\n  name: string\n  nick?: string\n", "  id: string;\n  name: string;\n  nick?: string;\n")), want="no", why="a formatter added semicolons")
case("ts-format-quotes", "no API change", {**TS, U: USER + "export type Role = 'admin' | 'guest';\n"}, sub(U, ("'admin' | 'guest'", '"admin" | "guest"')), want="no", why="a formatter changed quotes")
case("ts-reorder-fields", "no API change", TS, sub(U, ("  id: string;\n  name: string;", "  name: string;\n  id: string;")), want="no")
case("ts-rename-parameter", "no API change", TS, sub(U, (SIG[0], "export function loadUser(key: string): User {"), ("{ id, name", "{ id: key, name")), want="no", why="a positional parameter's name")
case("ts-type-annotation-added", "no API change", {**TS, U: USER.replace("export const MAX_USERS = 10", "export const MAX_USERS: number = 10")}, sub(U, ("MAX_USERS: number = 10", "MAX_USERS = 10")), want="no", why="a redundant annotation dropped")

# files that move
case("ts-git-mv", "moves", TS, sh("git mv src/user.ts src/account.ts && sed -i 's#./user#./account#' src/page.ts"), says="account", why="where it went is the news")
case("ts-mv-plain", "moves", TS, sh("mv src/user.ts src/account.ts"), says="account")
LIB = {"src/lib/user.ts": USER, "src/lib/more.ts": "export const more = 1;\n", "src/page.ts": PAGE.replace("./user", "./lib/user"), "src/other.ts": OTHER}
case("ts-git-mv-folder", "moves", LIB, sh("git mv src/lib src/core"), says="core|lib")
case("ts-mv-folder-commit", "moves", LIB, sh("git mv src/lib src/core && git commit -qam move"), says="core|lib")
case("ts-delete", "moves", TS, sh("rm src/user.ts"), says="removed|deleted")
case("ts-delete-same-folder", "moves", TS, sh("rm src/user.ts"), folder=True, level="act", says="removed|deleted")
case("ts-delete-read-same-folder", "moves", TS, sh("rm src/user.ts"), folder=True, link="read", level="act", says="removed|deleted", why="as above, but B has not edited its file")
case("ts-move-with-shim", "moves", TS, sh("git mv src/user.ts src/account.ts && echo 'export * from \"./account\";' > src/user.ts"), want="may", why="the old path still exports everything")

# through another file
BARREL = {"src/lib/user.ts": USER, "src/lib/index.ts": 'export * from "./user";\n', "src/page.ts": PAGE.replace("./user", "./lib"), "src/other.ts": OTHER}
case("ts-barrel-star", "re-exports", BARREL, sub("src/lib/user.ts", SIG), says="tenant", why="B imports ./lib, whose index does export *")
case("ts-barrel-star-same-folder", "re-exports", BARREL, sub("src/lib/user.ts", SIG), folder=True, level="act", says="tenant")
case("ts-barrel-named", "re-exports", {**BARREL, "src/lib/index.ts": 'export { loadUser } from "./user";\n'}, sub("src/lib/user.ts", SIG), says="tenant")
case("ts-barrel-type", "re-exports", {**BARREL, "src/lib/index.ts": 'export type { User } from "./user";\n', "src/page.ts": 'import type { User } from "./lib";\n\nexport const page = (u: User): string => u.name;\n'}, sub("src/lib/user.ts", ("  name: string;\n", "")), says="name")
case("ts-barrel-drops", "re-exports", BARREL, sub("src/lib/index.ts", ('export * from "./user";', 'export { countUsers } from "./user";')), says="user")
TWO = {**BARREL, "src/lib/order.ts": "export function loadOrder(id: string): string {\n  return id;\n}\n", "src/lib/index.ts": 'export * from "./user";\nexport * from "./order";\n'}
case("ts-barrel-other-file", "re-exports", TWO, sub("src/lib/order.ts", ("(id: string)", "(id: string, tenant: string)")), want="no", why="B takes loadUser from the barrel, order.ts defines loadOrder")
case("ts-barrel-alias-twice", "re-exports", {**BARREL, "src/lib/index.ts": 'export { loadUser as getUser } from "./user";\n', "src/index.ts": 'export * from "./lib";\n', "src/page.ts": 'import { getUser } from "./index";\n\nexport const page = (id: string): string => getUser(id).name;\n'}, sub("src/lib/user.ts", SIG), says="tenant", why="two barrels, the first one renames")
case("ts-default-export-other-name", "export forms", {**TS, U: DEFAULT, "src/page.ts": PAGE.replace("{ loadUser }", "fetchIt").replace("loadUser(id).name", "fetchIt(id)")}, sub(U, ("(id: string)", "(id: string, tenant: string)")), says="tenant", why="B gives the default export a name of its own")
case("ts-export-object-key-gone", "export forms", {**TS, U: "export const users = {\n  load(id: string): string {\n    return id;\n  },\n  all: 1,\n};\n", "src/page.ts": 'import { users } from "./user";\n\nexport const page = (id: string): string => users.load(id);\n'}, sub(U, ("  load(id", "  find(id")), says="find")
MONO = {
    "package.json": '{ "name": "acme", "private": true, "workspaces": ["packages/*", "apps/*"] }\n',
    "packages/core/package.json": '{ "name": "@acme/core", "main": "dist/index.js", "types": "dist/index.d.ts" }\n',
    "packages/core/src/index.ts": 'export * from "./user";\n',
    "packages/core/src/user.ts": USER,
    "apps/web/package.json": '{ "name": "web", "dependencies": { "@acme/core": "*" } }\n',
    "apps/web/src/page.ts": PAGE.replace("./user", "@acme/core"),
    "src/other.ts": OTHER,
}
case("mono-workspace-barrel", "re-exports", MONO, sub("packages/core/src/user.ts", SIG), dep="apps/web/src/page.ts", says="tenant", why="the usual shape of a workspace package")
case("mono-workspace-direct", "breaking", {**{k: v for k, v in MONO.items() if k != "packages/core/src/user.ts"}, "packages/core/src/index.ts": USER}, sub("packages/core/src/index.ts", SIG), dep="apps/web/src/page.ts", says="tenant")
case("mono-tsconfig-paths", "breaking", {"tsconfig.json": '{\n  // aliases\n  "compilerOptions": { "baseUrl": ".", "paths": { "@core/*": ["packages/core/src/*"] } },\n}\n', "packages/core/src/user.ts": USER, "apps/web/src/page.ts": PAGE.replace("./user", "@core/user"), "src/other.ts": OTHER}, sub("packages/core/src/user.ts", SIG), dep="apps/web/src/page.ts", says="tenant")

# ---------------------------------------------------------------- HTTP

EXPRESS = {"server/app.ts": 'import express from "express";\nconst app = express();\napp.post("/api/login", (req, res) => res.json({}));\napp.get("/api/users/:id", (req, res) => res.json({}));\nexport default app;\n', "web/login.ts": 'export async function login(): Promise<Response> {\n  return fetch("/api/login", { method: "POST" });\n}\n', "web/user.ts": "export async function user(id: string): Promise<Response> {\n  return fetch(`/api/users/${id}`);\n}\n", "src/other.ts": OTHER}
case("http-path", "routes", EXPRESS, sub("server/app.ts", ("/api/login", "/api/auth/login")), dep="web/login.ts", says="/api/auth/login")
case("http-path-same-folder", "routes", EXPRESS, sub("server/app.ts", ("/api/login", "/api/auth/login")), dep="web/login.ts", folder=True, level="act", says="/api/auth/login")
case("http-removed-same-folder", "routes", EXPRESS, sub("server/app.ts", ('app.post("/api/login", (req, res) => res.json({}));\n', "")), dep="web/login.ts", folder=True, level="act", says="/api/login")
case("http-method", "routes", EXPRESS, sub("server/app.ts", ("app.post(", "app.put(")), dep="web/login.ts", says="PUT")
case("http-method-same-folder", "routes", EXPRESS, sub("server/app.ts", ("app.post(", "app.put(")), dep="web/login.ts", folder=True, level="act", says="PUT")
case("http-param-path", "routes", EXPRESS, sub("server/app.ts", ("/api/users/:id", "/api/people/:id")), dep="web/user.ts", says="people")
case("http-param-concat", "routes", {**EXPRESS, "web/user.ts": 'export async function user(id: string): Promise<Response> {\n  return fetch("/api/users/" + id);\n}\n'}, sub("server/app.ts", ("/api/users/:id", "/api/people/:id")), dep="web/user.ts", says="people", why='fetch("/api/users/" + id)')
case("http-param-renamed", "routes", EXPRESS, sub("server/app.ts", ("/api/users/:id", "/api/users/:userId")), dep="web/user.ts", want="no")
case("http-other-route", "routes", EXPRESS, sub("server/app.ts", ("/api/users/:id", "/api/people/:id")), dep="web/login.ts", want="no", why="B calls another route of the same file")
case("http-other-route-same-folder", "routes", EXPRESS, sub("server/app.ts", ("/api/users/:id", "/api/people/:id")), dep="web/login.ts", want="no", folder=True, why="B calls another route of the same file")
case("http-route-added", "routes", EXPRESS, sub("server/app.ts", ("export default app;", 'app.get("/api/health", (req, res) => res.json({}));\nexport default app;')), dep="web/login.ts", want="may")
ANSWER = {**EXPRESS, "server/app.ts": 'import express from "express";\nimport { list } from "./store";\nconst app = express();\napp.get("/api/orders", async (req, res) => {\n  const orders = await list(req.query.user);\n  res.json(orders.map((o) => o.id));\n});\napp.post("/api/login", (req, res) => res.json({}));\nexport default app;\n', "server/store.ts": "export async function list(user: string) {\n  return [];\n}\n", "web/orders.ts": 'export async function count(): Promise<number> {\n  return (await (await fetch("/api/orders")).json()).length;\n}\n'}
PAGED = ("res.json(orders.map((o) => o.id))", "res.json({ items: orders.map((o) => o.id), count: orders.length })")
case("http-answer", "routes", ANSWER, sub("server/app.ts", PAGED), dep="web/orders.ts", says="count", why="the route answers {items, count}, no list any more")
case("http-answer-same-folder", "routes", ANSWER, sub("server/app.ts", PAGED), dep="web/orders.ts", folder=True, says="count", why="the route answers {items, count}, no list any more")
case("http-answer-of-another-route", "routes", ANSWER, sub("server/app.ts", PAGED), dep="web/login.ts", want="no")
case("http-handler-refactored", "routes", ANSWER, sub("server/app.ts", ("  const orders = await list(req.query.user);\n", "  const user = req.query.user;\n  const orders = await list(user);\n")), dep="web/orders.ts", want="no", why="it answers what it did")
# a form that sends what a route takes imports nothing of the server; what the route's handler names is its API too
FORM = {"server/auth.ts": """import express from "express";
export const app = express();

export interface LoginRequest {
  email: string;
  password: string;
}

export interface Session {
  token: string;
  until: number;
}

export interface Lockout {
  email: string;
  tries: number;
}

export async function login(req: LoginRequest): Promise<Session> {
  return { token: req.email, until: 0 };
}

app.post("/api/auth/login", async (req, res) => {
  const seen: Lockout = await tries(req.ip);
  res.json(await login(req.body));
});
""", "web/src/LoginForm.tsx": """export function LoginForm({ email, password }) {
  const send = async () => {
    const r = await fetch("/api/auth/login", { method: "POST", body: JSON.stringify({ email, password }) });
    localStorage.token = (await r.json()).token;
  };
  return <button onClick={send}>Sign in</button>;
}
""", "src/other.ts": OTHER}
A, LF = "server/auth.ts", "web/src/LoginForm.tsx"
TENANT = ("  password: string;", "  password: string;\n  tenantId: string;")
case("http-type-field-added", "route types", FORM, sub(A, TENANT), dep=LF, says="tenantId", why="the form does not send it")
case("http-type-field-added-same-folder", "route types", FORM, sub(A, TENANT), dep=LF, folder=True, level="act", says="tenantId")
case("http-type-field-added-late-reader", "route types", FORM, lambda x: (sub(A, TENANT)(x), x.settle(), x.b.read(LF)), dep=LF, link="none", says="tenantId")
case("http-type-field-renamed", "route types", FORM, sub(A, ("  password: string;", "  secret: string;"), ("until: 0", "until: 1")), dep=LF, says="secret")
case("http-type-answer-field-renamed", "route types", FORM, sub(A, ("  token: string;", "  jwt: string;"), ("{ token:", "{ jwt:")), dep=LF, says="jwt", why="the form reads .token")
case("http-type-optional-field", "route types", FORM, sub(A, ("  password: string;", "  password: string;\n  otp?: string;")), dep=LF, want="no")
case("http-type-answer-field-added", "route types", FORM, sub(A, ("  until: number;", "  until: number;\n  scope: string;"), ("until: 0", 'until: 0, scope: ""')), dep=LF, want="no", why="more in the answer")
case("http-type-answer-field-not-read", "route types", FORM, sub(A, ("  until: number;", "  expires: number;"), ("until: 0", "expires: 0")), dep=LF, want="no", why="the form reads .token only")
case("http-type-of-the-handlers-own", "route types", FORM, sub(A, ("  tries: number;", "  tries: number;\n  since: number;")), dep=LF, want="no", why="the handler names it, and neither takes nor sends it")
case("http-type-no-route-names", "route types", {**FORM, A: FORM[A] + "\nexport interface Reset {\n  email: string;\n}\n"}, sub(A, ("export interface Reset {\n  email: string;", "export interface Reset {\n  email: string;\n  code: string;")), dep=LF, want="no", why="no route names it")
case("http-type-caller-sends-it-already", "route types", {**FORM, LF: FORM[LF].replace("{ email, password }", "{ email, password, tenantId }")}, sub(A, TENANT), dep=LF, want="no")
case("http-type-of-another-route", "route types", {**FORM, LF: FORM[LF].replace("/api/auth/login", "/api/auth/reset"), A: FORM[A] + 'app.post("/api/auth/reset", (req, res) => res.json({}));\n'}, sub(A, TENANT), dep=LF, want="no")
FAR = {**FORM, "server/types.ts": FORM[A][FORM[A].index("export interface"):FORM[A].index("export async function")], A: 'import express from "express";\nimport type { LoginRequest, Lockout, Session } from "./types";\n' + FORM[A][FORM[A].index("export const app"):FORM[A].index("export interface")] + FORM[A][FORM[A].index("export async function"):]}
case("http-type-of-another-file", "route types", FAR, sub("server/types.ts", TENANT), dep=LF, says="tenantId", why="the handler imports the type")
case("http-type-of-another-file-late-reader", "route types", FAR, lambda x: (sub("server/types.ts", TENANT)(x), x.settle(), x.b.read(LF)), dep=LF, link="none", says="tenantId")
case("http-type-of-another-file-optional", "route types", FAR, sub("server/types.ts", ("  password: string;", "  password: string;\n  otp?: string;")), dep=LF, want="no")
case("http-type-of-another-file-handlers-own", "route types", FAR, sub("server/types.ts", ("  tries: number;", "  tries: number;\n  since: number;")), dep=LF, want="no")
PYFORM = {"api/auth.py": "from fastapi import Depends, FastAPI\nfrom pydantic import BaseModel\n\napp = FastAPI()\n\n\nclass LoginRequest(BaseModel):\n    email: str\n    password: str\n\n\nclass User(BaseModel):\n    email: str\n    password: str\n\n\n@app.post(\"/api/auth/login\")\nasync def login(req: LoginRequest, me: User = Depends(current)):\n    return {}\n", "web/src/LoginForm.tsx": FORM[LF], "src/other.ts": OTHER}
case("fastapi-type-field-added", "route types", PYFORM, sub("api/auth.py", ("class LoginRequest(BaseModel):\n    email: str", "class LoginRequest(BaseModel):\n    tenant_id: str\n    email: str")), dep=LF, says="tenant_id")
case("fastapi-type-field-with-default", "route types", PYFORM, sub("api/auth.py", ("class LoginRequest(BaseModel):\n    email: str", "class LoginRequest(BaseModel):\n    otp: str = \"\"\n    email: str")), dep=LF, want="no")
case("fastapi-type-of-a-dependency", "route types", PYFORM, sub("api/auth.py", ("class User(BaseModel):\n    email: str", "class User(BaseModel):\n    age: int\n    email: str")), dep=LF, want="no", why="Depends gives it, not the caller")
MOUNT = {"server/app.ts": 'import express from "express";\nimport users from "./users";\nconst app = express();\napp.use("/api/users", users);\nexport default app;\n', "server/users.ts": 'import { Router } from "express";\nconst router = Router();\nrouter.get("/list", (req, res) => res.json([]));\nexport default router;\n', "web/user.ts": 'export async function users(): Promise<Response> {\n  return fetch("/api/users/list");\n}\n', "src/other.ts": OTHER}
case("http-mounted-router", "mounted routes", MOUNT, sub("server/users.ts", ("/list", "/all")), dep="web/user.ts", says="/all")
case("http-mount-moved", "mounted routes", MOUNT, sub("server/app.ts", ("/api/users", "/api/v2/users")), dep="web/user.ts", says="v2")
case("http-axios-base", "mounted routes", {**EXPRESS, "web/login.ts": 'import axios from "axios";\nconst api = axios.create({ baseURL: "/api" });\nexport const login = () => api.post("/login");\n'}, sub("server/app.ts", ("/api/login", "/api/auth/login")), dep="web/login.ts", says="/api/auth/login")
MOUNT2 = {**MOUNT, "server/app.ts": 'import express from "express";\nimport { users, orders } from "./routes";\nimport { limit } from "./limit";\nconst app = express();\napp.use("/api", limit);\napp.use("/api/users", users);\napp.use("/api/orders", orders);\nexport default app;\n', "server/limit.ts": "export function limit(req, res, next) {\n  next();\n}\n", "server/routes/index.ts": 'export { default as users } from "./users";\nexport { default as orders } from "./orders";\n', "server/routes/users.ts": MOUNT["server/users.ts"].replace("router.get", 'router.post("/", (req, res) => res.json({}));\nrouter.get'), "server/routes/orders.ts": MOUNT["server/users.ts"], "web/order.ts": 'export const orders = () => fetch("/api/orders/list");\n', "web/add.ts": 'export const add = () => fetch("/api/users", { method: "POST" });\n'}
case("http-mounted-through-barrel", "mounted routes", MOUNT2, sub("server/routes/users.ts", ("/list", "/all")), dep="web/user.ts", says="/all")
case("http-mounted-root", "mounted routes", MOUNT2, sub("server/routes/users.ts", ("router.post", "router.put")), dep="web/add.ts", says="PUT /", why='router.post("/") at /api/users')
case("http-mounted-other-router", "mounted routes", MOUNT2, sub("server/routes/orders.ts", ("/list", "/all")), dep="web/user.ts", want="no", why="B calls /list of the router next to it")
case("http-mounted-same-folder", "mounted routes", MOUNT2, sub("server/routes/users.ts", ("/list", "/all")), dep="web/user.ts", folder=True, level="act", says="/all")
case("http-mounted-late-reader", "mounted routes", MOUNT2, lambda x: (sub("server/routes/users.ts", ("/list", "/all"))(x), x.settle(), x.b.read("web/user.ts")), dep="web/user.ts", link="none", says="/all")
case("http-mount-removed", "mounted routes", MOUNT2, sub("server/app.ts", ('app.use("/api/users", users);\n', "")), dep="web/user.ts", says="MOUNT /api/users", why="nobody serves it any more")
case("http-mount-of-another", "mounted routes", MOUNT2, sub("server/app.ts", ("/api/orders", "/api/sales")), dep="web/user.ts", want="no")
case("http-middleware-moved", "mounted routes", MOUNT2, sub("server/app.ts", ('"/api", limit', '"/api/users", limit')), dep="web/user.ts", want="no", why="a middleware serves nothing")
case("http-mount-replaced", "mounted routes", {**MOUNT2, "server/app.ts": MOUNT2["server/app.ts"].replace('import { limit }', 'import members from "./members";\nimport { limit }'), "server/members.ts": MOUNT["server/users.ts"].replace("/list", "/all")}, sub("server/app.ts", ('"/api/users", users', '"/api/users", members')), dep="web/user.ts", says="members", why="the router that is there now has no /list")
case("http-mount-moved-middleware-stays", "mounted routes", MOUNT2, sub("server/app.ts", ('app.use("/api/users", users);', 'app.use("/api/users", limit);\napp.use("/v2/users", users);')), dep="web/user.ts", says="v2")
case("http-mount-replaced-by-its-like", "mounted routes", {**MOUNT2, "server/app.ts": MOUNT2["server/app.ts"].replace('import { limit }', 'import members from "./members";\nimport { limit }'), "server/members.ts": MOUNT["server/users.ts"]}, sub("server/app.ts", ('"/api/users", users', '"/api/users", members')), dep="web/user.ts", want="may", why="it serves /list as well")
case("http-router-made-by-a-function", "mounted routes", {**MOUNT, "server/app.ts": MOUNT["server/app.ts"].replace("import users", "import { usersRouter }").replace("users);", "usersRouter(db));"), "server/users.ts": 'import { Router } from "express";\nexport function usersRouter(db) {\n  const router = Router();\n  router.get("/list", (req, res) => res.json([]));\n  return router;\n}\n'}, sub("server/users.ts", ("/list", "/all")), dep="web/user.ts", says="/all")
case("http-local-router", "mounted routes", {**MOUNT, "server/app.ts": 'import express from "express";\nconst app = express();\nconst api = express.Router();\napi.get("/users/list", (req, res) => res.json([]));\napp.use("/api", api);\nexport default app;\n'}, sub("server/app.ts", ("/users/list", "/users/all")), dep="web/user.ts", says="/users/all")
case("http-fastify-prefix", "mounted routes", {**MOUNT, "server/app.ts": 'import Fastify from "fastify";\nimport users from "./users";\nconst app = Fastify();\napp.register(users, { prefix: "/api/users" });\nexport default app;\n', "server/users.ts": 'export default async function users(fastify) {\n  fastify.get("/list", async () => []);\n}\n'}, sub("server/users.ts", ("/list", "/all")), dep="web/user.ts", says="/all")
CLIENT = {**EXPRESS, "web/http.ts": 'import axios from "axios";\n\nexport const http = axios.create({\n  baseURL: import.meta.env.VITE_API ?? "http://localhost:3000/api",\n  timeout: 1000,\n});\n', "web/login.ts": 'import { http } from "./http";\n\nexport const login = () => http.post("/login");\n'}
case("http-client-of-another-file", "mounted routes", CLIENT, sub("server/app.ts", ("/api/login", "/api/auth/login")), dep="web/login.ts", says="/api/auth/login", why="the client and its baseURL are in another file")
case("http-client-of-another-file-other-route", "mounted routes", CLIENT, sub("server/app.ts", ("/api/users/:id", "/api/people/:id")), dep="web/login.ts", want="no")
FAST = {"api/main.py": 'from fastapi import FastAPI\n\napp = FastAPI()\n\n\n@app.get("/users/{user_id}")\ndef read_user(user_id: int):\n    return {}\n\n\n@app.get("/health")\ndef health():\n    return {}\n', "web/user.ts": "export const user = (id: string) => fetch(`/users/${id}`);\n", "jobs/sync.py": 'import httpx\n\n\ndef sync(uid):\n    return httpx.get(f"http://api:8000/users/{uid}")\n', "web/health.ts": 'export const health = () => fetch("/health");\n', "src/other.ts": OTHER}
case("fastapi-static-path", "routes", FAST, sub("api/main.py", ('"/health"', '"/healthz"')), dep="web/health.ts", says="healthz")
case("fastapi-param-path-ts", "routes", FAST, sub("api/main.py", ("/users/{user_id}", "/people/{user_id}")), dep="web/user.ts", says="people", why="/users/{user_id} is served, `/users/${id}` is called")
case("fastapi-param-path-py", "routes", FAST, sub("api/main.py", ("/users/{user_id}", "/people/{user_id}")), dep="jobs/sync.py", says="people")
FASTR = {"api/users.py": 'from fastapi import APIRouter\n\nrouter = APIRouter(prefix="/users")\n\n\n@router.get("/list")\ndef list_users():\n    return []\n', "api/main.py": 'from fastapi import FastAPI\n\nfrom api.users import router\n\napp = FastAPI()\napp.include_router(router)\n', "web/user.ts": 'export const users = () => fetch("/users/list");\n', "src/other.ts": OTHER}
case("fastapi-router-prefix", "routes", FASTR, sub("api/users.py", ('"/list"', '"/all"')), dep="web/user.ts", says="/all")
case("fastapi-include-prefix", "mounted routes", {**FASTR, "api/main.py": FASTR["api/main.py"].replace("(router)", '(router, prefix="/api")'), "web/user.ts": FASTR["web/user.ts"].replace("/users/list", "/api/users/list")}, sub("api/users.py", ('"/list"', '"/all"')), dep="web/user.ts", says="/all")

FASTD = {"api/main.py": 'from fastapi import FastAPI\n\nfrom .routers import items, users\n\napp = FastAPI()\napp.include_router(users.router, prefix="/api/users")\napp.include_router(items.router, prefix="/api/items")\n', "api/__init__.py": "", "api/routers/__init__.py": "", "api/routers/users.py": 'from fastapi import APIRouter\n\nrouter = APIRouter()\n\n\n@router.get("/")\ndef list_users():\n    return []\n\n\n@router.get("/{user_id}")\ndef read_user(user_id: int):\n    return {}\n', "api/routers/items.py": 'from fastapi import APIRouter\n\nrouter = APIRouter()\n\n\n@router.get("/{item_id}")\ndef read_item(item_id: int):\n    return {}\n', "web/user.ts": "export const user = (id: string) => fetch(`/api/users/${id}`);\n", "src/other.ts": OTHER}
case("fastapi-router-of-module", "mounted routes", FASTD, sub("api/routers/users.py", ('"/{user_id}"', '"/by-id/{user_id}"')), dep="web/user.ts", says="by-id", why="from .routers import users; include_router(users.router, prefix=)")
case("fastapi-other-router", "mounted routes", FASTD, sub("api/routers/items.py", ('"/{item_id}"', '"/by-id/{item_id}"')), dep="web/user.ts", want="no")
case("flask-blueprint", "mounted routes", {"app/__init__.py": 'from flask import Flask\n\n\ndef create_app():\n    app = Flask(__name__)\n    from . import users\n    app.register_blueprint(users.bp, url_prefix="/api/users")\n    return app\n', "app/users.py": 'from flask import Blueprint\n\nbp = Blueprint("users", __name__)\n\n\n@bp.route("/list")\ndef list_users():\n    return []\n', "web/user.ts": MOUNT["web/user.ts"], "src/other.ts": OTHER}, sub("app/users.py", ('"/list"', '"/all"')), dep="web/user.ts", says="/all")

# ---------------------------------------------------------------- a type from a file in between

FAR = {**TS, "src/session.ts": 'import type { User } from "./user";\nimport { loadUser } from "./user";\n\nexport function current(): User {\n  return loadUser("1");\n}\n\nexport function save(user: User): void {}\n\nexport function version(): string {\n  return "1";\n}\n', "src/page.ts": 'import { current } from "./session";\n\nexport const title = (): string => current().name;\n', "src/form.ts": 'import { save } from "./session";\n\nexport const add = (name: string): void => save({ id: "1", name });\n', "src/about.ts": 'import { version } from "./session";\n\nexport const about = (app: { name: string }): string => app.name + version();\n', "src/logout.ts": 'import { current } from "./session";\n\nexport const known = (): boolean => current() !== undefined;\n'}
RENAMED, REQUIRED = sub(U, ("  name: string;", "  fullName: string;")), sub(U, ("  nick?: string;", "  nick?: string;\n  email: string;"))
case("far-field-renamed", "type in between", FAR, RENAMED, says="has that type from src/session.ts", why="current().name, and page.ts never imports User")
case("far-field-renamed-same-folder", "type in between", FAR, RENAMED, folder=True, level="act", says="fullName")
case("far-field-renamed-late-reader", "type in between", FAR, lambda x: (RENAMED(x), x.settle(), x.b.read("src/page.ts")), link="none", says="fullName")
case("far-field-required", "type in between", FAR, REQUIRED, dep="src/form.ts", says="email", why="save({ id, name }) lacks a field now")
case("far-field-required-of-a-reader", "type in between", FAR, REQUIRED, want="no", why="B only reads a User")
case("far-field-optional", "type in between", FAR, sub(U, ("  nick?: string;", "  nick?: string;\n  email?: string;")), dep="src/form.ts", want="no")
case("far-other-field", "type in between", FAR, sub(U, ("  nick?: string;", "  handle?: string;")), want="no", why="B reads name")
case("far-name-of-something-else", "type in between", FAR, RENAMED, dep="src/about.ts", want="no", why="app.name, and nothing of session.ts that gives a User")
case("far-not-looked-into", "type in between", FAR, RENAMED, dep="src/logout.ts", want="no", why="B has a User and reads nothing of it")
case("far-function-changed", "type in between", FAR, sub(U, SIG), want="no", why="session.ts calls loadUser, B does not")
case("far-py-field", "type in between", {**{"app/__init__.py": "", "app/models.py": 'from dataclasses import dataclass\n\n\n@dataclass\nclass User:\n    id: str\n    name: str\n'}, "app/session.py": 'from .models import User\n\n\ndef current() -> User:\n    return User("1", "x")\n', "app/page.py": "from .session import current\n\n\ndef title() -> str:\n    return current().name\n", "src/other.ts": OTHER}, sub("app/models.py", ("    name: str", "    full_name: str")), dep="app/page.py", says="full_name")

# ---------------------------------------------------------------- Python

MODELS = 'from dataclasses import dataclass\n\nLIMIT = 10\n\n\n@dataclass\nclass User:\n    id: str\n    name: str\n\n\ndef load_user(id: str) -> User:\n    return User(id, "x")\n\n\ndef _secret(a):\n    return a\n'
PY = {"app/__init__.py": "", "app/models.py": MODELS, "app/page.py": "from .models import load_user\n\n\ndef page(id: str) -> str:\n    return load_user(id).name\n", "src/other.ts": OTHER}
M, P = "app/models.py", "app/page.py"
PSIG = ("def load_user(id: str)", "def load_user(id: str, tenant: str)")
case("py-relative-import", "breaking", PY, sub(M, PSIG), dep=P, says="tenant")
case("py-absolute-import", "breaking", {**PY, P: PY[P].replace("from .models", "from app.models")}, sub(M, PSIG), dep=P, says="tenant")
case("py-default-param", "additive", PY, sub(M, (PSIG[0], 'def load_user(id: str, tenant: str = "main")')), dep=P, want="may", why="every call still works")
case("py-field-with-default", "additive", PY, sub(M, ("    name: str\n", '    name: str\n    tenant: str = "main"\n')), dep=P, want="may", why="every User(id, name) still works")
case("py-field-required", "breaking", {**PY, P: 'from .models import User\n\nguest = User("0", "guest")\n'}, sub(M, ("    name: str\n", "    name: str\n    tenant: str\n")), dep=P, says="tenant")
case("py-from-package-import-module", "imports", {**PY, P: "from app import models\n\n\ndef page(id: str) -> str:\n    return models.load_user(id).name\n"}, sub(M, PSIG), dep=P, says="tenant", why="from app import models, app/__init__.py exists")
case("py-from-dot-import-module", "imports", {**PY, P: "from . import models\n\n\ndef page(id: str) -> str:\n    return models.load_user(id).name\n"}, sub(M, PSIG), dep=P, says="tenant", why="from . import models, __init__.py exists")
case("py-src-layout", "imports", {"src/shop/__init__.py": "", "src/shop/models.py": MODELS, "src/shop/page.py": PY[P].replace("from .models", "from shop.models"), "src/other.ts": OTHER, "pyproject.toml": "[project]\nname = 'shop'\n"}, sub("src/shop/models.py", PSIG), dep="src/shop/page.py", says="tenant", why="from shop.models import …, the package is in src/")
case("py-backend-folder", "imports", {"backend/app/__init__.py": "", "backend/app/models.py": MODELS, "backend/app/page.py": PY[P].replace("from .models", "from app.models"), "src/other.ts": OTHER}, sub("backend/app/models.py", PSIG), dep="backend/app/page.py", says="tenant", why="from app.models import …, the app is in backend/")
case("py-init-re-export", "re-exports", {**PY, "app/__init__.py": "from .models import load_user\n", "jobs/run.py": 'from app import load_user\n\nprint(load_user("1").name)\n'}, sub(M, PSIG), dep="jobs/run.py", says="tenant", why="__init__.py: from .models import load_user")
case("py-init-drops", "re-exports", {**PY, "app/__init__.py": "from .models import load_user\n", "jobs/run.py": 'from app import load_user\n\nprint(load_user("1").name)\n'}, sub("app/__init__.py", ("from .models import load_user\n", "")), dep="jobs/run.py", says="load_user", why="the package no longer offers it")
case("py-constant-renamed", "export forms", {**PY, P: "from .models import LIMIT\n\nprint(LIMIT)\n"}, sub(M, ("LIMIT = 10", "MAX_USERS = 10")), dep=P, says="LIMIT", why="a module constant without a type")
case("py-docstring", "no API change", PY, sub(M, ('    return User(id, "x")', '    """Loads one user."""\n    return User(id, "x")')), dep=P, want="no")
case("py-private", "no API change", PY, sub(M, ("def _secret(a)", "def _secret(a, b)")), dep=P, want="no")
case("py-other-symbol", "unused symbol", {**PY, M: MODELS + "\n\ndef drop_user(id: str) -> None:\n    pass\n"}, sub(M, ("def drop_user(id: str)", "def drop_user(id: str, why: str)")), dep=P, want="no", why="B imports only load_user")

# ---------------------------------------------------------------- Rust

RS = {"Cargo.toml": '[package]\nname = "shop"\nversion = "0.1.0"\nedition = "2021"\n', "src/main.rs": "mod other;\nmod page;\nmod user;\n\nfn main() {\n    page::page();\n}\n", "src/user.rs": "pub struct User {\n    pub id: String,\n}\n\npub enum Role {\n    Admin,\n    Guest,\n}\n\npub trait Store {\n    fn put(&self, u: User);\n}\n\npub fn load(id: &str) -> User {\n    User { id: id.into() }\n}\n\nfn secret(a: u8) -> u8 {\n    a\n}\n", "src/page.rs": "use crate::user::load;\n\npub fn page() -> String {\n    load(\"1\").id\n}\n", "src/other.rs": "pub fn other() {}\n"}
RSIG = ("pub fn load(id: &str)", "pub fn load(id: &str, tenant: &str)")
R = dict(dep="src/page.rs", other="src/other.rs")
case("rs-signature", "breaking", RS, sub("src/user.rs", RSIG), says="tenant", **R)
case("rs-struct-field", "breaking", {**RS, "src/page.rs": 'use crate::user::User;\n\npub fn page() -> User {\n    User { id: "1".into() }\n}\n'}, sub("src/user.rs", ("    pub id: String,\n", "    pub id: String,\n    pub tenant: String,\n")), says="tenant", why="every literal User { id } stops compiling", **R)
case("rs-trait-method", "breaking", {**RS, "src/page.rs": "use crate::user::{Store, User};\n\npub struct Mem;\nimpl Store for Mem {\n    fn put(&self, _u: User) {}\n}\npub fn page() {}\n"}, sub("src/user.rs", ("    fn put(&self, u: User);\n", "    fn put(&self, u: User);\n    fn drop_all(&self);\n")), says="drop_all", why="every impl Store stops compiling", **R)
case("rs-enum-variant", "breaking", {**RS, "src/page.rs": "use crate::user::Role;\n\npub fn page(r: Role) -> u8 {\n    match r {\n        Role::Admin => 1,\n        Role::Guest => 0,\n    }\n}\n"}, sub("src/user.rs", ("    Guest,\n", "    Guest,\n    Owner,\n")), says="Owner", **R)
case("rs-bare-module-path", "imports", {**RS, "src/main.rs": RS["src/main.rs"].replace("    page::page();", '    page::page();\n    user::load("1");')}, sub("src/user.rs", RSIG), dep="src/main.rs", other="src/other.rs", says="tenant", why="main.rs: mod user; user::load(…)")
case("rs-nested-use", "imports", {**RS, "src/page.rs": RS["src/page.rs"].replace("use crate::user::load;", "use crate::{\n    other::{other},\n    user::{load, User},\n};")}, sub("src/user.rs", RSIG), says="tenant", why="use crate::{a::{b}, user::{load}}", **R)
case("rs-pub-use", "re-exports", {**RS, "src/main.rs": RS["src/main.rs"].replace("mod user;", "mod model;"), "src/model/mod.rs": "mod user;\npub use user::load;\n", "src/model/user.rs": RS["src/user.rs"], "src/page.rs": RS["src/page.rs"].replace("crate::user", "crate::model")}, sub("src/model/user.rs", RSIG), says="tenant", why="model/mod.rs: pub use user::load", **R)
case("rs-workspace-crate", "imports", {"Cargo.toml": '[workspace]\nmembers = ["core", "web"]\n', "core/Cargo.toml": '[package]\nname = "shop-core"\nversion = "0.1.0"\n', "core/src/lib.rs": RS["src/user.rs"], "web/Cargo.toml": '[package]\nname = "web"\nversion = "0.1.0"\n[dependencies]\nshop-core = { path = "../core" }\n', "web/src/main.rs": 'use shop_core::load;\n\nfn main() {\n    load("1");\n}\n', "src/other.rs": "pub fn other() {}\n"}, sub("core/src/lib.rs", RSIG), dep="web/src/main.rs", other="src/other.rs", says="tenant", why="use shop_core::load")
case("rs-private", "no API change", RS, sub("src/user.rs", ("fn secret(a: u8)", "fn secret(a: u16)"), ("-> u8 {\n    a\n", "-> u16 {\n    a\n")), want="no", **R)

# ---------------------------------------------------------------- Go

GO = {"go.mod": "module example.com/shop\n\ngo 1.22\n", "user/user.go": "package user\n\ntype User struct {\n\tID string\n}\n\nfunc Load(id string) User {\n\treturn User{ID: id}\n}\n\nfunc secret(a int) int { return a }\n", "user/cache.go": 'package user\n\nfunc Warm() User {\n\treturn Load("1")\n}\n', "web/page.go": 'package web\n\nimport "example.com/shop/user"\n\nfunc Page() string {\n\treturn user.Load("1").ID\n}\n', "src/other.ts": OTHER}
GSIG = ("func Load(id string)", "func Load(id string, tenant string)")
case("go-import", "imports", GO, sub("user/user.go", GSIG), dep="web/page.go", says="tenant", why='import "example.com/shop/user"')
case("go-same-package", "imports", GO, sub("user/user.go", GSIG), dep="user/cache.go", says="tenant", why="files of one package need no import")
case("go-private", "no API change", GO, sub("user/user.go", ("secret(a int)", "secret(a int64)")), dep="web/page.go", want="no")
GOT = {**GO, "user/types.go": "package user\n\ntype User struct {\n\tID   string\n\tName string\n}\n\ntype Store struct{}\n\ntype Page struct {\n\tSize int\n}\n", "user/user.go": 'package user\n\nfunc New() *Store { return &Store{} }\n\nfunc (s *Store) Get(id string) User { return User{ID: id} }\n\nfunc Count() int { return 0 }\n', "user/cache.go": "package user\n\nfunc Size(p Page) int { return p.Size }\n", "web/page.go": 'package web\n\nimport users "example.com/shop/user"\n\nfunc Page() string {\n\treturn users.New().Get("1").Name\n}\n', "web/size.go": 'package web\n\nimport "example.com/shop/user"\n\nfunc Total() int {\n\treturn user.Count()\n}\n'}
case("go-field-of-a-result", "imports", GOT, sub("user/types.go", ("\tName string", "\tFull string")), dep="web/page.go", says="Name", why="users.New().Get(id).Name: the type is in another file than what gives it")
case("go-method-of-a-result", "imports", GOT, sub("user/user.go", ("Get(id string)", "Get(id string, tenant string)")), dep="web/page.go", says="tenant")
case("go-method-of-unexported-type", "imports", {**GO, "user/user.go": "package user\n\ntype store struct{}\n\nfunc New() *store { return nil }\n\nfunc (s *store) Get(id string) string { return id }\n", "user/cache.go": "package user\n", "web/page.go": 'package web\n\nimport "example.com/shop/user"\n\nvar p = user.New().Get("1")\n'}, sub("user/user.go", ("Get(id string)", "Get(id string, tenant string)")), dep="web/page.go", says="tenant", why="New gives a *store, which is not exported")
case("go-removed", "imports", GO, sub("user/user.go", ("func Load(", "func Fetch(")), dep="web/page.go", says="Fetch")
case("go-late-reader", "imports", GO, lambda x: (sub("user/user.go", ("func Load(", "func Fetch("))(x), x.settle(), x.b.read("web/page.go")), dep="web/page.go", link="none", says="Fetch", why="B opens the dependent after the function is gone")
case("go-other-name-of-package", "unused symbol", GOT, sub("user/user.go", ("func Count()", "func Count(all bool)")), dep="web/page.go", want="no", why="B takes New from the same file of the package")
case("go-other-file-of-package", "unused symbol", GOT, sub("user/cache.go", ("Size(p Page)", "Size(p Page, x int)")), dep="web/page.go", want="no", why="B imports the package and takes nothing of that file")
case("go-other-file-of-own-package", "unused symbol", GOT, sub("user/cache.go", ("Size(p Page)", "Size(p Page, x int)")), dep="user/user.go", want="no", why="one package, and nothing of that file is used")
case("go-field-nobody-reaches", "unused symbol", GOT, sub("user/types.go", ("\tName string", "\tFull string")), dep="web/size.go", want="no", why="B imports the package, and calls what has nothing to do with the type")
GOWEB = {"go.mod": GO["go.mod"], "api/main.go": 'package main\n\nimport "net/http"\n\nfunc main() {\n\tmux := http.NewServeMux()\n\tmux.HandleFunc("GET /api/users/{id}", nil)\n}\n', "web/user.ts": "export const user = (id: string) => fetch(`/api/users/${id}`);\n", "src/other.ts": OTHER}
case("go-route-param", "routes", GOWEB, sub("api/main.go", ("/api/users/{id}", "/api/people/{id}")), dep="web/user.ts", says="people", why='Go 1.22 "GET /api/users/{id}"')

# ---------------------------------------------------------------- undone, twice, by both


def heard(first):
    """A made `first` and B heard of it before the scored change."""
    def go(x):
        first(x)
        x.settle()
        x.hear(x.b)
        assert any("user.ts" in t for _, t in x.b.lines), "B did not hear of the first change"
    return go


BACK = sub(U, (SIG[1], SIG[0]))
case("undo-by-edit-heard", "undone", TS, BACK, before=heard(sub(U, SIG)), level="fyi", why="B was told to adapt to it, and it is gone")
case("undo-by-edit-heard-same-folder", "undone", TS, BACK, before=heard(sub(U, SIG)), folder=True, level="act", why="B was told to adapt to it, and it is gone")
case("undo-by-checkout-heard", "undone", TS, sh("git checkout -- src/user.ts"), before=heard(sub(U, SIG)), level="fyi", why="B was told to adapt to it, and it is gone")
case("undo-by-reset-heard-same-folder", "undone", TS, sh("git checkout -- src/user.ts"), before=heard(sub(U, SIG)), folder=True, level="act", why="B was told to adapt to it, and it is gone")
case("undo-by-edit-unheard", "undone", TS, lambda x: (sub(U, SIG)(x), x.settle(), BACK(x)), want="no", why="undone before B's next step")
case("undo-by-checkout-unheard", "undone", TS, lambda x: (sub(U, SIG)(x), x.settle(), sh("git checkout -- src/user.ts")(x)), want="no", why="undone before B's next step")
case("undo-by-reset-hard-unheard", "undone", TS, lambda x: (sub(U, SIG)(x), sh("git commit -qam sig")(x), x.settle(), sh("git reset -q --hard HEAD~1")(x)), want="no", why="undone before B's next step")
case("undo-late-reader", "undone", TS, lambda x: (sub(U, SIG)(x), x.settle(), sh("git checkout -- src/user.ts")(x), x.settle(), x.b.read("src/page.ts")), link="none", want="no", why="B opens the dependent after the change is gone")
case("second-break", "second change", TS, sub(U, ("  name: string;\n", "")), before=heard(sub(U, SIG)), says="name", known="K3")
case("second-break-same-folder", "second change", TS, sub(U, ("  name: string;\n", "")), before=heard(sub(U, SIG)), folder=True, level="act", says="name", known="K3")
case("second-break-after-commit", "second change", TS, sub(U, ("  name: string;\n", "")), before=lambda x: (heard(sub(U, SIG))(x), sh("git commit -qam one")(x)), says="name", known="K3")
MORE = sub(U, ("export const MAX_USERS", "export function send(to: string): void {}\n\nexport const MAX_USERS"))


def built_on_it(x):
    """A adds `send`, B hears of it and calls it, A makes it take a body, B follows."""
    MORE(x)
    for old, new, call in (("", "", 'send("a");\n'), ("send(to: string)", "send(to: string, body: string)", 'send("a", "b");\n')):
        if old:
            sub(U, (old, new))(x)
        x.settle()
        x.hear(x.b)
        x.b.write("src/page.ts", 'import { send } from "./user";\n\n' + call)
        x.settle()


case("addition-changed-then-renamed", "second change", TS, sub(U, ("function send(", "function post(")), before=built_on_it, folder=True, level="act", says="post", why="against the last commit it is only an addition")
case("second-break-unheard", "second change", TS, lambda x: (sub(U, SIG)(x), x.settle(), sub(U, ("  name: string;\n", ""))(x)), says="name", known="K3", why="B hears once, after both changes")
case("break-by-another", "second change", TS, lambda x: x.c.edit(U, "  name: string;\n", ""), before=heard(sub(U, SIG)), says="name", why="a second author", others_act=True)
case("same-change-by-both", "second change", TS, sub(U, SIG), before=lambda x: x.b.edit(U, *SIG), want="no", why="B's copy already has it", others_act=True)

# ---------------------------------------------------------------- what looks unused or unchanged, and is not

GOPKG = {"go.mod": "module shop\n\ngo 1.21\n", "store/store.go": "package store\n\nimport \"database/sql\"\n\nfunc Get(id string) *sql.Row {\n\treturn nil\n}\n", "store/row.go": "package store\n\ntype Row struct{}\n", "cmd/main.go": "package main\n\nimport \"shop/store\"\n\nfunc main() {\n\tstore.Get(\"1\").Scan()\n}\n", "src/other.ts": OTHER}
case("go-result-of-another-package", "near names", GOPKG, sub("store/store.go", ("*sql.Row", "*Row")), dep="cmd/main.go", says="Row", why="the Row of the package itself has no Scan")
case("ts-literal-type-shortened", "near names", {"src/bus.ts": "export function emit(kind: 'user.created'): void {}\n", "src/page.ts": "import { emit } from './bus';\nemit('user.created');\n", "src/other.ts": OTHER}, sub("src/bus.ts", ("'user.created'", "'created'")), says="created")
case("ts-handed-on-and-another-used", "near names", {**TS, "src/index.ts": 'import { countUsers } from "./user";\nexport { loadUser } from "./user";\nexport const none = countUsers([]);\n'}, sub(U, ("function loadUser(", "function fetchUser(")), dep="src/index.ts", says="fetchUser")
DEEP = {"src/main.rs": "mod git;\nmod page;\nfn main() {}\n", "src/git.rs": "pub mod deep {\n    pub fn low(a: u8) -> u8 { a }\n}\n", "src/page.rs": "use crate::git;\npub fn f() -> u8 { git::deep::low(1) }\n", "src/other.ts": OTHER}
case("rust-module-inside-a-file", "near names", DEEP, sub("src/git.rs", ("fn low(", "fn lower(")), dep="src/page.rs", says="lower")

# ---------------------------------------------------------------- one file, two agents

LONG = "".join(f"export function part{i}(): number {{\n  return {i};\n}}\n\n" for i in range(30))
OV = {"src/big.ts": LONG, "src/other.ts": OTHER, "src/page.ts": "export const page = 1;\n"}


def merges(x, path):
    """Git itself merges A's and B's copies of the file without a conflict."""
    (x.root / "base").write_text(x.case["files"][path])
    subprocess.run(["git", "merge-file", "-p", f"{x.a.cwd}/{path}", str(x.root / "base"), f"{x.b.cwd}/{path}"], check=True, capture_output=True)


def b_edits(path, old, new):
    return lambda x: x.b.edit(path, old, new)


case("overlap-same-lines", "overlap", OV, sub("src/big.ts", ("  return 3;", "  return 33;")), dep="src/big.ts", before=b_edits("src/big.ts", "  return 3;", "  return 333;"), wait=2)
case("overlap-far-apart", "overlap", OV, lambda x: (sub("src/big.ts", ("  return 3;", "  return 33;"))(x), merges(x, "src/big.ts")), dep="src/page.ts", before=b_edits("src/big.ts", "  return 27;", "  return 277;"), want="may", why="git merges the two without a conflict (checked)")
ADD_A = ("export function part3()", "export function alpha(): number {\n  return 0;\n}\n\nexport function part3()")
ADD_B = ("export function part27()", "export function beta(): number {\n  return 0;\n}\n\nexport function part27()")
case("overlap-both-add-exports", "whose change", OV, sub("src/big.ts", ADD_A), dep="src/page.ts", before=b_edits("src/big.ts", *ADD_B), want="may", never="removed .*beta", others_act=True, why="A added alpha; beta is B's own new export")
case("overlap-same-folder", "overlap", OV, sub("src/big.ts", ("  return 3;", "  return 33;")), dep="src/page.ts", before=b_edits("src/big.ts", "  return 27;", "  return 277;"), folder=True)
case("overlap-new-file", "overlap", OV, write("src/new.ts", "export const a = 1;\n"), before=lambda x: x.b.write("src/new.ts", "export const b = 2;\n"))
case("overlap-before-tick", "overlap", OV, write("src/new.ts", "export const a = 1;\n"), before=lambda x: x.b.write("src/new.ts", "export const b = 2;\n"), why="as overlap-new-file, just before the daemon's 5 s tick")
CASES[-1]["at"] = 4.98
case("overlap-undone", "overlap", OV, lambda x: x.b.edit("src/big.ts", "  return 3;", "  return 333;"), before=lambda x: (x.a.edit("src/big.ts", "  return 3;", "  return 33;"), x.settle(), x.a.sh("git checkout -- src/big.ts")), want="no", why="A dropped its edit before B began")
case("overlap-merged-and-pulled", "overlap", OV, lambda x: x.b.edit("src/big.ts", "  return 3;", "  return 333;"), before=lambda x: (x.a.edit("src/big.ts", "  return 5;", "  return 55;"), x.a.sh("git commit -qam five"), x.git("merge", "-q", "--ff-only", "a"), x.b.sh("git commit -qam wip; git merge -q main -m m")), want="no", why="A's change is merged, B has it")
case("overlap-worktree-removed", "overlap", OV, lambda x: x.b.edit("src/big.ts", "  return 3;", "  return 333;"), before=lambda x: (x.a.edit("src/big.ts", "  return 5;", "  return 55;"), x.a.sh("git commit -qam five"), x.git("merge", "-q", "--ff-only", "a"), x.b.sh("git commit -qam wip; git merge -q main -m m"), x.settle(), setattr(x.a, "cwd", str(x.main)), x.git("worktree", "remove", "--force", str(x.root / "a")), x.git("branch", "-D", "a")), want="no", wait=11, why="A merged, and its worktree is gone")
case("overlap-scratch-notes", "overlap", OV, write("NOTES.md", "a\n"), before=lambda x: x.b.write("NOTES.md", "b\n"), want="no")

# ---------------------------------------------------------------- git moves the files


def by_human(edits, branch="people", from_="main"):
    """A person who does not use State commits `edits` (path -> (old, new)) on `branch`."""
    def go(x):
        d = x.root / "human"
        x.git("clone", "-q", str(x.main), str(d))
        for k, v in (("user.name", "Person"), ("user.email", "p@example.com")):
            x.git("config", k, v, cwd=d)
        x.git("checkout", "-q", "-b", branch, f"origin/{from_}", cwd=d)
        for p, (old, new) in edits.items():
            f = d / p
            assert old in f.read_text()
            f.write_text(f.read_text().replace(old, new))
        x.git("commit", "-qam", "by a person", cwd=d)
        x.git("push", "-q", "origin", branch, cwd=d)
    return go


HUMAN = by_human({U: SIG})
NEWER = by_human({U: ("export const MAX_USERS = 10;", "export const MAX_USERS = 10;\nexport const NEWER = 1;")})
case("author-behind-main", "whose change", TS, sub(U, ("export class UserStore {", "export const EXTRA = 2;\nexport class UserStore {")), before=lambda x: (NEWER(x), x.b.sh("git commit -qam wip; git merge -q people -m m")), want="may", never="removed .*NEWER", why="A only added EXTRA; its branch is older than NEWER, which B has")
case("author-behind-breaking", "whose change", TS, sub(U, ("  name: string;", "  fullName: string;")), before=lambda x: (NEWER(x), x.b.sh("git commit -qam wip; git merge -q people -m m")), says="ullName", never="removed .*NEWER", why="A renamed a field; its branch is older than NEWER, which B has")
case("git-rebase", "git moves", TS, sh("git commit -qam wip --allow-empty; git rebase -q people"), before=HUMAN, want="may", why="A's branch caught up")
case("git-merge", "git moves", TS, sh("git merge -q people -m m"), before=HUMAN, want="may")
case("git-merge-shared-folder", "git moves under B", TS, sh("git merge -q people -m m --autostash"), before=HUMAN, folder=True, level="act", says="tenant", why="B's folder now holds the new API; its author does not use State")
case("git-pull-shared-folder", "git moves under B", TS, sh("git pull -q --no-rebase --no-edit ../human people"), before=HUMAN, folder=True, level="act", says="tenant", why="B's folder now holds the new API; its author does not use State")
case("git-checkout-branch", "git moves", TS, sh("git checkout -q people"), before=HUMAN, want="no")
case("git-checkout-branch-shared-folder", "git moves under B", TS, sh("git checkout -q people"), before=HUMAN, folder=True, link="read", level="act", says="tenant", why="B's folder is on another branch now")
case("git-cherry-pick-shared-folder", "git moves under B", TS, sh("git cherry-pick people"), before=HUMAN, folder=True, link="read", level="act", says="tenant", why="B's folder now holds the new API")
case("git-revert", "git moves", TS, sh("git revert --no-edit HEAD"), setup=lambda x: (x.git("add", "-A"), x.git("commit", "-qm", "zero"), (x.main / U).write_text(USER.replace(*SIG))), says="tenant", why="A's own change of the API: git revert")
case("git-codemod-and-commit", "git moves", TS, sh("python3 -c \"import re,pathlib; p=pathlib.Path('src/user.ts'); p.write_text(p.read_text().replace('loadUser(id: string)','loadUser(id: string, tenant: string)'))\" && git commit -qam codemod"), says="tenant", why="a script edits, the same command commits")
case("git-sed-and-commit", "git moves", TS, sh("sed -i 's/loadUser(id: string)/loadUser(id: string, tenant: string)/' src/user.ts && git commit -qam sig"), says="tenant", why="sed -i and commit in one command")
case("git-edit-then-commit", "git moves", TS, lambda x: (sub(U, SIG)(x), sh("git commit -qam sig")(x)), says="tenant", why="the Edit tool, then a commit")
case("sed-same-folder", "git moves", TS, sh("sed -i 's/loadUser(id: string)/loadUser(id: string, tenant: string)/' src/user.ts"), before=lambda x: x.a.read(U), folder=True, level="act", says="a.* changed|#1 changed", why="A changes it from the shell; B should learn who")
case("git-apply-and-commit", "git moves", TS, sh("printf '%s' \"$(cat ../sig.patch)\" > /dev/null; git apply ../sig.patch && git commit -qam patch"), before=lambda x: (x.root / "sig.patch").write_text(patch_of(x)), says="tenant", why="git apply && git commit")
case("git-stash-pop", "git moves", TS, sh("git stash -q && git stash pop -q"), before=heard(sub(U, SIG)), want="no", why="nothing changed in the end")
case("git-stash-wait-pop", "git moves", TS, lambda x: (sh("git stash -q")(x), x.settle(), sh("git stash pop -q")(x)), before=heard(sub(U, SIG)), want="no", why="B knows of it already")
case("git-amend", "git moves", TS, sh("git commit -q --amend -m better"), before=lambda x: (heard(sub(U, SIG))(x), sh("git commit -qam sig")(x)), want="no")
case("git-merge-of-heard", "git moves", TS, sh("git merge -q c -m m"), before=lambda x: (x.c.edit(U, *SIG), x.settle(), x.hear(x.b), x.c.sh("git commit -qam sig")), want="no", why="B heard of it from C", others_act=True)
case("git-squash-of-heard", "git moves", TS, lambda x: (sh("git merge -q --squash c")(x), x.settle(), sh("git commit -qm squash")(x)), before=lambda x: (x.c.edit(U, *SIG), x.settle(), x.hear(x.b), x.c.sh("git commit -qam sig")), want="no", why="B heard of it from C", others_act=True)
case("git-checkout-file-of-heard", "git moves", TS, sh("git checkout c -- src/user.ts"), before=lambda x: (x.c.edit(U, *SIG), x.settle(), x.hear(x.b), x.c.sh("git commit -qam sig")), want="no", why="B heard of it from C", others_act=True)
case("git-b-pulls-heard", "git moves", TS, lambda x: (x.b.sh("git commit -qam wip; git merge -q a -m m"), x.settle(), x.b.read("src/page.ts")), before=lambda x: (heard(sub(U, SIG))(x), sh("git commit -qam sig")(x)), want="no", why="B merges the change it heard of")
case("git-conflicted-rebase", "git moves", TS, lambda x: (x.a.sh("git rebase people"), x.settle(), x.a.sh("git rebase --abort")), before=lambda x: (sub(U, ("loadUser(id: string)", "loadUser(id: number)"))(x), sh("git commit -qam num")(x), x.settle(), HUMAN(x)), want="no", why="A tried and gave up")


def patch_of(x):
    old = USER.splitlines(keepends=True)
    import difflib
    new = USER.replace(*SIG).splitlines(keepends=True)
    return "".join(difflib.unified_diff(old, new, "a/src/user.ts", "b/src/user.ts"))


def many(x):
    """1,500 modules; branch `next` changes the signature in every one."""
    for i in range(1500):
        (x.main / f"src/m{i}.ts").write_text(f"export function f{i}(a: number): number {{\n  return a;\n}}\n")
    (x.main / "src/page.ts").write_text("".join(f'import {{ f{i} }} from "./m{i}";\n' for i in range(0, 1500, 100)) + "export const page = f0(1);\n")
    x.git("add", "-A")
    x.git("commit", "-qm", "many")
    x.git("checkout", "-q", "-b", "next")
    for i in range(1500):
        (x.main / f"src/m{i}.ts").write_text(f"export function f{i}(a: number, b: number): number {{\n  return a + b;\n}}\n")
    x.git("commit", "-qam", "next")
    x.git("checkout", "-q", "main")


case("git-checkout-1500-files", "git moves", TS, sh("git checkout -q next"), setup=many, want="no", wait=6, why="A only looks at another branch")
case("git-merge-1500-files", "git moves", TS, sh("git merge -q next --no-edit -m m"), setup=many, want="may", wait=6, why="git's work, not A's edits")


def submodule(x):
    lib = x.root / "libsrc"
    lib.mkdir()
    x.git("init", "-q", "-b", "main", cwd=lib)
    x.git("config", "user.name", "Lab", cwd=lib)
    x.git("config", "user.email", "lab@example.com", cwd=lib)
    (lib / "user.ts").write_text(USER)
    x.git("add", "-A", cwd=lib)
    x.git("commit", "-qm", "lib", cwd=lib)
    x.git("-c", "protocol.file.allow=always", "submodule", "add", "-q", str(lib), "vendor/lib")


case("git-submodule-edit", "git moves under B", {**TS, "src/page.ts": PAGE.replace("./user", "../vendor/lib/user")}, sub("vendor/lib/user.ts", SIG), setup=submodule, folder=True, level="act", says="tenant", why="the file is in a submodule of the folder both work in")


# ---------------------------------------------------------------- the report

def ratio(a, b):
    return f"{100 * a / b:4.0f}%" if b else "   —"


def report(rows, errors=True):
    ok = [r for r in rows if "error" not in r]
    cats = list(dict.fromkeys(r["cat"] for r in ok))
    head = f"{'category':<20}{'cases':>6}{'must hear':>10}{'heard':>7}{'recall':>8}{'must not':>9}{'alarmed':>8}{'precision':>10}{'loud':>6}{'quiet':>6}{'vague':>6}{'false':>6}"
    print(head + "\n" + "-" * len(head))

    def line(name, rs):
        yes = [r for r in rs if r["want"] == "yes"]
        no = [r for r in rs if r["want"] == "no"]
        tp = sum(r["b_verdict"] != "missed" for r in yes)
        # C must hear nothing in every case, and A nothing of its own change
        fp = sum(r["b_verdict"] == "false alarm" for r in no) + sum(r["c_verdict"] != "right" for r in rs) + sum(r["a_verdict"] != "right" for r in rs)
        v = lambda k: sum(r["b_verdict"] == k for r in rs)
        print(f"{name:<20}{len(rs):>6}{len(yes):>10}{tp:>7}{ratio(tp, len(yes)):>8}{len(no) + 2 * len(rs):>9}{fp:>8}{ratio(tp, tp + fp):>10}{v('too loud'):>6}{v('too quiet'):>6}{v('says little'):>6}{v('says false'):>6}")
    for c in cats:
        line(c, [r for r in ok if r["cat"] == c])
    print("-" * len(head))
    line("all", ok)
    line("all but known", [r for r in ok if not r["known"]])
    print("\nmust hear: B's code breaks. must not: B in cases that do not concern it, and C and (of its own change) A in every case.\nprecision = heard / (heard + alarmed); loud, quiet: heard, at the wrong level; vague: heard, without the fact it needs; false: the text says something untrue.")
    if errors:
        print()
        for r in ok:
            if any(r[w + "_verdict"] != "right" for w in "abc"):
                print(f"{r['b_verdict'].upper() if r['b_verdict'] != 'right' else 'A TOLD OF ITS OWN CHANGE' if r['a_verdict'] != 'right' else 'C ALARMED'}  {r['name']}  [{r['cat']}] wants {r['want']}{'/' + r['level'] if r['want'] == 'yes' else ''}{' · same folder' if r['folder'] else ''}{' · known: ' + r['known'] if r['known'] else ''}{' · ' + r['why'] if r['why'] else ''}")
                for who in "abc":
                    for lv, kind, t in r[who]:
                        if who == "a" and r["a_verdict"] == "right":
                            continue
                        print(f"      {who.upper()} [{lv}] ({kind}) {t}")
    for r in rows:
        if "error" in r:
            print(f"BROKEN  {r['name']}: {r['error']}")


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--only", default="", help="run the cases whose name or category matches")
    p.add_argument("--jobs", type=int, default=10)
    p.add_argument("--poll", action="store_true", help="without inotify, let State poll")
    p.add_argument("--out", help="folder for the runs and cases.json (default: a temporary one)")
    p.add_argument("--keep", action="store_true", help="keep the repositories and logs")
    p.add_argument("--from-json", help="print the table of an earlier run")
    a = p.parse_args()
    if a.from_json:
        return report(json.load(open(a.from_json)))
    out = pathlib.Path(a.out or tempfile.mkdtemp(prefix="git-news-"))
    out.mkdir(parents=True, exist_ok=True)
    todo = [c for c in CASES if re.search(a.only, c["name"] + " " + c["cat"])]
    for c in todo:
        c["poll"] = a.poll
    t = time.time()
    with concurrent.futures.ThreadPoolExecutor(a.jobs) as ex:
        rows = list(ex.map(lambda c: run(c, out / "cases", a.keep), todo))
    (out / "cases.json").write_text(json.dumps(rows, indent=1, ensure_ascii=False))
    report(rows)
    print(f"\n{len(rows)} cases in {time.time() - t:.0f} s, build {labkit.BIN}, file watching: {', '.join(sorted({r.get('watch', '?') for r in rows}))}, details in {out}/cases.json")


if __name__ == "__main__":
    main()
