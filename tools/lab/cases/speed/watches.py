"""watches.py DIRS WORKTREES: inotify watches State takes for a repo with an ignored node_modules of DIRS folders"""
import sys,os,subprocess,time,shutil,pathlib,json
sys.path.insert(0,os.path.dirname(__file__))
from daemon import D
N,K=int(sys.argv[1]),int(sys.argv[2]); W=pathlib.Path("/dev/shm/speed-lab/watches"); shutil.rmtree(W,ignore_errors=True); W.mkdir()
B=os.environ["STATE_LAB_BIN"]
subprocess.run([B+"/state","bench","swarm","--setup",str(W/"repo"),"--files","200"],stdout=subprocess.DEVNULL)
open(W/"repo/.git/info/exclude","a").write("node_modules\n")
wt=[W/"repo"]
for i in range(K): subprocess.run(["git","-C",str(W/"repo"),"worktree","add","-q",str(W/f"wt{i}"),"-b",f"b{i}"]); wt.append(W/f"wt{i}")
for w in wt:
    for i in range(N//10):
        for j in range(9): os.makedirs(w/f"node_modules/p{i}/d{j}")
for k in range(30000):
    d=D(W/"data",log=W/"log")
    if "unavailable" not in open(W/"log").read(): break
    d.p.kill(); d.p.wait(); open(W/"log","w").close(); time.sleep(.1)
else: print("no watcher"); sys.exit()
def watches(): 
    n=0
    for f in os.listdir(f"/proc/{d.p.pid}/fdinfo"):
        try: n+=sum(l.startswith("inotify") for l in open(f"/proc/{d.p.pid}/fdinfo/{f}"))
        except OSError: pass
    return n
t=time.time(); d.hook({"hook_event_name":"SessionStart","session_id":"s0","cwd":str(W/"repo")})
last=-1
while time.time()-t<90:
    time.sleep(3); n=watches()
    if n==last and n>0: break
    last=n
print(f"try {k}: {K+1} worktrees, {N} ignored folders each: {n} inotify watches after {time.time()-t:.0f} s (limit per user {open('/proc/sys/fs/inotify/max_user_watches').read().strip()}); daemon rss {d.rss()}")
a=json.loads(d.rpc("metrics"))["result"]["fs_events"]
r=subprocess.run(["python3","-c",f"import ctypes,os,sys\nl=ctypes.CDLL(None,use_errno=True); f=l.inotify_init(); print('another program: inotify_init',f, os.strerror(ctypes.get_errno()) if f<0 else 'ok'); w=l.inotify_add_watch(f,b'/dev/shm/speed-lab/watches/repo/src',2); print('add_watch',w, os.strerror(ctypes.get_errno()) if w<0 else 'ok')"],capture_output=True,text=True); print(r.stdout)
d.stop(); shutil.rmtree(W)
