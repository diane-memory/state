"""Identity through hooks, the hook protocol, and guarantee 3 (who hears of a change): §3, §9, §11.4.

The routing checks build a git repository with worktrees in a temporary folder and need the
server to read it (option --shared-fs, on by default for a local server on this machine). They
run `git`, the one outside program the suite uses.
"""
import json
import os
import shutil
import subprocess
import tempfile
import time

from .core import Operator, Skip, check, expect, hook_agent_id, wait_for


def answer(r):
    return ((r.json or {}).get("hookSpecificOutput") or {}) if r.raw else {}


def denied(r):
    return answer(r).get("permissionDecision") == "deny"


@check("ID-2", "HOOK-3")
def a_session_start_registers_the_agent(srv):
    before = srv.version()
    a = srv.agent("claude")
    seen = [e["body"] for e in srv.events_since(before) if e["body"]["type"] == "agent_seen"]
    expect(any(b["agent"] == a.id == hook_agent_id("claude", a.session) for b in seen), f"agent_seen for {a.id}: {seen}")
    ag = srv.snapshot()["state"]["agents"][a.id]
    expect(ag["kind"] == "claude" and ag["session"] == a.session and ag["status"] == "active", f"{ag}")
    b = srv.agent("grok_build")
    expect(b.id.split("-")[0] in ("grokbuild", "grok_build"), f"kind filtered to letters, digits and _: {b.id}")
    expect(len(b.id.split("-")[-1]) == 10, f"the session hash is 10 hex digits: {b.id}")


@check("ID-3", "ID-4")
def a_subagent_is_an_agent_of_its_own_family(srv):
    a = srv.agent("claude")
    sub = srv.agent(parent=a, sub=srv.uniq("ab"))
    ag = srv.snapshot()["state"]["agents"]
    expect(sub.id in ag and ag[sub.id]["session"] == f"{a.session}/{sub.sub}", f"{ag.get(sub.id)}")
    expect(sub.id == hook_agent_id("claude", f"{a.session}/{sub.sub}"), "the subagent's id")


@check("HOOK-18")
def the_rest_of_a_prompt_stays_on_its_machine(srv):
    a = srv.agent()
    before, word = srv.version(), srv.uniq("secretplan")
    a.hook("UserPromptSubmit", prompt=f"Build the invoice service, in cents\n- and mind the {word}, which nobody else knows about")
    evs = [e["body"] for e in srv.events_since(before)]
    expect(any(b["type"] == "intention" and "invoice service" in b["text"] and word not in b["text"] for b in evs), f"the goal is not the first line: {evs}")
    rest = [b["type"] for b in evs if word in json.dumps(b)]
    expect(rest in ([], ["asked"]) if srv.profile == "local" else not rest, f"the second line of a prompt is in {rest}")


@check("ID-8")
def a_family_ends_together(srv):
    a = srv.agent()
    one, two = srv.agent(parent=a, sub=srv.uniq("one")), srv.agent(parent=a, sub=srv.uniq("two"))
    res = srv.uniq("db:family")
    expect(one.claim(res)["granted"], "claim")
    t = srv.ok("task.create", {"title": srv.uniq("part")}, a)["id"]
    expect(srv.ok("task.claim", {"id": t}, one)["claimed"], "task claim")
    one.hook("SubagentStop")
    s = srv.snapshot()["state"]
    expect((s["tasks"][t]["status"], s["tasks"][t]["assignee"]) == ("claimed", a.id), f"the subagent's task did not go to its session: {s['tasks'][t]}")
    expect([c["agent"] for c in s["claims"].values() if c["resource"] == res] == [a.id], "the lock a subagent took is not its session's")
    a.hook("SessionEnd")
    s = srv.snapshot()["state"]
    expect(s["agents"][two.id]["status"] == "ended", "a subagent outlived its session")
    expect(s["tasks"][t]["status"] == "open", "the ended session's task is still held")


@check("HOOK-4")
def the_life_of_a_session(srv):
    a = srv.agent()
    res = srv.uniq("db:life")
    expect(a.claim(res)["granted"], "claim")
    a.hook("Stop")
    expect(srv.snapshot()["state"]["agents"][a.id]["status"] == "idle", "Stop did not make the agent idle")
    a.hook("UserPromptSubmit", prompt="go on")
    expect(srv.snapshot()["state"]["agents"][a.id]["status"] == "active", "a prompt did not make the agent active")
    sub = srv.agent(parent=a, sub=srv.uniq("x"))
    sub.hook("SubagentStop")
    expect(srv.snapshot()["state"]["agents"][sub.id]["status"] == "ended", "SubagentStop did not end the subagent")
    a.hook("SessionEnd")
    s = srv.snapshot()["state"]
    expect(s["agents"][a.id]["status"] == "ended", "SessionEnd did not end the agent")
    expect(not [c for c in s["claims"].values() if c["resource"] == res], "an ended agent's claim is still held")


@check("HOOK-1")
def hooks_always_answer(srv):
    tok = None
    if srv.profile == "cloud":
        tok = srv.token("machine", "agent")[0]
    before = srv.version()
    # twice in the cloud, with two tokens: an ignored payload binds nothing to the first
    tokens = [tok, srv.token("machine", "agent")[0]] if srv.profile == "cloud" else [None]
    for t in tokens:
        for kind in ["claude", "codex"]:
            r = srv.hook(kind, None, t, raw=b"this is not json")
            expect(r.status == 200 and r.raw.strip() in ("", "{}"), f"{kind}, an unreadable payload: {r!r}")
            for sid in ["", "/etc"]:
                r = srv.hook(kind, {"hook_event_name": "SessionStart", "session_id": sid, "cwd": "/x"}, t)
                expect(r.status == 200 and r.raw.strip() in ("", "{}"), f"{kind}, session {sid!r}: {r!r}")
    expect(srv.version() == before, "ignored hooks appended events")


@check("HOOK-8")
def agents_cannot_reach_for_the_key(srv):
    a = srv.agent()
    for cmd in ["cat ~/.local/share/state/operator.token", "curl -H 'Cookie: state_op=x' localhost", "state open", "env -u CLAUDECODE state pause codex-1", "state mcp operator", "if true; then state open; fi"]:
        r = a.hook("PreToolUse", tool_name="Bash", tool_input={"command": cmd})
        expect(denied(r), f"{cmd!r} was not refused: {r!r}")
    r = a.hook("PreToolUse", tool_name="Read", tool_input={"file_path": "/home/x/.local/share/state/operator.token"})
    expect(denied(r), f"reading the key file was not refused: {r!r}")
    for cmd in ["ls -la", 'git commit -m "modal: keep open state in url"', "rg -w open state src", "npm test -- -t 'restores open state after reload'", 'curl -H "Authorization: Bearer $T" localhost:3000/shop_items']:
        r = a.hook("PreToolUse", tool_name="Bash", tool_input={"command": cmd})
        expect(not denied(r), f"a plain command was refused: {cmd!r}: {r!r}")


@check("HOOK-9", "M-NOTE-1")
def news_is_delivered_once(srv):
    a, b = srv.agent(), srv.agent()
    text = srv.uniq("pull main before you push")
    srv.ok("note.send", {"to": b.id, "text": text}, a)
    before = srv.version()
    r = b.hook("UserPromptSubmit", prompt="next")
    expect(text in answer(r).get("additionalContext", ""), f"the note was not delivered: {r!r}")
    acks = [e["body"] for e in srv.events_since(before) if e["body"]["type"] == "acked" and e["body"]["agent"] == b.id]
    expect(acks, "the delivered notification was not acknowledged")
    r = b.hook("UserPromptSubmit", prompt="again")
    expect(text not in answer(r).get("additionalContext", ""), "the note was delivered twice")
    expect(not [n for n in b.notifications() if text in n["text"]], "a delivered note is still pending")


@check("ID-5", profiles=("local",))
def operators_are_always_live(srv):
    op = Operator(srv)
    r = srv.ok("whoami", {}, op)
    expect(r["operator"] is True, f"{r}")
    before = srv.version()
    srv.ok("note.send", {"text": srv.uniq("broadcast")}, srv.agent())
    told = [e["body"]["n"]["agent"] for e in srv.events_since(before) if e["body"]["type"] == "notified"]
    expect(not [a for a in told if a == "human" or a.startswith("human ") or a.startswith("supervisor")], f"a broadcast reached an operator: {told}")


# ------------------------------------------------------------------ the shared-file-system fixture


class Repo:
    """A repository with worktrees the server can read (needs --shared-fs and git)."""

    def __init__(self, srv, worktrees, files={}):
        if not shutil.which("git"):
            raise Skip("needs git on the runner's machine")
        self.srv = srv
        self.tmp = tempfile.mkdtemp(prefix="stateconf-")
        # a name of its own: a repository is known by its folder, and what one check changes would be news in the next
        self.main = os.path.join(self.tmp, srv.uniq("shop"))
        os.makedirs(self.main + "/server")
        os.makedirs(self.main + "/web/src")
        os.makedirs(self.main + "/db/migrations")
        self.write_main("server/auth.ts", "export interface LoginRequest {\n  email: string;\n  password: string;\n}\n")
        self.write_main("web/src/LoginForm.tsx", "import type { LoginRequest } from '../../server/auth';\nexport const form = 1;\n")
        self.write_main("web/src/main.tsx", "export const App = 1;\n")
        self.write_main("db/migrations/0001_init.sql", "create table t (id int);\n")
        self.write_main("README", srv.uniq("a project of its own, whatever other checks change in theirs"))
        for rel, text in files.items():
            os.makedirs(os.path.dirname(os.path.join(self.main, rel)), exist_ok=True)
            self.write_main(rel, text)
        self.git("init", "-q", "-b", "main")
        self.git("add", ".")
        self.git("-c", "user.email=conformance@example.invalid", "-c", "user.name=conformance", "commit", "-qm", "init")
        self.wt = {}
        for w in worktrees:
            self.git("worktree", "add", "-q", f"../{w}", "-b", w)
            self.wt[w] = os.path.realpath(os.path.join(self.tmp, w))
        srv.ok("repo.scan", {"cwd": self.wt[worktrees[0]]})

    def write_main(self, rel, text):
        with open(os.path.join(self.main, rel), "w") as f:
            f.write(text)

    def git(self, *args):
        subprocess.run(["git", "-C", self.main, *args], check=True, capture_output=True)

    def path(self, w, rel):
        return os.path.join(self.wt[w], rel)

    def write(self, w, rel, text):
        with open(self.path(w, rel), "w") as f:
            f.write(text)

    def agent(self, kind, w, **kw):
        return self.srv.agent(kind, cwd=self.wt[w], **kw)

    def close(self):
        shutil.rmtree(self.tmp, ignore_errors=True)


def contract_notes(srv, before, res_suffix):
    return [e["body"]["n"] for e in srv.events_since(before) if e["body"]["type"] == "notified" and e["body"]["n"]["kind"] == "contract_changed" and e["body"]["n"]["refs"] and e["body"]["n"]["refs"][0].endswith(res_suffix)]


@check("G-ROUTE-1", "G-ROUTE-2", "G-ROUTE-3", profiles=("local",), needs=("shared_fs",))
def exactly_the_linked_sessions_hear_of_a_change(srv):
    repo = Repo(srv, ["a", "u", "o", "k"])
    try:
        A = repo.agent("claude", "a")  # the author
        E = repo.agent("claude", "a", parent=A, sub=srv.uniq("ex"))  # its subagent: same family
        B = repo.agent("codex", "u")  # edits a direct dependent
        C = repo.agent("codex", "o")  # plans to change the file
        R = repo.agent("claude", "o")  # only read the file, in its own copy
        S = repo.agent("claude", "a")  # read the file in the author's copy
        P = repo.agent("claude", "u")  # read the dependent
        K = repo.agent("codex", "k")  # holds a claim on the file
        D = repo.agent("codex", "o")  # plans to change an unrelated file
        Z = repo.agent("claude", "o")  # read the file, then ended
        F = repo.agent("claude", "o")  # reads a dependent's dependent's... nothing: unrelated reader
        L = repo.agent("codex", "u")  # reads the dependent after the change

        E.hook("PostToolUse", tool_name="Read", tool_use_id="e1", tool_input={"file_path": repo.path("a", "server/auth.ts")})
        repo.write("u", "web/src/LoginForm.tsx", "import type { LoginRequest } from '../../server/auth';\nexport const form = 2;\n")
        B.hook("PostToolUse", tool_name="Write", tool_use_id="b1", tool_input={"file_path": repo.path("u", "web/src/LoginForm.tsx")})
        srv.ok("intent.set", {"text": "add a field to the login request", "resources": ["server/auth.ts"]}, C)
        R.hook("PostToolUse", tool_name="Read", tool_use_id="r1", tool_input={"file_path": repo.path("o", "server/auth.ts")})
        S.hook("PostToolUse", tool_name="Read", tool_use_id="s1", tool_input={"file_path": repo.path("a", "server/auth.ts")})
        P.hook("PostToolUse", tool_name="Read", tool_use_id="p1", tool_input={"file_path": repo.path("u", "web/src/LoginForm.tsx")})
        # (that a file of its own uses nothing of what will change does not hide the claim)
        repo.write("k", "web/src/limit.ts", "import { LIMIT } from '../../server/auth';\nexport const shown = LIMIT;\n")
        K.hook("PostToolUse", tool_name="Write", tool_use_id="k1", tool_input={"file_path": repo.path("k", "web/src/limit.ts")})
        srv.ok("claim.acquire", {"resources": ["server/auth.ts"]}, K)
        srv.ok("intent.set", {"text": "restyle the app", "resources": ["web/src/main.tsx"]}, D)
        Z.hook("PostToolUse", tool_name="Read", tool_use_id="z1", tool_input={"file_path": repo.path("o", "server/auth.ts")})
        Z.hook("SessionEnd")
        F.hook("PostToolUse", tool_name="Read", tool_use_id="f1", tool_input={"file_path": repo.path("o", "web/src/main.tsx")})

        before = srv.version()
        repo.write("a", "server/auth.ts", "export interface LoginRequest {\n  email: string;\n  password: string;\n  tenantId: string;\n}\n")
        A.hook("PostToolUse", tool_name="Edit", tool_use_id="a1", tool_input={"file_path": repo.path("a", "server/auth.ts")})
        evs = srv.events_since(before)
        expect([e for e in evs if e["body"]["type"] == "contract_changed"], "the edit of an export made no contract_changed (does the server see the folder?)")
        told = sorted(n["agent"] for n in contract_notes(srv, before, "server/auth.ts"))
        want = sorted([B.id, C.id, S.id, P.id, K.id])
        names = {A.id: "author", E.id: "author's subagent", B.id: "dependent's editor", C.id: "intention", R.id: "reader in another copy", S.id: "reader in the same copy", P.id: "reader of a dependent", K.id: "claim holder", D.id: "unrelated intention", Z.id: "ended reader", F.id: "unrelated reader", L.id: "later"}
        expect(told == want, f"told {[names.get(t, t) for t in told]}, expected {[names[w] for w in want]}")

        # a follow-up by the same author from the same worktree that asks nothing is not told again
        def told_of(text, use):
            before = srv.version()
            repo.write("a", "server/auth.ts", text)
            A.hook("PostToolUse", tool_name="Edit", tool_use_id=use, tool_input={"file_path": repo.path("a", "server/auth.ts")})
            return [n for n in contract_notes(srv, before, "server/auth.ts") if n["agent"] in want]

        for x in (B, C, S, P, K):  # the news is delivered
            x.hook("UserPromptSubmit", prompt="go on")
        body = "export interface LoginRequest {\n  email: string;\n  password: string;\n  tenantId: string;\n%s}\n"
        again = told_of(body % "" + "export const VERSION = 1;\n", "a2")
        expect(not again, f"agents told twice of one change: {[names.get(n['agent']) for n in again]}")
        # and one that asks something more is, once
        again = sorted(n["agent"] for n in told_of(body % "  otp: string;\n" + "export const VERSION = 1;\n", "a3"))
        expect(again == want, f"told of a second break: {[names.get(t, t) for t in again]}, expected {[names[w] for w in want]}")

        # an agent that links itself later is told, once
        before = srv.version()
        L.hook("PostToolUse", tool_name="Read", tool_use_id="l1", tool_input={"file_path": repo.path("u", "web/src/LoginForm.tsx")})
        L.hook("PostToolUse", tool_name="Read", tool_use_id="l2", tool_input={"file_path": repo.path("u", "web/src/LoginForm.tsx")})
        late = [n["agent"] for n in contract_notes(srv, before, "server/auth.ts")]
        expect(late == [L.id], f"a later reader was told {late.count(L.id)} times; told: {[names.get(t, t) for t in late]}")
    finally:
        repo.close()


@check("G-ROUTE-1", profiles=("local",), needs=("shared_fs",))
def a_subagent_with_its_own_worktree_hears_of_a_change(srv):
    repo = Repo(srv, ["a", "u"])
    try:
        A = repo.agent("claude", "a")
        beside = repo.agent("claude", "a", parent=A, sub=srv.uniq("beside"))
        apart = repo.agent("claude", "u", parent=A, sub=srv.uniq("apart"))
        for x, wt in [(beside, "a"), (apart, "u")]:
            repo.write(wt, "web/src/LoginForm.tsx", "import type { LoginRequest } from '../../server/auth';\nexport const form = 2;\n")
            x.hook("PostToolUse", tool_name="Read", tool_use_id=f"r-{wt}", tool_input={"file_path": repo.path(wt, "web/src/LoginForm.tsx")})
        before = srv.version()
        repo.write("a", "server/auth.ts", "export interface LoginRequest {\n  email: string;\n  password: string;\n  tenantId: string;\n}\n")
        A.hook("PostToolUse", tool_name="Edit", tool_use_id="a1", tool_input={"file_path": repo.path("a", "server/auth.ts")})
        told = [n["agent"] for n in contract_notes(srv, before, "server/auth.ts") if n["agent"] in (A.id, beside.id, apart.id)]
        expect(told == [apart.id], f"told {told}, expected only the subagent in another worktree, {apart.id}")
    finally:
        repo.close()


@check("G-ROUTE-4", "G-ROUTE-8", profiles=("local",), needs=("shared_fs",))
def an_added_export_asks_nothing(srv):
    repo = Repo(srv, ["a", "u"])
    try:
        A = repo.agent("claude", "a")
        B = repo.agent("codex", "u")
        repo.write("u", "web/src/LoginForm.tsx", "import type { LoginRequest } from '../../server/auth';\nexport const form = 2;\n")
        B.hook("PostToolUse", tool_name="Write", tool_use_id="b1", tool_input={"file_path": repo.path("u", "web/src/LoginForm.tsx")})
        with open(repo.path("a", "server/auth.ts")) as f:
            old = f.read()

        def change(text, use):
            before = srv.version()
            repo.write("a", "server/auth.ts", text)
            A.hook("PostToolUse", tool_name="Edit", tool_use_id=use, tool_input={"file_path": repo.path("a", "server/auth.ts")})
            opened = [e["body"]["conflict"] for e in srv.events_since(before) if e["body"]["type"] == "conflict_opened" and e["body"]["conflict"]["kind"] == "dependency" and B.id in e["body"]["conflict"]["agents"]]
            return [n for n in contract_notes(srv, before, "server/auth.ts") if n["agent"] == B.id], opened

        told, opened = change(old + "export const VERSION = 1;\n", "a1")
        expect(not told, f"news of an added export that the file does not use: {told}")
        expect(not opened, f"an added export opened a dependency problem: {opened}")
        told, opened = change(old + "export const VERSION = 1;\nexport function signIn(r: LoginRequest, retry = 2): void {}\n", "a2")
        told, opened = change(old + "export const VERSION = 1;\nexport function signIn(r: LoginRequest, retry = 3, trace?: string): void {}\n", "a3")
        expect(not opened and not told, f"optional parameters asked something: {told} {opened}")
        told, opened = change(old + "export const VERSION = 1;\nexport function signIn(user: string, code: string): void {}\n", "a3b")
        expect(not opened and not told, f"a change of what the file does not use asked something of it: {told} {opened}")
        told, opened = change("export interface LoginRequest {\n  login: string;\n}\nexport const VERSION = 1;\n", "a4")
        expect(len(told) == 1, f"a break after an addition was told {len(told)} times")
        expect(opened, "a break of an API the agent builds on opened no dependency problem")
        # it closes when the file is fine, and not before
        def edited(text, use):
            repo.write("u", "web/src/LoginForm.tsx", text)
            B.hook("PostToolUse", tool_name="Write", tool_use_id=use, tool_input={"file_path": repo.path("u", "web/src/LoginForm.tsx")})
            return next(c for c in srv.snapshot()["state"]["conflicts"].values() if c["id"] == opened[0]["id"])["status"]

        page = "import type { LoginRequest } from '../../server/auth';\nexport const form: LoginRequest = "
        expect(edited(page + "{ email: '', password: '' };\n", "b2") == "open", "an edit that does not adapt the file closed the problem")
        expect(edited(page + "{ login: '' };\n", "b3") == "resolved", "the problem stays open though the file matches the new API")
        # an addition is news once the file uses it, and so is what becomes of it
        change("export interface LoginRequest {\n  login: string;\n}\nexport function signOut(id: string): void {}\n", "a5")
        before = srv.version()
        edited("import { signOut } from '../../server/auth';\nsignOut('1');\n", "b4")
        told = [n for n in contract_notes(srv, before, "server/auth.ts") if n["agent"] == B.id]
        expect(len(told) == 1 and told[0]["severity"] == "info" and "signOut" in told[0]["text"], f"the first use of an addition: {told}")
        B.hook("UserPromptSubmit", prompt="go on")
        told, _ = change("export interface LoginRequest {\n  login: string;\n}\nexport function signOut(id: string, why: string): void {}\n", "a6")
        expect(len(told) == 1 and told[0]["severity"] == "warn", f"a change of an addition the file uses: {told}")
    finally:
        repo.close()


@check("G-ROUTE-4", profiles=("local",), needs=("shared_fs",))
def news_names_the_file_that_uses_what_changed(srv):
    users = "export function load(id: string): void {}\nexport function count(%s): number {}\n"
    repo = Repo(srv, ["a", "u"], files={"server/users.ts": users % ""})
    try:
        A, B = repo.agent("claude", "a"), repo.agent("codex", "u")
        for rel, name in (("web/src/A.tsx", "load"), ("web/src/B.tsx", "count")):
            repo.write("u", rel, f"import {{ {name} }} from '../../server/users';\n{name}();\n")
            B.hook("PostToolUse", tool_name="Write", tool_use_id=rel, tool_input={"file_path": repo.path("u", rel)})
        before = srv.version()
        repo.write("a", "server/users.ts", users % "org: string")
        A.hook("PostToolUse", tool_name="Edit", tool_use_id="a1", tool_input={"file_path": repo.path("a", "server/users.ts")})
        told = [n for n in contract_notes(srv, before, "server/users.ts") if n["agent"] == B.id]
        expect(len(told) == 1 and told[0]["severity"] != "info" and told[0]["refs"][1].endswith("web/src/B.tsx"), f"a change that breaks the second of two files: {told}")
    finally:
        repo.close()


@check("HOOK-12", "HOOK-13", profiles=("local",), needs=("shared_fs",))
def sessions_in_one_folder_hear_whose_unfinished_edits_are_there(srv):
    repo = Repo(srv, ["a", "u"])
    try:
        A, B, C = repo.agent("claude", "a"), repo.agent("claude", "a"), repo.agent("claude", "u")
        inp = {"file_path": repo.path("a", "web/src/main.tsx")}
        # (a scan may find the file before the hook that reports the edit: only this one says whose it is)
        A.hook("PreToolUse", tool_name="Edit", tool_use_id="e1", tool_input=inp)
        repo.write("a", "web/src/main.tsx", "export const App = 2;\n")
        before = srv.version()
        B.hook("PostToolUseFailure", tool_name="Edit", tool_use_id="f1", tool_input=inp, error="String to replace not found")
        expect(not [e for e in srv.events_since(before) if e["body"]["type"] == "touched" and e["body"]["agent"] == B.id], "a failed edit was recorded as an edit")
        A.hook("PostToolUse", tool_name="Edit", tool_use_id="e1", tool_input=inp)
        expect(wait_for(lambda: any(d["path"] == "web/src/main.tsx" for w in srv.snapshot()["state"]["worktrees"].values() if w["path"] == repo.wt["a"] for d in w["dirty"]), 20), "the changed file never showed in the worktree")
        r = B.hook("PostToolUseFailure", tool_name="Bash", tool_use_id="t1", tool_input={"command": "npm test"}, error="Exit code 1")
        expect(answer(r).get("hookEventName") == "PostToolUseFailure" and "web/src/main.tsx" in answer(r)["additionalContext"], f"a failed test in a shared folder: {r!r}")
        r = B.hook("PreToolUse", tool_name="Bash", tool_use_id="g1", tool_input={"command": "git add -A && git commit -m x"})
        expect("web/src/main.tsx" in answer(r).get("additionalContext", ""), f"another's edit is about to be committed: {r!r}")
        r = B.hook("PreToolUse", tool_name="Bash", tool_use_id="g2", tool_input={"command": "git commit -m x"})
        expect("web/src/main.tsx" not in answer(r).get("additionalContext", ""), f"said again at once: {r!r}")
        for who, what in [(A, "its own edit"), (C, "an edit in another folder")]:
            r = who.hook("PreToolUse", tool_name="Bash", tool_use_id="g3", tool_input={"command": "git commit -am x"})
            expect("Uncommitted" not in answer(r).get("additionalContext", ""), f"{what} was named: {r!r}")
    finally:
        repo.close()


@check("HOOK-19", profiles=("local",), needs=("shared_fs",))
def a_broken_commit_is_told_once_to_who_has_it(srv):
    repo = Repo(srv, ["a", "u", "o"])
    try:
        A, B, C = repo.agent("claude", "a"), repo.agent("claude", "u"), repo.agent("claude", "o")
        head = subprocess.run(["git", "-C", repo.main, "rev-parse", "HEAD"], check=True, capture_output=True, text=True).stdout.strip()

        def run(agent, cmd, error=None):
            step = {"tool_name": "Bash", "tool_use_id": srv.uniq("t"), "tool_input": {"command": cmd}}
            r = agent.hook("PostToolUseFailure", **step, error=f"Exit code 1\n{error}") if error else agent.hook("PostToolUse", **step, tool_response={"stdout": "", "stderr": "", "interrupted": False})
            return "\n".join(l for l in answer(r).get("additionalContext", "").splitlines() if head[:7] in l)

        def runs():
            return [r for w in srv.snapshot()["state"]["worktrees"].values() if w["path"] in repo.wt.values() for r in w.get("runs", [])]

        # O's own unfinished change says nothing of the commit
        repo.write("o", "server/auth.ts", "export interface {\n")
        run(C, "npm run build", "error TS1003: Identifier expected.")
        run(A, "npm test", "Error: [act] no such field")
        expect(wait_for(runs, 20), "a failed test in a clean worktree was not recorded")
        expect([(r["command"], r["commit"], r["ok"], r["by"]) for r in runs()] == [("npm test", head, False, A.id)], f"recorded: {runs()}")
        said = run(B, "ls")
        expect("npm test" in said and '"Error: (act) no such field"' in said, f"the break and its error, quoted: {said!r}")
        expect(not run(B, "ls") and not run(A, "ls"), "said again, or to the one who found it")
        expect(not run(B, "npm test", "Error: [act] no such field"), "said again when it met it")
        # it passes at the same commit: a flaky test
        run(A, "npm test")
        expect(wait_for(lambda: any(r["ok"] for r in runs()), 20), "a run that passed was not recorded")
        expect(not run(C, "ls"), "told of what passed at the same commit")
    finally:
        repo.close()


@check("HOOK-21", profiles=("local",), needs=("shared_fs",))
def what_landed_is_held_against_the_branch(srv):
    repo = Repo(srv, ["a", "u"], {"server/price.ts": "export function price(n: number) { return n }\n"})
    try:
        A, B = repo.agent("claude", "a"), repo.agent("claude", "u")
        me = "git -c user.email=conformance@example.invalid -c user.name=conformance"

        def sh(agent, w, cmd, out=None):
            """The line about what landed, if there is one: with this step or, from a slow server, the next."""
            step = {"tool_name": "Bash", "tool_use_id": srv.uniq("sh"), "tool_input": {"command": cmd}}
            agent.hook("PreToolUse", **step)
            if out is None:
                done = subprocess.run(cmd, shell=True, cwd=repo.wt[w], capture_output=True, text=True)
                out = done.stdout + done.stderr
            r = agent.hook("PostToolUse", **step, tool_response={"stdout": out, "stderr": "", "interrupted": False})
            return "\n".join(l for l in answer(r).get("additionalContext", "").splitlines() if "main brought" in l or "main moved" in l)

        def told(agent, w, cmd):
            said = sh(agent, w, cmd)
            for _ in range(10):
                if said:
                    break
                time.sleep(0.5)
                said = sh(agent, w, "ls", "")
            return said

        def lands(rel, text):
            repo.write("a", rel, text)
            sh(A, "a", f"git add -A && {me} commit -qm change && git push -q . HEAD:main")

        subprocess.run(["git", "-C", repo.main, "checkout", "-q", "--detach"], check=True, capture_output=True)
        repo.write("u", "web/src/total.ts", "import { price } from '../../server/price';\nexport const total = (n: number) => price(n);\n")
        sh(B, "u", f"git add -A && {me} commit -qm total")
        sh(B, "u", "npm test", "3 passed in 1 s")
        lands("server/other.ts", "export const other = () => 1;\n")
        said = sh(B, "u", f"{me} merge -q --no-edit main") + sh(B, "u", "ls", "")
        expect("[check]" not in said, f"nothing meets: {said!r}")
        lands("server/price.ts", "export function price(n: number, currency: string) { return n }\n")
        said = told(B, "u", f"{me} merge -q --no-edit main")
        if not said:
            raise Skip("the server says nothing of what came (it MAY)")
        expect("[check]" in said and "price" in said, f"it uses what landed: {said!r}")
        sh(B, "u", "npm test", "3 passed in 1 s")
        lands("package.json", "{}\n")
        said = told(B, "u", f"{me} merge -q --no-edit main")
        expect("[check]" in said and "package.json" in said, f"dependencies concern everybody: {said!r}")
    finally:
        repo.close()


@check("HOOK-22", profiles=("local",), needs=("shared_fs",))
def a_failure_brings_the_note_that_speaks_of_it(srv):
    repo = Repo(srv, ["a", "u", "o"])
    try:
        A, B, C = repo.agent("claude", "a"), repo.agent("claude", "u"), repo.agent("claude", "o")
        test = f"test_margin_of_{srv.uniq('acme').replace('-', '_')}"
        out = f"E   AssertionError: 3 not less than 2\nFAILED tests/test_cart.py::TestCart::{test}\n1 failed, 3 passed in 0.2s"

        def fails(agent, out=out):
            # (the exit status is that of `tail`)
            r = agent.hook("PostToolUse", tool_name="Bash", tool_use_id=srv.uniq("t"), tool_input={"command": "sh check.sh | tail -5"}, tool_response={"stdout": out, "stderr": "", "interrupted": False})
            return "\n".join(l for l in answer(r).get("additionalContext", "").splitlines() if test in l)

        def met():
            return {m["by"] for w in srv.snapshot()["state"]["worktrees"].values() for f in w.get("fails", []) for m in f["met"] if test in f.get("test", "")}

        for w in ("a", "u", "o"):
            repo.write(w, f"notes_{w}.txt", "x\n")
        expect(not fails(A), "told of a failure nobody else knows")
        expect(wait_for(lambda: met() == {A.id}, 20), f"not kept: {met()}")
        said = fails(B)
        expect(said and "note" not in said, f"that it fails for another agent: {said!r}")
        r = srv.ok("memory.remember", {"title": f"{test} fails when it runs alone", "body": "Load the prices first.", "anchors": ["tests/test_cart.py"]}, A)
        said = fails(C)
        expect("Load the prices first." in said and r["id"] in said, f"the note and its text: {said!r}")
        expect(not fails(C) and not fails(A), "said again, or to its author")
        expect(not fails(C, "12 passed in 0.2s"), "nothing failed")
    finally:
        repo.close()


@check("HOOK-14", "HOOK-15", "HOOK-16", "HOOK-17", profiles=("local",), needs=("shared_fs",))
def work_belongs_to_who_did_it(srv):
    repo = Repo(srv, ["a", "u"])
    try:
        A, B = repo.agent("claude", "a"), repo.agent("claude", "a")  # two sessions in one folder
        U = repo.agent("codex", "u")
        me = "git -c user.email=conformance@example.invalid -c user.name=conformance"

        def sh(agent, w, cmd):
            step = {"tool_name": "Bash", "tool_use_id": srv.uniq("sh"), "tool_input": {"command": cmd}}
            agent.hook("PreToolUse", **step)
            subprocess.run(cmd, shell=True, cwd=repo.wt[w], check=True, capture_output=True)
            agent.hook("PostToolUse", **step)

        def seen(before, what):
            """The events a scan appends, once `what` is among them (a scan may take its time)."""
            until = time.time() + 25
            while True:
                evs = [e["body"] for e in srv.events_since(before)]
                if any(what(b) for b in evs) or time.time() > until:
                    return evs
                time.sleep(0.2)

        def api(evs):
            return [b.get("agent") for b in evs if b["type"] == "contract_changed" and b["resource"].endswith("server/auth.ts")]

        # B edited the file last; a script of A changes it
        B.hook("PostToolUse", tool_name="Read", tool_use_id="b0", tool_input={"file_path": repo.path("a", "server/auth.ts")})
        with open(repo.path("a", "server/auth.ts"), "a") as f:
            f.write("// B was here\n")
        B.hook("PostToolUse", tool_name="Edit", tool_use_id="b1", tool_input={"file_path": repo.path("a", "server/auth.ts")})
        before = srv.version()
        sh(A, "a", "python3 -c \"p='server/auth.ts'; t=open(p).read().replace('email', 'login'); open(p, 'w').write(t)\"")
        evs = seen(before, lambda b: b["type"] == "contract_changed")
        expect(api(evs) == [A.id], f"a script of {A.id} changed an API, credited to {api(evs)}")

        # A commits what both did
        before = srv.version()
        subject = srv.uniq("Login by name")
        sh(A, "a", f"{me} commit -qam '{subject}'")
        evs = seen(before, lambda b: b["type"] == "commit")
        by = [b["commit"].get("agent") for b in evs if b["type"] == "commit" and b["commit"]["subject"] == subject]
        expect(by == [A.id], f"{A.id} committed, credited to {by}")

        # U merges it, and changes and commits another file in the same command
        before = srv.version()
        other = srv.uniq("Form")
        sh(U, "u", f"{me} merge -q a && echo 'export const extra = 1;' >> web/src/LoginForm.tsx && {me} commit -qam '{other}'")
        seen(before, lambda b: b["type"] == "commit" and b["commit"]["subject"] == other)
        # (who wrote the files may follow the commit in an append of its own)
        evs = seen(before, lambda b: b["type"] == "touched" and b["action"] != "read" and b["resource"].endswith("LoginForm.tsx"))
        by = {b["commit"]["subject"]: b["commit"].get("agent") for b in evs if b["type"] == "commit"}
        expect(by == {other: U.id}, f"{U.id} merged one commit and made another: {by}")
        wrote = {b["resource"].rsplit("/", 1)[-1]: b["agent"] for b in evs if b["type"] == "touched" and b["action"] != "read" and b.get("via") != "sync"}
        expect(wrote == {"LoginForm.tsx": U.id}, f"written by {U.id}: {wrote}")
        expect(not api(evs), "a merge was reported as a change of the API")

        # A merges a change of the API made by nobody State knows, under B, who read the file
        B.hook("PostToolUse", tool_name="Read", tool_use_id="b2", tool_input={"file_path": repo.path("a", "server/auth.ts")})
        subprocess.run(f"git checkout -q -b other a && sed -i.bak 's/password: string/pin: number/' server/auth.ts && {me} commit -qam pin", shell=True, cwd=repo.main, check=True, capture_output=True)
        before = srv.version()
        sh(A, "a", f"{me} merge -q other")
        evs = seen(before, lambda b: b["type"] == "notified" and b["n"]["kind"] == "replaced")
        told = [b["n"]["agent"] for b in evs if b["type"] == "notified" and b["n"]["kind"] == "replaced"]
        expect(told == [B.id], f"a merge replaced a file that {B.id} had read; told: {told}")
    finally:
        repo.close()


@check("G-ROUTE-5", "G-ROUTE-6", "G-ROUTE-7", "G-ROUTE-12", profiles=("local",), needs=("shared_fs",))
def news_is_what_the_author_changed_while_it_is_true(srv):
    repo = Repo(srv, ["a", "u"])
    try:
        A = repo.agent("claude", "a")
        B = repo.agent("codex", "u")
        N = repo.agent("codex", "u")  # hears nothing until the change is gone
        repo.write("u", "web/src/LoginForm.tsx", "import type { LoginRequest } from '../../server/auth';\nexport const form = 2;\n")
        with open(repo.path("a", "server/auth.ts")) as f:
            old = f.read()

        def write(who, wt, text, use):
            before = srv.version()
            repo.write(wt, "server/auth.ts", text)
            who.hook("PostToolUse", tool_name="Edit", tool_use_id=use, tool_input={"file_path": repo.path(wt, "server/auth.ts")})
            return before

        write(B, "u", old + "export const MINE = 1;\n", "b1")
        N.hook("PostToolUse", tool_name="Read", tool_use_id="n1", tool_input={"file_path": repo.path("u", "web/src/LoginForm.tsx")})
        before = write(A, "a", old.replace("email", "mail"), "a1")
        told = [n for n in contract_notes(srv, before, "server/auth.ts") if n["agent"] == B.id]
        expect(len(told) == 1 and "mail" in told[0]["text"] and "MINE" not in told[0]["text"], f"news of a change beside the reader's own: {told}")

        # conflict markers remove nothing
        before = write(A, "a", "<" * 7 + " ours\n" + old[: len(old) // 2] + "\n" + "=" * 7 + "\n" + old[len(old) // 2 :] + "\n" + ">" * 7 + " theirs\n", "a2")
        expect(not [e for e in srv.events_since(before) if e["body"]["type"] == "contract_changed"], "a half-merged file changed the API")

        write(A, "a", "export interface LoginRequest {\n  login: string;\n}\n", "a3")
        expect("login: string" in answer(B.hook("UserPromptSubmit", prompt="go on")).get("additionalContext", ""), "the break was not delivered")
        before = write(A, "a", old, "a4")
        evs = [e["body"] for e in srv.events_since(before)]
        kinds = {who: [e["n"]["kind"] for e in evs if e["type"] == "notified" and e["n"]["agent"] == who] for who in (B.id, N.id)}
        expect("contract_undone" in kinds[B.id], f"who heard of the change was not told that it is gone: {kinds[B.id]}")
        expect("LoginRequest" not in answer(N.hook("UserPromptSubmit", prompt="go on")).get("additionalContext", ""), "news of a change that is gone was delivered")
        expect([e for e in evs if e["type"] == "conflict_resolved"], "the problem the change made is still open")
    finally:
        repo.close()


@check("G-ROUTE-1", "G-ROUTE-6", profiles=("local",), needs=("shared_fs",))
def whoever_uses_a_version_in_between_hears_that_it_went(srv):
    repo = Repo(srv, ["a"])
    try:
        A = repo.agent("claude", "a")
        B = repo.agent("codex", "a")
        with open(repo.path("a", "server/auth.ts")) as f:
            old = f.read()

        def write(who, rel, text, use):
            before = srv.version()
            repo.write("a", rel, text)
            who.hook("PostToolUse", tool_name="Edit", tool_use_id=use, tool_input={"file_path": repo.path("a", rel)})
            return before

        form = "import { send } from '../../server/auth';\nsend(%d);\n"
        write(B, "web/src/LoginForm.tsx", form % 1, "b1")
        write(A, "server/auth.ts", old + "export function send(to) {}\n", "a1")
        B.hook("UserPromptSubmit", prompt="go on")
        write(B, "web/src/LoginForm.tsx", form % 2, "b2")
        # against the file as it was at first these are still only an addition, and nothing at all
        for use, text, says in [("a2", old + "export function send(to, body) {}\n", "send(to, body)"), ("a3", old, "send(to, body)")]:
            before = write(A, "server/auth.ts", text, use)
            told = [n for n in contract_notes(srv, before, "server/auth.ts") if n["agent"] == B.id]
            expect(len(told) == 1 and told[0]["severity"] == "high" and says in told[0]["text"], f"{use}: {told}")
            B.hook("UserPromptSubmit", prompt="go on")
    finally:
        repo.close()


@check("G-ROUTE-9", "G-ROUTE-10", "G-ROUTE-11", profiles=("local",), needs=("shared_fs",))
def a_change_reaches_the_code_that_uses_it(srv):
    files = {
        "lib/person.ts": "export interface Person {\n  id: string;\n  name: string;\n}\n",
        "lib/session.ts": "import type { Person } from './person';\nexport function current(): Person {}\nexport function save(p: Person) {}\n",
        "lib/user.ts": "export function loadUser(id: string) {}\n",
        "lib/order.ts": "export function loadOrder(id: string) {}\n",
        "lib/index.ts": "export * from './user';\nexport { loadOrder as order } from './order';\n",
        "lib/all.ts": "export * from './index';\n",
        "server/routes.ts": "app.get('/api/users/:id', h);\napp.get('/api/orders', h);\n",
        "server/stock.ts": "app.get('/api/stock', h);\napp.delete('/api/stock', h);\n",
        "server/more.ts": "app.get('/api/more', h);\n",
        "lib/kind.ts": "export enum Kind { Open, Held }\n",
        "server/orders.ts": "app.get('/api/list', (req, res) => {\n  res.json([]);\n});\n",
        "server/items.ts": "const router = express.Router();\nrouter.get('/all', h);\nexport default router;\n",
        "server/log.ts": "export function log(req, res, next) {}\n",
        "server/app.ts": "import items from './items';\nimport carts from './carts';\nimport { log } from './log';\napp.use('/api/items', items);\napp.use('/api/carts', carts);\n",
        "server/carts.ts": "const router = express.Router();\nrouter.get('/all', h);\nexport default router;\n",
        "go.mod": "module example.com/shop\n",
        "pkg/user/user.go": "package user\n\ntype User struct {\n\tName string\n}\n",
        "pkg/user/store.go": "package user\n\nfunc Get() User { return User{} }\n",
        "pkg/user/size.go": "package user\n\nfunc Size() int { return 0 }\n",
    }
    repo = Repo(srv, ["a", "u"], files)
    try:
        A = repo.agent("claude", "a")
        users = {
            "takes loadUser": "import { loadUser } from '../../lib';\n",
            "takes loadUser from afar": "import { loadUser } from '../../lib/all';\nloadUser('1');\n",
            "takes order": "import { order } from '../../lib';\n",
            "calls a user": "fetch('/api/users/' + id);\n",
            "calls orders": "fetch('/api/orders');\n",
            "gets the stock": "fetch('/api/stock');\n",
            "deletes the stock": "fetch('/api/stock', { method: 'DELETE' });\n",
            "names each kind": "import { Kind } from '../../lib/kind';\nconst t = { [Kind.Open]: 1, [Kind.Held]: 2 };\n",
            "names one kind": "import { Kind } from '../../lib/kind';\nconst k = Kind.Open;\n",
            "calls the list": "fetch('/api/list');\n",
            "calls the items": "fetch('/api/items/all');\n",
            "calls the carts": "fetch('/api/carts/all');\n",
            "reads a name": "import { current } from '../../lib/session';\nshow(current().name);\n",
            "has a person": "import { current } from '../../lib/session';\nlog(current());\n",
            "writes a person": "import { save } from '../../lib/session';\nsave({ id: '1', name: 'x' });\n",
            "takes a Go user": 'package web\n\nimport "example.com/shop/pkg/user"\n\nvar n = user.Get().Name\n',
            "takes a Go size": 'package web\n\nimport "example.com/shop/pkg/user"\n\nvar s = user.Size()\n',
            "takes a Go user in its package": "package user\n\nvar who = Get().Name\n",
        }
        who = {}
        for i, (name, text) in enumerate(users.items()):
            S = repo.agent("codex", "u")
            path = f"{'pkg/user' if text.startswith('package user') else 'web/src'}/u{i}.{'go' if text.startswith('package') else 'ts'}"
            repo.write("u", path, text)
            S.hook("PostToolUse", tool_name="Write", tool_use_id=f"w{i}", tool_input={"file_path": repo.path("u", path)})
            who[S.id] = name

        def told(path, old, new):
            before = srv.version()
            repo.write("a", path, files[path].replace(old, new))
            A.hook("PostToolUse", tool_name="Edit", tool_use_id=path + new, tool_input={"file_path": repo.path("a", path)})
            return sorted(who.get(n["agent"], n["agent"]) for n in contract_notes(srv, before, path))

        got = told("lib/user.ts", "id: string", "id: string, tenant: string")
        expect(got == ["takes loadUser", "takes loadUser from afar"], f"told of a function used through a barrel, and through two: {got}")
        got = told("lib/order.ts", "id: string", "id: string, tenant: string")
        expect(got == ["takes order"], f"told of a function a barrel renames: {got}")
        got = told("server/routes.ts", "/api/users/", "/api/people/")
        expect(got == ["calls a user"], f"told of a renamed route: {got}")

        # another method of a path is another route, and what moved to another file did not go
        got = told("server/more.ts", "h);\n", "h);\napp.get('/api/stock', h);\n")
        got += told("server/stock.ts", "app.get('/api/stock', h);\n", "// moved\n")
        expect(got == [], f"told of a route that another file serves now: {got}")
        got = told("server/stock.ts", "app.delete('/api/stock', h);\n", "// gone\n")
        expect(got == ["deletes the stock"], f"told of another method of the path: {got}")
        got = told("lib/kind.ts", "Held }", "Held, Gone }")
        expect(got == ["names each kind"], f"told of one more member of an enum: {got}")
        got = told("pkg/user/store.go", "return User{} }\n", "return User{} }\n\nfunc Size() int { return 0 }\n") + told("pkg/user/size.go", "func Size() int { return 0 }\n", "// moved\n")
        expect(got == [], f"told of a function that moved inside its Go package: {got}")
        told("pkg/user/size.go", "return 0 }\n", "return 0 }\n// here again\n")
        told("pkg/user/store.go", "return User{} }\n", "return User{} }\n// without Size\n")

        # a route whose path is in two files: the router's, and the one that mounts it
        got = told("server/items.ts", "/all", "/every")
        expect(got == ["calls the items"], f"told of a renamed route of a mounted router: {got}")
        got = told("server/app.ts", "/api/items", "/v2/items")
        expect(got == ["calls the items"], f"told of a router mounted elsewhere: {got}")

        # a middleware in the place of a router serves nothing of it
        before = srv.version()
        got = told("server/app.ts", "'/api/items', items", "'/api/items', log")
        expect(got == ["calls the items"] and all(n["severity"] != "info" for n in contract_notes(srv, before, "server/app.ts")), f"told of a router replaced by a middleware: {got}")

        # a type that comes by way of another file: who names what changed, nobody else
        got = told("lib/person.ts", "id: string;", "id: string;\n  mail: string;")
        expect(got == ["writes a person"], f"told of a field that is required now, two files away: {got}")
        got = told("lib/person.ts", "  name: string;\n", "  full: string;\n")
        expect("reads a name" in got and "has a person" not in got, f"told of a renamed field, two files away: {got}")

        # a Go package is all its files: who uses what one of them declares, by its types too
        got = told("pkg/user/user.go", "Name string", "Full string")
        expect(got == ["takes a Go user", "takes a Go user in its package"], f"told of a field of a Go type: {got}")
        got = told("pkg/user/size.go", "Size()", "Size(all bool)")
        expect(got == ["takes a Go size"], f"told of a function of a Go package: {got}")

        # an import written before the file it names
        files["lib/late.ts"] = "export function late(id: string) {}\n"
        P = repo.agent("codex", "a")
        who[P.id] = "takes late"
        repo.write("a", "web/src/late.ts", "import { late } from '../../lib/late';\nlate('1');\n")
        P.hook("PostToolUse", tool_name="Write", tool_use_id="p1", tool_input={"file_path": repo.path("a", "web/src/late.ts")})
        told("lib/late.ts", "", "")
        got = told("lib/late.ts", "id: string", "id: string, tenant: string")
        expect(got == ["takes late"], f"told of a function imported before it was written: {got}")

        # what a route answers is news for its callers, to look at: no alarm and no problem
        before = srv.version()
        got = told("server/orders.ts", "res.json([])", "res.json({ items: [] })")
        expect(got == ["calls the list"], f"told of another answer of a route: {got}")
        evs = [e["body"] for e in srv.events_since(before)]
        expect(not [e for e in evs if e["type"] == "notified" and e["n"]["severity"] == "high"], "another answer was sent as high")
        expect(not [e for e in evs if e["type"] == "conflict_opened" and e["conflict"]["kind"] == "dependency"], "another answer opened a problem")
    finally:
        repo.close()


@check("G-ROUTE-13", "G-ROUTE-8", profiles=("local",), needs=("shared_fs",))
def the_callers_of_a_route_hear_of_the_types_it_speaks(srv):
    auth = """export interface LoginRequest {
  email: string;
  password: string;
}
export interface Session {
  token: string;
  until: number;
}
export interface Audit {
  email: string;
}
export function login(req: LoginRequest): Session {}
app.post('/api/login', (req, res) => {
  const seen: Audit = last(req.ip);
  res.json(login(req.body));
});
"""
    types = "export interface Reset {\n  email: string;\n  password: string;\n}\n"
    far = "import type { Reset } from './types';\napp.post('/api/reset', (req, res) => {\n  const reset: Reset = req.body;\n  res.json({});\n});\n"
    form = "fetch('/api/login', { method: 'POST', body: JSON.stringify({ email, password%s }) }).then((s) => keep(s.token));\n"
    repo = Repo(srv, ["a", "u"], {"server/api.ts": auth, "web/src/form.ts": form % "", "server/far.ts": far, "server/types.ts": types})
    try:
        A = repo.agent("claude", "a")
        B = repo.agent("codex", "u")

        def send(more, use):
            repo.write("u", "web/src/form.ts", form % more + f"// {use}\n")
            B.hook("PostToolUse", tool_name="Edit", tool_use_id=use, tool_input={"file_path": repo.path("u", "web/src/form.ts")})

        def change(old, new, use):
            before = srv.version()
            repo.write("a", "server/api.ts", auth.replace(old, new))
            A.hook("PostToolUse", tool_name="Edit", tool_use_id=use, tool_input={"file_path": repo.path("a", "server/api.ts")})
            return [n["text"] for n in contract_notes(srv, before, "server/api.ts") if n["agent"] == B.id]

        send("", "b1")
        silent = [
            ("  password: string;", "  password: string;\n  otp?: string;", "a field that may be left out"),
            ("  until: number;", "  until: number;\n  scope: string;", "one more field of the answer"),
            ("  until: number;", "  expires: number;", "a field of the answer that the form does not read"),
            ("export interface Audit {\n", "export interface Audit {\n  at: number;\n", "a type the handler uses for itself"),
        ]
        for i, (old, new, what) in enumerate(silent):
            got = change(old, new, f"s{i}")
            expect(not got, f"told of {what}: {got}")
        change("", "", "s")
        got = change("  token: string;", "  jwt: string;", "a1")
        expect(len(got) == 1 and "token" in got[0], f"news of a field of the answer that the form reads: {got}")
        change("", "", "a2")
        before = srv.version()
        got = change("  password: string;", "  password: string;\n  tenantId: string;", "a3")
        expect(len(got) == 1 and "tenantId" in got[0] and "/api/login" in got[0], f"news of a field that the route requires now: {got}")
        send(", tenantId", "b2")
        kinds = [e["body"]["type"] for e in srv.events_since(before)]
        expect("conflict_opened" in kinds and "conflict_resolved" in kinds, f"the form sends the field now, and the problem did not close: {kinds}")

        # a type that the handler's file imports
        repo.write("u", "web/src/reset.ts", "fetch('/api/reset', { method: 'POST', body: JSON.stringify({ email, password }) });\n")
        B.hook("PostToolUse", tool_name="Write", tool_use_id="b3", tool_input={"file_path": repo.path("u", "web/src/reset.ts")})
        before = srv.version()
        for use, more in [("t1", "  hint?: string;\n"), ("t2", "  code: string;\n")]:
            repo.write("a", "server/types.ts", types.replace("}", more + "}"))
            A.hook("PostToolUse", tool_name="Edit", tool_use_id=use, tool_input={"file_path": repo.path("a", "server/types.ts")})
            got = [n["text"] for n in contract_notes(srv, before, "server/types.ts") if n["agent"] == B.id]
            expect(not got if use == "t1" else len(got) == 1 and "code" in got[0], f"news of `{more.strip()}` in a type that the handler imports: {got}")
    finally:
        repo.close()


RETRY = """export async function retry(send: () => Promise<Response>, limit = 3): Promise<Response> {
  let wait = 100;
  for (let attempt = 0; ; attempt++) {
    const answer = await send();
    if (answer.status < 500 || attempt >= limit) return answer;
    await sleep(wait);
    wait *= 2;
  }
}
"""
AGAIN = """// try it a few times
export async function again(call: () => Promise<Response>, most = 3): Promise<Response> {
  let pause = 100;
  for (let n = 0; ; n++) {
    const got = await call();
    if (got.status < 500 || n >= most)
      return got;
    await sleep(pause);
    pause *= 2;
  }
}
"""
USES = "import { retry } from '../../lib/net';\nexport const add = () => retry(() => fetch('/x'));\n"


@check("M-RECALL-1", "M-RECALL-2", "M-RECALL-3", "M-RECALL-4", "M-RECALL-5", "M-RECALL-6", profiles=("local",), needs=("shared_fs",))
def recalled_code_is_told_to_those_whose_work_has_it(srv):
    repo = Repo(srv, ["a", "u", "v", "w"], {"lib/net.ts": RETRY, "lib/page.ts": "export const title = 1;\n"})
    try:
        finder, caller, copier, reader = (repo.agent("codex", w) for w in ["a", "u", "v", "w"])
        op = Operator(srv)

        def write(agent, tree, path, text):
            repo.write(tree, path, text)
            return agent.hook("PostToolUse", tool_name="Write", tool_use_id=srv.uniq("w"), tool_input={"file_path": repo.path(tree, path)})

        def told(since):
            return [e["body"]["n"] for e in srv.events_since(since) if e["body"]["type"] == "notified" and e["body"]["n"]["kind"] == "recall"]

        write(caller, "u", "web/src/order.ts", USES)
        write(copier, "v", "web/src/util.ts", AGAIN)
        reader.hook("PostToolUse", tool_name="Read", tool_use_id="r1", tool_input={"file_path": repo.path("w", "lib/net.ts")})
        target = f"{repo.path('a', 'lib/net.ts')}#retry"
        before = srv.version()
        r = srv.ok("recall.show", {"resource": target}, op)
        expect(sorted(c["agent"] for c in r["concerned"]) == sorted([caller.id, copier.id]) and r["readers"] == [reader.id], f"who builds on it: {r}")
        expect(not [e for e in srv.events_since(before) if e["body"]["type"] in ("recalled", "notified")], "a look told somebody")

        expect(not srv.rpc("recall.open", {"resource": target}, op, validate=False).json.get("ok"), "a recall without a reason")
        r = srv.ok("recall.open", {"resource": target, "text": "retries [act] POSTs"}, finder)
        got = told(before)
        expect(sorted(n["agent"] for n in got) == sorted([caller.id, copier.id]), f"told: {got}")
        expect(all(n["severity"] == "high" and n.get("from") is None and "retries [act]" not in n["text"] and "retries" in n["text"] for n in got), f"an agent's recall: {got}")
        same = srv.ok("recall.open", {"resource": target, "text": "once more"}, op)
        expect(same["id"] == r["id"] and same["duplicate"] is True and len(told(before)) == 2, f"the same version again: {same}")

        before = srv.version()
        write(reader, "w", "web/src/order.ts", USES)
        got = told(before)
        expect([n["agent"] for n in got] == [reader.id], f"an edit that begins to use it: {got}")
        write(reader, "w", "web/src/order.ts", USES + "// more\n")
        write(finder, "a", "lib/page.ts", "export const title = 2;\n")
        expect(len(told(before)) == 1, f"told twice, or of nothing: {told(before)}")
        # a subagent of the one who recalled it: with a worktree of its own it hears it, beside its lead it does not
        before = srv.version()
        for tree, path in [("w", "web/src/sub.ts"), ("a", "web/src/sub.ts")]:
            repo.write(tree, path, USES)
            finder.hook("PostToolUse", cwd=repo.wt[tree], agent_id=f"sub-{tree}", agent_type="worker", tool_name="Write", tool_use_id=srv.uniq("w"), tool_input={"file_path": repo.path(tree, path)})
        got = told(before)
        expect(len(got) == 1 and got[0]["parts"][0]["worktree"].endswith("/w"), f"the subagents of who recalled it: {got}")

        # each closes its own; the operator any
        expect(not srv.rpc("recall.close", {"id": r["id"]}, caller).json.get("ok"), "another agent closed it")
        srv.ok("recall.close", {"id": r["id"], "note": "done"}, finder)
        before = srv.version()
        write(copier, "v", "web/src/order.ts", USES)
        expect(not told(before), "told of a recall that is closed")
        r = srv.ok("recall.open", {"resource": target, "text": "it is wrong"}, op)
        got = told(before)
        expect(got and all(n.get("from") == "human" for n in got), f"the human's recall: {got}")
        expect(not srv.rpc("recall.close", {"id": r["id"]}, finder).json.get("ok"), "an agent closed the human's")
        srv.ok("recall.close", {"id": r["id"]}, op)
        expect(srv.ok("recall.close", {"id": r["id"]}, op).get("already") is True, "closed twice")
        open_ = [x["id"] for x in srv.ok("recall.list", {}, op)["recalls"]]
        expect(r["id"] not in open_, f"still listed: {open_}")
        refused = srv.rpc("recall.close", {"id": "r0"}, op)
        expect(refused.json.get("code") == "not_found", f"an unknown recall: {refused!r}")
    finally:
        repo.close()


@check("LOCK-6", "HOOK-7", "M-FREEZE-1", profiles=("local",), needs=("shared_fs",))
def a_binding_claim_refuses_edits(srv):
    repo = Repo(srv, ["a", "u"])
    try:
        A = repo.agent("claude", "a")
        B = repo.agent("codex", "u")
        mig = "db/migrations/0002_tenant.sql"
        expect(srv.ok("claim.acquire", {"resources": [mig]}, A)["granted"], "claim a migration")
        before = srv.version()
        r = B.hook("PreToolUse", tool_name="Write", tool_input={"file_path": repo.path("u", mig), "content": "x"})
        expect(denied(r), f"another family's write to a claimed migration was allowed: {r!r}")
        blocked = [e["body"] for e in srv.events_since(before) if e["body"]["type"] == "claim_blocked"]
        expect(blocked and blocked[0]["agent"] == B.id, f"no claim_blocked for the refused edit: {blocked}")
        for cmd in [f"echo '-- x' > {mig}", "cd db/migrations && rm 0002_tenant.sql", f"(cd web && ls); rm {mig}", f"sed -i 's/<a>/<b>/' {mig}"]:
            r = B.hook("PreToolUse", tool_name="Bash", tool_input={"command": cmd})
            expect(denied(r), f"a shell command wrote to a claimed migration: {cmd}: {r!r}")
        for cmd in ["rm -rf db", "mv db data", f"if true; then rm {mig}; fi", f"timeout 5 bash -c 'rm {mig}'", f"# it's old\nrm {mig}", f"cat > web/a.md <<'E-O-F'\nit's text\nE-O-F\nrm {mig}", f"cd ../a && rm {mig}"]:
            r = B.hook("PreToolUse", tool_name="Bash", tool_input={"command": cmd})
            expect(denied(r), f"a shell command took a claimed migration away: {cmd}: {r!r}")
        r = B.hook("PreToolUse", tool_name="Write", tool_input={"file_path": repo.path("a", mig), "content": "x"})
        expect(denied(r), f"a write to it in another worktree was allowed: {r!r}")
        for cmd in [f"grep '>' {mig}", f"cd web && touch {mig}", f"ls # rm {mig}", f"cat > web/a.md <<'EOF'\nrm {mig}\nEOF", "rm -rf web", "rm -rf ../a"]:
            r = B.hook("PreToolUse", tool_name="Bash", tool_input={"command": cmd})
            expect(not denied(r), f"a shell command that writes elsewhere was refused: {cmd}: {r!r}")
        sub = repo.agent("claude", "a", parent=A, sub=srv.uniq("s"))
        r = sub.hook("PreToolUse", tool_name="Write", tool_input={"file_path": repo.path("a", mig), "content": "x"})
        expect(not denied(r), f"the holder's own subagent was refused: {r!r}")
        r = B.hook("PreToolUse", tool_name="Edit", tool_input={"file_path": repo.path("u", "server/auth.ts")})
        expect(not denied(r), f"an unclaimed code file was refused: {r!r}")
        op = Operator(srv)
        srv.ok("lock.freeze", {"resources": ["server/auth.ts"], "reason": "audit", "as": A.id}, op)
        r = B.hook("PreToolUse", tool_name="Edit", tool_input={"file_path": repo.path("u", "server/auth.ts")})
        expect(denied(r), f"an edit of a frozen code file was allowed: {r!r}")
        A.hook("SessionEnd")
        r = B.hook("PreToolUse", tool_name="Write", tool_input={"file_path": repo.path("u", mig), "content": "x"})
        expect(not denied(r), f"an ended agent's claim still refuses edits: {r!r}")
    finally:
        repo.close()


@check("M-FREEZE-2", profiles=("local",), needs=("shared_fs",))
def a_freeze_is_never_put_into_one_of_several_repositories(srv):
    one = Repo(srv, ["a"], {"only/here.ts": "export const a = 1;\n"})
    two = Repo(srv, ["b"])
    try:
        op = Operator(srv)
        before = srv.version()
        for path in ["server/auth.ts", "server/*", srv.uniq("nowhere") + ".ts"]:
            r = srv.rpc("lock.freeze", {"resources": [path], "reason": "conformance"}, op)
            expect(r.json.get("ok") is False, f"a freeze of {path}, which several repositories could mean: {r!r}")
        claimed = [e for e in srv.events_since(before) if e["body"]["type"] == "claim_acquired"]
        expect(not claimed, f"a refused freeze locked something: {claimed}")
        srv.ok("lock.freeze", {"resources": ["only/here.ts"], "reason": "conformance"}, op)
        r = one.agent("claude", "a").hook("PreToolUse", tool_name="Edit", tool_input={"file_path": one.path("a", "only/here.ts")})
        expect(denied(r), f"the one file of that name was not frozen: {r!r}")
    finally:
        one.close()
        two.close()


@check("HOOK-1")
def foreign_kinds_are_allowed_by_default(srv):
    tok = srv.token("machine", "agent")[0] if srv.profile == "cloud" else None
    cwd = f"/conformance/{srv.run}"
    before = srv.version()

    def answer(kind, payload=None, raw=None):
        r = srv.hook(kind, payload, tok, raw=raw)
        expect(r.status == 200, f"{kind}: {r!r}")
        try:
            return json.loads(r.raw or "null")
        except ValueError:
            raise AssertionError(f"{kind}: not JSON: {r.raw!r}")

    for raw in [b"this is not json", None]:
        g = answer("grok", {"hook_event_name": "preToolUse", "conversation_id": "", "tool_name": "Shell", "cwd": cwd} if raw is None else None, raw)
        expect(isinstance(g, dict) and g.get("permission") == "allow", f"grok preToolUse default: {g}")
        a = answer("antigravity", {"hookEventName": "PreToolUse", "conversationId": "", "toolCall": {"name": "run_command", "args": {}}, "cwd": cwd} if raw is None else None, raw)
        expect(isinstance(a, dict) and a.get("decision", "allow") == "allow", f"antigravity PreToolUse default: {a}")
    # (the server's own clock may tick meanwhile: a folder of an earlier check that is gone)
    news = [e for e in srv.events_since(before) if e["body"]["type"].startswith("agent_") or e["body"]["type"] in ("intention", "touched")]
    expect(not news, f"ignored foreign hooks appended events: {news}")
