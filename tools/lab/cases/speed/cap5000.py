"""cap5000.py FILES: two agents in two worktrees; one breaks the API of the alphabetically first and last module, the other reads both before.
Is the break seen, and how long do the first hooks wait for the index? (0.3.0 stopped after 5000 files in every worktree but the first)"""
import sys,os,subprocess,time,shutil,pathlib,json,sqlite3
sys.path.insert(0,os.path.dirname(__file__))
from daemon import D
BODY="".join(f"export function helper{k}(input: string, limit: number): string {{\n  // keeps the first characters\n  const parts = input.split(\" \").slice(0, limit);\n  return parts.join(\" \");\n}}\n" for k in range(int(os.environ.get("BODY","0"))))
F=int(sys.argv[1]); W=pathlib.Path(f"/dev/shm/speed-lab/cap-{F}"); shutil.rmtree(W,ignore_errors=True); (W/"repo/src").mkdir(parents=True)
for i in range(F): (W/f"repo/src/m{i:05}.ts").write_text(BODY+(f"import {{ f{i-1:05} }} from './m{i-1:05}';\n" if i else "")+f"export interface T{i} {{ id: string; }}\nexport function f{i:05}(x: number): number {{ return x + {i}; }}\n")
g=lambda *a: subprocess.run(["git","-C",str(W/"repo"),*a],capture_output=True)
g("init","-q","-b","main"); g("add","."); g("-c","user.email=a@b","-c","user.name=x","commit","-qm","i"); g("worktree","add","-q",str(W/"wtb"),"-b","b")
d=D(W/"data",log=W/"log"); a={"session_id":"A","cwd":str(W/"repo")}; b={"session_id":"B","cwd":str(W/"wtb")}
t=time.time()
for s in (a,b): d.hook({**s,"hook_event_name":"SessionStart"})
def tool(s,tool,f,ev="PostToolUse"):
    t=time.perf_counter(); r=d.hook({**s,"hook_event_name":ev,"tool_name":tool,"tool_input":{"file_path":f},"tool_response":{}}); return r,(time.perf_counter()-t)*1000
print("first read hook in each worktree (indexes it) ms:",[round(tool(s,"Read",s["cwd"]+"/src/m00005.ts")[1]) for s in (a,b)],"rss",d.rss())
time.sleep(6)
for tag,i in (("first",10),("last",F-10)):
    tool(a,"Edit",f"{a['cwd']}/src/m{i+1:05}.ts"); p=pathlib.Path(f"{b['cwd']}/src/m{i:05}.ts"); q=pathlib.Path(f"{a['cwd']}/src/m{i+1:05}.ts"); q.write_text(q.read_text()+"// a\n"); tool(a,"Edit",str(q))
    p.write_text(p.read_text().replace("(x: number)","(x: number, tax: number)")); tool(b,"Edit",str(p)); time.sleep(1)
    news=json.loads(tool(a,"Read",str(q))[0] or "{}").get("hookSpecificOutput",{}).get("additionalContext","")
    c=sqlite3.connect(f"file:{W}/data/state.db?mode=ro",uri=True); n=c.execute("select count(*) from events where kind='contract_changed' and body like ?",(f"%m{i:05}.ts%",)).fetchone()[0]
    print(f"{F} files, {tag} module m{i:05}: contract_changed events {n}; A was told: {news.splitlines()[1][:140] if news else 'NOTHING'}")
v=[]
for i in range(5):
    t=time.perf_counter(); d.hook({**a,"hook_event_name":"UserPromptSubmit","prompt":"Please update LoginForm.tsx and billing.config.ts, then check README.md, version 1.2.3, package.json and e.g. the notes.txt file so it works"}); v.append((time.perf_counter()-t)*1000)
print("prompt hook that names files by bare name: ms",[round(x) for x in sorted(v)])
print("snapshot ms",[round((lambda t:(d.rpc('state.snapshot'),time.perf_counter()-t)[1])(time.perf_counter())*1000) for _ in range(2)])
d.stop(); shutil.rmtree(W)
