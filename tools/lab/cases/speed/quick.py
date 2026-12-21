"""quick.py AGED BIN...: the slow calls, old and new build, on the same log"""
import sys,os,shutil,json,time,pathlib
sys.path.insert(0,os.path.dirname(__file__))
from daemon import D
src=pathlib.Path(sys.argv[1]); live=open(src/"live.tsv").read().split("\n")[0].split("\t"); a=live[2]; ref={}
for B in sys.argv[2:]:
    W=src.parent/f"q-{os.getpid()}"; W.mkdir(); shutil.copytree(src/"data",W/"data"); d=D(W/"data",bin=B); time.sleep(12); o=[]
    for m,p in (("state.snapshot",{}),("state.report",{}),("attention",{}),("view.agent",{"id":a}),("state.sync",{"agent":a}),("state.overview",{"agent":a}),("events.search",{"query":"billing"}),("events.search",{"query":"billing","period":"week"}),("digest",{"period":"week"}),("state.value",{"days":7}),("agents.list",{})):
        v=[]
        for i in range(5):
            if m=="state.snapshot": d.rpc("note.send",{"to":a,"text":f"x{i}"})
            t=time.perf_counter(); b=d.rpc(m,p,op="agent" not in p); v.append((time.perf_counter()-t)*1000)
        v.sort(); o.append(f"{m} {v[2]:.0f} ms/{len(b)//1024} KB")
    print(src.name,pathlib.Path(B).name,"rss",d.rss(),"|",", ".join(o),flush=True); d.p.kill(); d.p.wait(); shutil.rmtree(W)
