"""A briefing longer than its limit whose limit falls inside a multi-byte character: does the daemon
survive? Each task title shifts the cut by one byte, so within a few sessions it lands mid-character.
Run: STATE_LAB_BIN=<bin dir> python3 code_health_poison.py <scratch folder>"""
import json, pathlib, subprocess, sys, urllib.error
sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))
from labkit import Daemon, Session, rpc

out = pathlib.Path(sys.argv[1]); out.mkdir(parents=True, exist_ok=True)
repo = out / "repo"
if not repo.exists():
    repo.mkdir()
    for c in (["git", "init", "-qb", "main"], ["git", "commit", "-q", "--allow-empty", "-m", "x"]):
        subprocess.run(c, cwd=repo, check=True, env={"PATH": "/usr/bin:/bin", "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@t", "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@t"})

def call(d, m, p):
    try:
        return rpc(d.url, m, p)
    except urllib.error.HTTPError as e:
        return f"HTTP {e.code} {e.read()[:80]!r}"

with Daemon(out / "d") as d:
    a = Session(repo, d.url); a.start("обновить схему базы данных")
    line = "Проверить, что экспорт отчётов за квартал совпадает с данными бухгалтерии, и описать расхождения — "
    for i in range(8):
        r = call(d, "task.create", {"kind": "claude", "cwd": str(repo), "session": a.session, "title": f"{i} " + line * 5})
    print("tasks:", r)
    n = 0
    for i in range(12):
        s = Session(repo, d.url)
        ctx = s.start("x" * (i + 1))
        ok = call(d, "agents.list", {})
        print(f"session {i+1}: briefing {len(ctx.encode())} bytes; agents.list -> {'ok' if isinstance(ok, list) else ok}")
        if not isinstance(ok, list):
            break
    locked = Session(repo, d.url)
    print("after: health", call(d, "state.sync", {"kind": "claude", "cwd": str(repo)}))
    print("after: hook PreToolUse ->", locked.hook("PreToolUse", tool_name="Write", tool_input={"file_path": str(repo / "a.sql")}))
    print("daemon still running (pid alive):", d.proc.poll() is None)
print(open(out / "d/daemon.log").read()[:1500])
