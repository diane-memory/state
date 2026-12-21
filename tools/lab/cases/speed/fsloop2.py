"""fsloop2.py BIN_DIR FILES [WORKTREES]: does an idle repository keep the scanner busy? Mature repo (index refreshed), on ext4 (/tmp)."""
import sys,os,subprocess,time,shutil,pathlib,json
sys.path.insert(0,os.path.dirname(__file__))
from daemon import D
B=sys.argv[1]; F=sys.argv[2]; N=int(sys.argv[3]) if len(sys.argv)>3 else 0
W=pathlib.Path(os.environ.get("AT",os.path.dirname(os.path.abspath(__file__))))/f"fsl2-{os.getpid()}"; W.mkdir(parents=True)
SW=os.path.join(os.environ["STATE_LAB_BIN"],"state")
subprocess.run([SW,"bench","swarm","--setup",str(W/"repo"),"--files",F],stdout=subprocess.DEVNULL)
for i in range(N): subprocess.run(["git","-C",str(W/"repo"),"worktree","add","-q",str(W/f"wt{i}"),"-b",f"b{i}"])
time.sleep(2.5)
for p in [W/"repo"]+[W/f"wt{i}" for i in range(N)]:
    for f in (p/"src").rglob("*.ts"): os.utime(f)
time.sleep(2.5)
for p in [W/"repo"]+[W/f"wt{i}" for i in range(N)]: subprocess.run(["git","-C",str(p),"status"],stdout=subprocess.DEVNULL)
try:
    for k in range(int(os.environ.get("TRY","300"))):
        d=D(W/"data",log=W/"log",bin=B)
        if "unavailable" not in open(W/"log").read(): print("watcher ok, try",k,flush=True); break
        d.p.kill(); d.p.wait(); open(W/"log","w").close(); time.sleep(.1)
    else: print("POLLING mode"); d=D(W/"data",log=W/"log",bin=B)
    d.hook({"hook_event_name":"SessionStart","session_id":"s0","cwd":str(W/"repo")})
    m=lambda: json.loads(d.rpc("metrics"))["result"]
    time.sleep(12)
    def show(tag,f=lambda:None,sec=30):
        a,c=m(),d.cpu(); t=time.time(); f(); time.sleep(max(0,sec-(time.time()-t))); b,e=m(),d.cpu(); dt=time.time()-t
        print(f"{tag}: fs_events {(b['fs_events']-a['fs_events'])/dt:.0f}/s git_scans {(b['git_scans']-a['git_scans'])/dt:.1f}/s log events +{b['events_total']-a['events_total']}; cpu: daemon {100*(e['self']-c['self'])/dt:.1f}% + git {100*(e['children']-c['children'])/dt:.1f}% of a core",flush=True)
    show("idle")
    def grep():
        for _ in range(25): subprocess.run(["grep","-r","zzz",str(W/"repo/src")]); time.sleep(1)
    show("read-only grep -r every second",grep)
    def edit():
        for i in range(10): open(W/"repo/src/m1.ts","a").write(f"//{i}\n"); time.sleep(2.5)
    show("one file written every 2.5 s",edit)
finally:
    d.stop(); shutil.rmtree(W,ignore_errors=True)
