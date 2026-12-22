"""idle_aged.py AGED [BIN] [SECONDS] [SAMPLES]: CPU of a daemon on an aged log with nobody working"""
import sys,os,shutil,json,time,pathlib,subprocess
sys.path.insert(0,os.path.dirname(__file__))
from daemon import D
src=pathlib.Path(sys.argv[1]); B=sys.argv[2] if len(sys.argv)>2 else None; SEC=int(sys.argv[3]) if len(sys.argv)>3 else 60; N=sys.argv[4] if len(sys.argv)>4 else None
W=src.parent/f"idle-{os.getpid()}"; W.mkdir(); shutil.copytree(src/"data",W/"data")
d=D(W/"data",bin=B,log=W/"log"); time.sleep(40); m=lambda: json.loads(d.rpc("metrics"))["result"]
pr=lambda:int([l for l in open('/proc/stat') if l.startswith('processes')][0].split()[1])
print("mode","poll" if "unavailable" in open(W/"log").read() else "watch")
a,c,p0,t=m(),d.cpu(),pr(),time.time(); time.sleep(SEC); b,e,p1=m(),d.cpu(),pr(); dt=time.time()-t
wt=json.loads(d.rpc("state.snapshot"))["result"]["worktrees"]
print(f"{src.name}: {len(wt)} worktrees in state, {sum(os.path.isdir(w['path']) for w in wt)} on disk; idle {dt:.0f}s: daemon {100*(e['self']-c['self'])/dt:.1f}% + git {100*(e['children']-c['children'])/dt:.1f}% of a core; scans {b['git_scans']-a['git_scans']}, avg {b['git_scan_avg_ms']} ms; log events +{b['events_total']-a['events_total']}; machine forks {(p1-p0)/dt:.0f}/s",flush=True)
if N:
    o=subprocess.run([os.path.dirname(os.path.abspath(__file__))+"/sample.sh",str(d.p.pid),N],capture_output=True,text=True).stdout
    open("/dev/shm/speed-lab/o-%d.txt"%os.getpid()+"","w").write(o); print(subprocess.run(["python3",os.path.dirname(os.path.abspath(__file__))+"/prof.py","/dev/shm/speed-lab/o-%d.txt"%os.getpid()+"","state::(git|engine::Engine::tick)"],capture_output=True,text=True).stdout)
d.p.kill(); d.p.wait(); shutil.rmtree(W)
