import sys,os,shutil,json,time,pathlib
sys.path.insert(0,os.path.dirname(__file__))
from daemon import D
src=pathlib.Path(sys.argv[1]); W=src.parent/f"one-{os.getpid()}"; W.mkdir(); shutil.copytree(src/"data",W/"data"); B=sys.argv[2] if len(sys.argv)>2 else None
st=[]
for _ in range(3): d=D(W/"data",bin=B); st.append(round(d.start_ms)); r=d.rss(); d.p.kill(); d.p.wait()
print(src.name,"start ms",sorted(st),"rss",r,flush=True)
d=D(W/"data",bin=B); time.sleep(20); a=open(src/"live.tsv").read().split("\n")[0].split("\t")
for m,p in (("state.sync",{"agent":a[2]}),("state.overview",{"agent":a[2]}),("attention",{}),("state.snapshot",{}),("state.report",{}),("memory.recall",{"query":"warm cache billing"}),("task.list",{}),("events.search",{"query":"billing"})):
    v=[]
    for i in range(2 if m in("attention","state.snapshot","state.report") else 5):
        t=time.perf_counter()
        try: b=d.rpc(m,p,op="agent" not in p,timeout=400); v.append(round((time.perf_counter()-t)*1000,1))
        except Exception as e: v.append(str(e))
    print(" ",m,v,len(b)//1024,"KB",flush=True)
h=[]
for i in range(400):
    s={"session_id":a[0],"cwd":a[1]}; f=f"{a[1]}/src/m{i%700}.ts"; t=time.perf_counter(); d.hook({**s,"hook_event_name":"PostToolUse","tool_name":"Read" if i%3 else "Edit","tool_input":{"file_path":f},"tool_response":{}}); h.append((time.perf_counter()-t)*1000)
h.sort(); m=json.loads(d.rpc("metrics"))["result"]; print("  hooks p50 %.1f p99 %.1f max %.0f"%(h[200],h[395],h[-1]),{k:m[k] for k in("commit_p50_us","commit_p99_us","git_scan_avg_ms","storage")},d.rss())
t=time.time(); d.stop(); print("  stop",round(time.time()-t,1),"s"); shutil.rmtree(W)
