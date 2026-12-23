"""removed.py: two agents commit changes to one file on two branches; both sessions end; both worktrees and branches are deleted. What stays in State?"""
import sys,os,subprocess,time,shutil,pathlib,json
sys.path.insert(0,os.path.dirname(__file__))
from daemon import D
B=os.environ["STATE_LAB_BIN"]; W=pathlib.Path(f"/dev/shm/speed-lab/removed"); shutil.rmtree(W,ignore_errors=True); W.mkdir()
subprocess.run([B+"/state","bench","swarm","--setup",str(W/"repo"),"--files","50"],stdout=subprocess.DEVNULL)
g=lambda *a,cwd=W/"repo": subprocess.run(["git","-c","user.email=a@b","-c","user.name=x","-C",str(cwd),*a],capture_output=True,text=True)
d=D(W/"data",log=W/"log"); S=[]
for n in "ab":
    g("worktree","add","-q",str(W/n),"-b",n); S.append({"session_id":n,"cwd":str(W/n)}); d.hook({**S[-1],"hook_event_name":"SessionStart"})
time.sleep(4)
for s in S:
    f=pathlib.Path(s["cwd"])/"src/m1.ts"; f.write_text(f.read_text()+f"// {s['session_id']}\n"); d.hook({**s,"hook_event_name":"PostToolUse","tool_name":"Edit","tool_input":{"file_path":str(f)},"tool_response":{}})
    g("commit","-qam","w",cwd=s["cwd"]); time.sleep(3)
for s in S: d.hook({**s,"hook_event_name":"SessionEnd","reason":"exit"})
time.sleep(12)
def show(t):
    x=json.loads(d.rpc("state.snapshot"))["result"]; print(t,"worktrees",[(w["name"],"ahead",w["ahead"],"exists",os.path.isdir(w["path"])) for w in x["worktrees"]],"open conflicts",[c["title"] for c in x["conflicts"] if c["status"]=="open"],"attention",x["attention_total"])
show("before:")
for n in "ab": print(g("worktree","remove","--force",str(W/n)).stderr, g("branch","-D",n).stdout.strip())
time.sleep(25); show("25 s after both were deleted:")
d.stop(); d=D(W/"data",log=W/"log"); time.sleep(20); show("after a restart:"); d.stop(); shutil.rmtree(W)
