"""Building blocks for running teams of agents against State: one daemon per run, a spend ledger
with hard caps, agents of several kinds (Claude Code, Gemini, or any session through `Session`),
and what State told each of them. Python's standard library only. See README.md in this folder.
"""
import fcntl
import json
import os
import pathlib
import shutil
import signal
import socket
import sqlite3
import subprocess
import threading
import time
import urllib.request
import uuid

ROOT = pathlib.Path(__file__).resolve().parents[2]
BIN = pathlib.Path(os.environ.get("STATE_LAB_BIN", ROOT / "target/release"))
HAIKU = "claude-haiku-5-5"
GEMINI = "gemini-3.8-flash"
# dollars per token: input, cached input, output (thinking counts as output)
GEMINI_PRICE = (1.50e-6, 0.15e-6, 7.50e-6)


def clean_env(**extra):
    """An environment for a test agent: no secrets, nothing of the session that runs the lab."""
    keep = ("PATH", "LANG", "LC_ALL", "TERM", "USER", "LOGNAME", "SHELL", "TMPDIR", "SSL_CERT_FILE", "SSL_CERT_DIR", "NODE_EXTRA_CA_CERTS")
    env = {k: os.environ[k] for k in keep if k in os.environ}
    env.update({k: str(v) for k, v in extra.items() if v is not None})
    return env


# ---------------------------------------------------------------- money

class Ledger:
    """Dollars spent per provider, shared by every run on this machine through one locked file.
    A run reserves its worst case before it starts and settles to what it really cost."""

    def __init__(self, path=None):
        self.path = pathlib.Path(path or os.environ["STATE_LAB_LEDGER"])

    def _with(self, fn):
        self.path.parent.mkdir(parents=True, exist_ok=True)
        with open(self.path, "a+") as f:
            fcntl.flock(f, fcntl.LOCK_EX)
            f.seek(0)
            text = f.read()
            d = json.loads(text) if text.strip() else {"caps": {"anthropic": 0, "gemini": 0}, "items": {}}
            out = fn(d)
            f.seek(0)
            f.truncate()
            f.write(json.dumps(d, indent=1))
            return out

    def cap(self, provider, dollars):
        self._with(lambda d: d["caps"].__setitem__(provider, dollars))

    def used(self, provider):
        return self._with(lambda d: sum(i["usd"] for i in d["items"].values() if i["provider"] == provider))

    def reserve(self, provider, label, dollars):
        def go(d):
            used = sum(i["usd"] for i in d["items"].values() if i["provider"] == provider)
            if used + dollars > d["caps"].get(provider, 0) + 1e-9:
                raise SystemExit(f"ledger: {label} wants ${dollars:.2f} of {provider}, but ${used:.2f} of ${d['caps'].get(provider, 0):.2f} is spent or reserved")
            key = f"{label}-{uuid.uuid4().hex[:6]}"
            d["items"][key] = {"provider": provider, "usd": dollars, "state": "reserved", "at": time.strftime("%F %T")}
            return key
        return self._with(go)

    def settle(self, key, dollars):
        self._with(lambda d: d["items"][key].update(usd=round(dollars, 5), state="spent"))

    def summary(self):
        def go(d):
            out = {}
            for p, cap in d["caps"].items():
                items = [i for i in d["items"].values() if i["provider"] == p]
                out[p] = {"cap": cap, "spent": round(sum(i["usd"] for i in items if i["state"] == "spent"), 3), "reserved": round(sum(i["usd"] for i in items if i["state"] != "spent"), 3)}
            return out
        return self._with(go)


# ---------------------------------------------------------------- the daemon

def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    p = s.getsockname()[1]
    s.close()
    return p


class Daemon:
    """`state serve` in its own folder and on its own port; never the user's daemon."""

    def __init__(self, folder, args=("serve",), env=None, bin=BIN):
        self.dir = pathlib.Path(folder)
        self.bin = pathlib.Path(bin)
        self.args, self.extra = list(args), dict(env or {})
        self.dir.mkdir(parents=True, exist_ok=True)
        (self.dir / "home").mkdir(exist_ok=True)
        self.port = free_port()
        self.url = f"http://127.0.0.1:{self.port}"
        self.proc = None
        self.start()

    def start(self):
        env = clean_env(HOME=self.dir / "home", STATE_DIR=self.dir / "data", STATE_ADDR=f"127.0.0.1:{self.port}", **self.extra)
        self.proc = subprocess.Popen([str(self.bin / "state"), *self.args], env=env, stdout=open(self.dir / "daemon.log", "a"), stderr=subprocess.STDOUT, start_new_session=True)
        for _ in range(100):
            try:
                urllib.request.urlopen(self.url + "/v1/health", timeout=1).read()
                return self
            except OSError:
                time.sleep(0.05)
        raise RuntimeError(f"the daemon did not start, see {self.dir}/daemon.log")

    def stop(self, sig=signal.SIGTERM):
        if self.proc and self.proc.poll() is None:
            self.proc.send_signal(sig)
            self.proc.wait(10)

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.stop()

    def human(self, method, params=None):
        """A call as the human (the operator key of this daemon)."""
        key = (self.dir / "data/operator.token").read_text().strip()
        return rpc(self.url, method, {"kind": "human", **(params or {})}, {"x-state-operator": key})

    def events(self):
        """Every event in the log: (seq, ts, kind, actor, body)."""
        db = sqlite3.connect(f"file:{self.dir}/data/state.db?mode=ro", uri=True)
        cols = [r[1] for r in db.execute("PRAGMA table_info(events)")]
        ts = "ts" if "ts" in cols else cols[1]
        return [(s, t, k, a, json.loads(b)) for s, t, k, a, b in db.execute(f"SELECT seq, {ts}, kind, actor, body FROM events ORDER BY seq")]


def rpc(url, method, params, headers=None, timeout=60):
    req = urllib.request.Request(url + "/v1/rpc", data=json.dumps({"method": method, "params": params}).encode(), headers={"content-type": "application/json", "x-state": "1", **(headers or {})})
    with urllib.request.urlopen(req, timeout=timeout) as r:
        d = json.load(r)
    return d.get("result", d) if isinstance(d, dict) else d


# ---------------------------------------------------------------- one agent's session with State

class Session:
    """What an agent's CLI does around a model: calls State's hook on every step and its MCP server
    for state_* tools. With `state=False` the same steps run without State (the control)."""

    def __init__(self, cwd, url=None, kind="claude", session=None, state=True, hooks=True, bin=BIN, log=None, shell_env=None, wrap=None):
        self.cwd, self.url, self.kind = str(cwd), url, kind
        self.session = session or str(uuid.uuid4())
        self.process = "lab-" + self.session[:36]  # one name for its hooks and its MCP server
        self.state, self.hooks, self.bin = state, hooks and state, pathlib.Path(bin)
        self.log = open(log, "a") if log else None
        self.env = clean_env(**{"HOME": os.environ.get("HOME"), **(shell_env or {})})
        self.wrap = wrap or []
        self._mcp = None
        self._id = 0
        self.steps = 0

    # -- hooks
    def hook(self, event, **fields):
        """(refusal or None, context State adds)"""
        if not self.hooks:
            return None, ""
        payload = {"hook_event_name": event, "session_id": self.session, "cwd": self.cwd, **fields}
        t = time.time()
        p = subprocess.run([str(self.bin / "state-hook"), self.kind], input=json.dumps(payload), capture_output=True, text=True, env=clean_env(STATE_URL=self.url, STATE_PROCESS=self.process), cwd=self.cwd)
        out = {}
        try:
            out = json.loads(p.stdout or "{}").get("hookSpecificOutput", {})
        except ValueError:
            pass
        deny = out.get("permissionDecisionReason") if out.get("permissionDecision") == "deny" else None
        ctx = out.get("additionalContext", "")
        self.note("hook", event=event, tool=fields.get("tool_name"), ms=round((time.time() - t) * 1000, 1), deny=deny, context=ctx)
        return deny, ctx

    def start(self, goal):
        """Session start and the first prompt: returns State's briefing."""
        a = self.hook("SessionStart", source="startup")[1]
        return "\n".join(x for x in (a, self.prompt(goal)) if x)

    def prompt(self, text):
        return self.hook("UserPromptSubmit", prompt=text)[1]

    def turn_end(self):
        self.hook("Stop")

    def end(self):
        self.hook("SessionEnd", reason="exit")
        if self._mcp:
            self._mcp.stdin.close()
            self._mcp.wait(5)
            self._mcp = None

    # -- steps: each returns the text the model sees
    def _step(self, tool, tool_input, run):
        self.steps += 1
        use = f"toolu_{uuid.uuid4().hex[:12]}"
        deny, before = self.hook("PreToolUse", tool_name=tool, tool_input=tool_input, tool_use_id=use) if tool in ("Write", "Edit", "Bash") else (None, "")
        if deny:
            return f"REFUSED: {deny}"
        text, response = run()
        _, after = self.hook("PostToolUse", tool_name=tool, tool_input=tool_input, tool_use_id=use, tool_response=response)
        self.note("step", tool=tool, input=clip(json.dumps(tool_input), 2000), output=clip(text, 1500))
        return "\n".join(x for x in (text, before, after) if x)

    def path(self, p):
        return p if os.path.isabs(p) else os.path.join(self.cwd, p)

    def sh(self, cmd, timeout=900, limit=20000):
        def run():
            try:
                p = subprocess.run([*self.wrap, "bash", "-c", cmd], cwd=self.cwd, env=self.env, capture_output=True, text=True, errors="replace", timeout=timeout)
                out, code = p.stdout + (("\n" + p.stderr) if p.stderr else ""), p.returncode
            except subprocess.TimeoutExpired:
                out, code = f"timed out after {timeout}s", 124
            text = clip(out.rstrip(), limit, tail=True) + (f"\n[exit {code}]" if code else "")
            return text or "[no output]", {"stdout": clip(out, 4000), "stderr": "", "exit_code": code}
        return self._step("Bash", {"command": cmd}, run)

    def read(self, p, start=1, count=2000):
        full = self.path(p)

        def run():
            try:
                lines = open(full, errors="replace").read().split("\n")
            except OSError as e:
                return f"error: {e}", {"is_error": True, "error": str(e)}
            body = "\n".join(f"{i}\t{l}" for i, l in enumerate(lines[start - 1:start - 1 + count], start))
            return clip(body, 60000), {"ok": True}
        return self._step("Read", {"file_path": full}, run)

    def write(self, p, content):
        full = self.path(p)

        def run():
            os.makedirs(os.path.dirname(full), exist_ok=True)
            open(full, "w").write(content)
            return f"wrote {p}", {"ok": True}
        return self._step("Write", {"file_path": full, "content": content}, run)

    def edit(self, p, old, new, all=False):
        full = self.path(p)

        def run():
            try:
                text = open(full).read()
            except OSError as e:
                return f"error: {e}", {"is_error": True, "error": str(e)}
            n = text.count(old)
            if n == 0 or (n > 1 and not all):
                msg = f"error: old text found {n} times in {p}" + ("" if n == 0 else "; give more of it, or all=true")
                return msg, {"is_error": True, "error": msg}
            open(full, "w").write(text.replace(old, new) if all else text.replace(old, new, 1))
            return f"edited {p} ({n if all else 1}×)", {"ok": True}
        return self._step("Edit", {"file_path": full, "old_string": old, "new_string": new}, run)

    # -- MCP
    def _call(self, method, params):
        if self._mcp is None:
            self._mcp = subprocess.Popen([str(self.bin / "state"), "mcp", self.kind], cwd=self.cwd, env=clean_env(STATE_URL=self.url, STATE_PROCESS=self.process, HOME=os.environ.get("HOME")), stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
            self._send("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": self.kind, "version": "0"}})
        return self._send(method, params)

    def _send(self, method, params):
        self._id += 1
        self._mcp.stdin.write(json.dumps({"jsonrpc": "2.0", "id": self._id, "method": method, "params": params}) + "\n")
        self._mcp.stdin.flush()
        while True:
            line = self._mcp.stdout.readline()
            if not line:
                raise RuntimeError("the MCP server closed")
            m = json.loads(line)
            if m.get("id") == self._id:
                return m.get("result") or {"error": m.get("error")}

    def tools(self):
        return self._call("tools/list", {})["tools"] if self.state else []

    def mcp(self, tool, args=None):
        t = time.time()
        r = self._call("tools/call", {"name": tool, "arguments": args or {}})
        text = "\n".join(c.get("text", "") for c in r.get("content", [])) or json.dumps(r)
        _, after = self.hook("PostToolUse", tool_name=f"mcp__state__{tool}", tool_input=args or {}, tool_response={"ok": True})
        self.note("mcp", tool=tool, input=args, output=clip(text, 3000), ms=round((time.time() - t) * 1000, 1))
        return "\n".join(x for x in (text, after) if x)

    def note(self, what, **fields):
        if self.log:
            self.log.write(json.dumps({"t": round(time.time(), 3), "what": what, **fields}) + "\n")
            self.log.flush()


def clip(s, n, tail=False):
    if len(s) <= n:
        return s
    return (s[:n // 3] + f"\n… {len(s) - n} characters cut …\n" + s[-(n - n // 3):]) if tail else s[:n] + f"… ({len(s) - n} more characters)"


# ---------------------------------------------------------------- Claude Code, headless, on the API key

CODE_TOOLS = "Read,Edit,Write,MultiEdit,Grep,Glob,TodoWrite,Bash(git:*),Bash(npm test:*),Bash(npm run:*),Bash(node:*),Bash(python3:*),Bash(ls:*),Bash(cat:*),Bash(grep:*),Bash(head:*),Bash(tail:*),Bash(wc:*),Bash(sleep:*),Bash(sed:*),Bash(find:*),Bash(mkdir:*),Bash(rm:*),Bash(mv:*),Bash(cp:*)"
HOOK_EVENTS = ["SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "Stop", "SessionEnd"]


def claude_config(folder, url=None, bin=BIN):
    """Settings and MCP config the way `state up` writes them, in a folder of the run's own."""
    d = pathlib.Path(folder)
    d.mkdir(parents=True, exist_ok=True)
    (d / "claude").mkdir(exist_ok=True)
    (d / "home").mkdir(exist_ok=True)
    hooks, servers = {}, {}
    if url:
        cmd = f"'{bin}/state-hook' claude"
        hooks = {e: [dict({"hooks": [{"type": "command", "command": cmd, "timeout": 3}]}, **({"matcher": "Write|Edit|MultiEdit|NotebookEdit|Bash"} if e == "PreToolUse" else {}))] for e in HOOK_EVENTS}
        servers = {"state": {"command": f"{bin}/state", "args": ["mcp", "claude"], "env": {"STATE_URL": url}}}
    (d / "claude/settings.json").write_text(json.dumps({"hooks": hooks}))
    (d / "mcp.json").write_text(json.dumps({"mcpServers": servers}))
    return d


class Claude(threading.Thread):
    """One headless Claude Code run (`claude -p`) on ANTHROPIC_API_KEY, with a spend cap."""

    def __init__(self, name, cwd, prompt, conf, ledger, url=None, budget=0.15, minutes=15, model=HAIKU, tools=CODE_TOOLS, extra=(), delay=0):
        super().__init__(name=name, daemon=True)
        self.cwd, self.prompt, self.conf, self.url = str(cwd), prompt, pathlib.Path(conf), url
        self.budget, self.minutes, self.model, self.extra, self.delay = budget, minutes, model, list(extra), delay
        self.tools = tools + (",mcp__state" if url else "")
        self.key = ledger.reserve("anthropic", name, budget)
        self.ledger = ledger
        self.out = self.conf / "logs" / f"{name}.jsonl"
        self.out.parent.mkdir(exist_ok=True)
        self.result, self.proc = {}, None

    def run(self):
        time.sleep(self.delay)
        env = clean_env(HOME=self.conf / "home", CLAUDE_CONFIG_DIR=self.conf / "claude", STATE_URL=self.url, ANTHROPIC_API_KEY=os.environ["ANTHROPIC_API_KEY"], DISABLE_AUTOUPDATER="1", CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1")
        cmd = ["claude", "-p", self.prompt, "--model", self.model, "--strict-mcp-config", "--mcp-config", str(self.conf / "mcp.json"), "--allowedTools", self.tools, "--max-budget-usd", str(self.budget), "--output-format", "stream-json", "--verbose", *self.extra]
        with open(self.out, "w") as f:
            self.proc = subprocess.Popen(cmd, cwd=self.cwd, env=env, stdin=subprocess.DEVNULL, stdout=f, stderr=open(str(self.out)[:-6] + ".err", "w"), start_new_session=True)
            try:
                self.proc.wait(self.minutes * 60)
            except subprocess.TimeoutExpired:
                self.kill()
        cost = 0.0
        for line in open(self.out):
            try:
                m = json.loads(line)
            except ValueError:
                continue
            if m.get("type") == "result":
                self.result = m
                cost = max(cost, m.get("total_cost_usd") or 0)
        # a run killed before its result line said nothing about its cost: count its whole cap
        self.ledger.settle(self.key, cost if self.result else self.budget)

    def kill(self):
        """End it the hard way, as a closed terminal or a crash would."""
        if self.proc and self.proc.poll() is None:
            os.killpg(self.proc.pid, signal.SIGKILL)
            self.proc.wait()


# ---------------------------------------------------------------- Gemini, through its API

LOCAL_TOOLS = [
    {"name": "sh", "description": "Run a shell command in your working folder and see its output.", "parameters": {"type": "object", "properties": {"cmd": {"type": "string"}}, "required": ["cmd"]}},
    {"name": "read_file", "description": "Read a file, with line numbers.", "parameters": {"type": "object", "properties": {"path": {"type": "string"}, "start": {"type": "integer"}, "count": {"type": "integer"}}, "required": ["path"]}},
    {"name": "write_file", "description": "Create or replace a file.", "parameters": {"type": "object", "properties": {"path": {"type": "string"}, "content": {"type": "string"}}, "required": ["path", "content"]}},
    {"name": "edit_file", "description": "Replace one exact piece of text in a file.", "parameters": {"type": "object", "properties": {"path": {"type": "string"}, "old": {"type": "string"}, "new": {"type": "string"}, "all": {"type": "boolean"}}, "required": ["path", "old", "new"]}},
]


def gemini_schema(s):
    """The subset of JSON Schema Gemini takes."""
    if not isinstance(s, dict):
        return s
    keep = {k: v for k, v in s.items() if k in ("type", "description", "enum", "properties", "items", "required")}
    if "properties" in keep:
        keep["properties"] = {k: gemini_schema(v) for k, v in keep["properties"].items()}
    if "items" in keep:
        keep["items"] = gemini_schema(keep["items"])
    return keep


def sandbox(*writable):
    """Shell commands of a Gemini agent see the machine read-only, without the user's home or the
    network, and write only in the given folders."""
    if not shutil.which("bwrap"):
        raise RuntimeError("bwrap is needed to run Gemini agents")
    # its own process list too: /proc would show the environment of the lab, with its keys
    args = ["bwrap", "--ro-bind", "/", "/", "--dev", "/dev", "--unshare-pid", "--proc", "/proc", "--tmpfs", os.path.expanduser("~"), "--tmpfs", "/tmp", "--unshare-net", "--die-with-parent"]
    node = shutil.which("node")
    if node and node.startswith(os.path.expanduser("~")):
        d = str(pathlib.Path(node).resolve().parents[1])
        args += ["--ro-bind", d, d]
    for w in writable:
        args += ["--bind", str(w), str(w)]
    return args + ["--"]


class Gemini(threading.Thread):
    """An agent loop over the Gemini API: local tools, State's MCP tools, and (hooks=True) State's
    hooks. With hooks=False it is what State calls "any MCP client"."""

    def __init__(self, name, cwd, prompt, folder, ledger, url=None, budget=0.40, turns=60, minutes=15, hooks=False, model=GEMINI, writable=(), kind="gemini", delay=0, extra_tools=None, local_tools=True):
        super().__init__(name=name, daemon=True)
        self.folder = pathlib.Path(folder) / "logs"
        self.folder.mkdir(parents=True, exist_ok=True)
        self.s = Session(cwd, url, kind=kind, state=bool(url), hooks=hooks, log=self.folder / f"{name}.jsonl", wrap=sandbox(cwd, *writable), shell_env={"HOME": str(cwd)})
        self.prompt, self.budget, self.turns, self.minutes, self.model, self.delay = prompt, budget, turns, minutes, model, delay
        self.extra = extra_tools or {}  # name -> (schema, function(args) -> text)
        self.local = local_tools
        self.ledger, self.key = ledger, ledger.reserve("gemini", name, budget)
        self.cost, self.calls, self.said, self.usage, self.stopped = 0.0, 0, "", {"in": 0, "cached": 0, "out": 0}, ""

    def ask(self, contents, decls):
        body = {"contents": contents, "generationConfig": {"temperature": 0.7}}
        if decls:
            body["tools"] = [{"functionDeclarations": decls}]
        req = urllib.request.Request(f"https://generativelanguage.googleapis.com/v1beta/models/{self.model}:generateContent", data=json.dumps(body).encode(), headers={"content-type": "application/json", "x-goog-api-key": os.environ["GEMINI_API_KEY"]})
        for attempt in range(6):
            try:
                with urllib.request.urlopen(req, timeout=180) as r:
                    return json.load(r)
            except urllib.error.HTTPError as e:
                text = e.read().decode(errors="replace")[:500]
                self.s.note("api_error", code=e.code, text=text)
                if e.code not in (429, 500, 502, 503, 504):
                    raise RuntimeError(f"gemini {e.code}: {text}")
            except OSError as e:
                self.s.note("api_error", text=str(e))
            time.sleep(min(60, 3 * 2 ** attempt))
        raise RuntimeError("gemini: gave up after 6 tries")

    def do(self, name, a):
        if name in self.extra:
            text = str(self.extra[name][1](a))
            self.s.note("extra", tool=name, input=a, output=clip(text, 1500))
            return text
        if name == "sh":
            return self.s.sh(a.get("cmd", ""), timeout=300)
        if name == "read_file":
            return self.s.read(a.get("path", ""), int(a.get("start") or 1), int(a.get("count") or 2000))
        if name == "write_file":
            return self.s.write(a.get("path", ""), a.get("content", ""))
        if name == "edit_file":
            return self.s.edit(a.get("path", ""), a.get("old", ""), a.get("new", ""), bool(a.get("all")))
        return self.s.mcp(name, a)

    def run(self):
        time.sleep(self.delay)
        until = time.time() + self.minutes * 60
        try:
            brief = self.s.start(self.prompt)
            decls = (list(LOCAL_TOOLS) if self.local else []) + [{"name": n, **sch} for n, (sch, _) in self.extra.items()]
            decls += [{"name": t["name"], "description": t["description"], "parameters": gemini_schema(t["inputSchema"])} for t in self.s.tools()]
            for d in decls:
                if not d.get("parameters", {}).get("properties"):
                    d.pop("parameters", None)
            contents = [{"role": "user", "parts": [{"text": self.prompt + (f"\n\n{brief}" if brief else "")}]}]
            for _ in range(self.turns):
                if time.time() > until:
                    self.stopped = "time"
                    break
                if self.cost > self.budget * 0.92:
                    self.stopped = "budget"
                    break
                r = self.ask(contents, decls)
                u = r.get("usageMetadata", {})
                cached, inp = u.get("cachedContentTokenCount", 0), u.get("promptTokenCount", 0)
                out = u.get("candidatesTokenCount", 0) + u.get("thoughtsTokenCount", 0)
                self.cost += (inp - cached) * GEMINI_PRICE[0] + cached * GEMINI_PRICE[1] + out * GEMINI_PRICE[2]
                for k, v in (("in", inp), ("cached", cached), ("out", out)):
                    self.usage[k] += v
                self.calls += 1
                parts = ((r.get("candidates") or [{}])[0].get("content") or {}).get("parts") or []
                calls = [p["functionCall"] for p in parts if "functionCall" in p]
                said = " ".join(p.get("text", "") for p in parts if p.get("text") and not p.get("thought")).strip()
                if said:
                    self.said = said
                    self.s.note("said", text=said)
                if not calls:
                    self.stopped = self.stopped or "finished"
                    break
                contents.append({"role": "model", "parts": parts})
                replies = []
                for c in calls:
                    try:
                        text = self.do(c["name"], c.get("args") or {})
                    except Exception as e:  # a tool that breaks is the agent's to handle
                        text = f"error: {e}"
                    replies.append({"functionResponse": {**({"id": c["id"]} if c.get("id") else {}), "name": c["name"], "response": {"result": clip(text, 24000, tail=True)}}})
                contents.append({"role": "user", "parts": replies})
            else:
                self.stopped = "turns"
        except Exception as e:
            self.stopped = f"error: {e}"
        finally:
            try:
                self.s.turn_end()
                self.s.end()
            except Exception:
                pass
            self.s.note("result", cost=round(self.cost, 5), calls=self.calls, usage=self.usage, stopped=self.stopped)
            self.ledger.settle(self.key, self.cost)


# ---------------------------------------------------------------- what happened

def run_all(threads):
    for t in threads:
        t.start()
    for t in threads:
        t.join()


def told(daemon):
    """What State told each agent: {agent id: [(severity, kind, text)]}, and who each agent is."""
    who, news = {}, {}
    for _, _, kind, actor, b in daemon.events():
        if kind == "agent_seen":
            who[b["agent"]] = {"kind": b.get("kind"), "session": b.get("session"), "cwd": b.get("cwd"), "branch": b.get("branch")}
        elif kind == "notified":
            n = b["n"]
            news.setdefault(n["agent"], []).append((n["severity"], n["kind"], n["text"]))
    return who, news


def transcript(path, width=400):
    """A Claude or Gemini log as short lines: what the agent did, what it was shown."""
    out = []
    for line in open(path):
        try:
            m = json.loads(line)
        except ValueError:
            continue
        if m.get("type") in ("assistant", "user"):
            c = m.get("message", {}).get("content")
            for x in c if isinstance(c, list) else [{"type": "text", "text": str(c)}]:
                if x.get("type") == "text":
                    out.append(f"{m['type']}: {clip(x['text'], width)}")
                elif x.get("type") == "tool_use":
                    out.append(f"  → {x['name']} {clip(json.dumps(x.get('input')), width)}")
                elif x.get("type") == "tool_result":
                    t = x.get("content")
                    t = " ".join(y.get("text", "") for y in t) if isinstance(t, list) else str(t)
                    out.append(f"  ← {clip(t, width)}")
        elif m.get("type") == "system" and m.get("subtype") == "hook_response":
            out.append(f"  hook {m.get('hook_event', '')}: {clip(str(m.get('output', '')), width)}")
        elif m.get("type") == "result":
            out.append(f"RESULT ${m.get('total_cost_usd')} {m.get('num_turns')} turns: {clip(str(m.get('result')), width)}")
        elif "what" in m:
            out.append(clip(json.dumps({k: v for k, v in m.items() if k != "t"}, ensure_ascii=False), width * 2))
    return "\n".join(out)
