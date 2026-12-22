"""measure.py AGED_DIR [nosnap]: on a copy of an aged data dir: start, memory, each RPC, hooks, dashboard."""
import sys,os,shutil,json,time,sqlite3,pathlib,random,subprocess
sys.path.insert(0,os.path.dirname(__file__))
from daemon import D
src=pathlib.Path(sys.argv[1]); tag=src.name; W=src.parent/("m-"+tag); shutil.rmtree(W,ignore_errors=True); W.mkdir()
shutil.copytree(src/"data",W/"data")
c=sqlite3.connect(W/"data/state.db"); n=c.execute("select count(*) from events").fetchone()[0]; snap=c.execute("select seq,length(data) from snapshots order by seq desc limit 1").fetchone()
ev=c.execute("select sum(length(body)) from events").fetchone()[0]
c.execute("pragma wal_checkpoint(truncate)"); c.close()
out={"tag":tag,"events":n,"db_mb":round(os.path.getsize(W/"data/state.db")/1e6,1),"bodies_mb":round(ev/1e6,1),"snapshot_mb":round(snap[1]/1e6,2),"traces_mb":round(os.path.getsize(W/"data/traces.db")/1e6,1)}
def starts(k=5):
    v=[]
    for _ in range(k):
        d=D(W/"data"); v.append(d.start_ms); r=d.rss(); d.p.kill(); d.p.wait()
    v.sort(); return round(v[k//2]),r
out["start_ms_snapshot"],out["rss_after_start"]=starts()
shutil.copytree(W/"data",W/"nosnap"); c=sqlite3.connect(W/"nosnap/state.db"); c.execute("delete from snapshots"); c.commit(); c.close()
d=D(W/"nosnap",wait=600); out["start_ms_full_replay"]=round(d.start_ms); out["rss_full_replay"]=d.rss(); d.p.kill(); d.p.wait(); shutil.rmtree(W/"nosnap")
d=D(W/"data",log=W/"log",env=json.loads(os.environ.get("DENV","{}")))
time.sleep(float(os.environ.get("SETTLE","3")))
live=[l.split("\t") for l in open(src/"live.tsv").read().split("\n") if l]
live=[l for l in live if os.path.isdir(l[1])]
def lat(f,k=9):
    v=[]; size=0
    for i in range(k):
        t=time.perf_counter(); b=f(i); v.append((time.perf_counter()-t)*1000); size=len(b or b"")
    v.sort(); return {"p50":round(v[k//2],2),"max":round(v[-1],2),"kb":round(size/1024,1)}
a=live[0][2]; wt=live[0][1]
S=json.loads(d.rpc("state.snapshot"))["result"]
out["agents"]=len(S["agents"])
f0=json.loads(d.rpc("view.file",{"id":"x"},)) if False else None
methods=[("state.sync",{"agent":a}),("state.sync+since",{"agent":a,"since":n-3000}),("state.overview",{"agent":a}),("state.report",{}),("state.digest",{"period":"today"}),("state.digest",{"period":"week"}),("attention",{}),("events",{"limit":100}),("events",{"limit":3000}),("events.search",{"query":"billing"}),("task.list",{}),("task.text",{"agent":a}),("memory.recall",{"query":"warm cache timeout billing"}),("decision.list",{}),("agents.list",{}),("state.value",{"days":7}),("metrics",{}),("state.graph",{}),("agent.view",{"id":a}),("view.agent",{"id":a}),("state.changes",{"agent":a,"since":0}),("notify.list",{"agent":a}),("log.snapshot",{})]
extra=json.loads(os.environ.get("METHODS","[]")); methods+= [tuple(x) for x in extra]
res={}
for m,p in methods:
    key=m+(":"+str(p.get("period") or p.get("limit") or "") if p.get("period") or p.get("limit") else "")
    try: res[key]=lat(lambda i:d.rpc(m.replace("+since",""),p,op="agent" not in p),5)
    except Exception as e:
        try: msg=e.read().decode()[:80]
        except Exception: msg=str(e)[:80]
        res[key]=msg
def snap(i):
    # move the log so the cache misses
    d.rpc("note.send",{"kind":"human","to":a,"text":f"x{i}"}); t=time.perf_counter(); b=d.rpc("state.snapshot"); snap.t.append((time.perf_counter()-t)*1000); return b
snap.t=[]; r=lat(snap,7); snap.t.sort(); res["dashboard state.snapshot (fresh)"]={"p50":round(snap.t[3],2),"max":round(snap.t[-1],2),"kb":r["kb"]}
out["rpc"]=res
# hooks: one client, sequential, as in a session: read / edit / grep / prompt / start
rng=random.Random(5); hk={}
def timed(kind,pay):
    t=time.perf_counter(); b=d.hook(pay); hk.setdefault(kind,[]).append(((time.perf_counter()-t)*1000,len(b)))
files=[f for f in os.listdir(wt+"/src") if f.endswith(".ts")]
for i in range(int(os.environ.get("HOOKS","1500"))):
    s=rng.choice(live); base={"session_id":s[0],"cwd":s[1],"tool_use_id":f"mm{i}"}; f=f"{s[1]}/src/{rng.choice(files)}" if rng.random()>.15 else f"{s[1]}/src/shared/h{rng.randrange(12)}.ts"
    x=rng.random()
    if x<.45: timed("Post Read",{**base,"hook_event_name":"PostToolUse","tool_name":"Read","tool_input":{"file_path":f},"tool_response":{}})
    elif x<.6: timed("Post Grep",{**base,"hook_event_name":"PostToolUse","tool_name":"Grep","tool_input":{"pattern":"x"},"tool_response":{}})
    elif x<.97:
        timed("Pre Edit",{**base,"hook_event_name":"PreToolUse","tool_name":"Edit","tool_input":{"file_path":f}})
        open(f,"a").write(f"// {i}\n")
        timed("Post Edit",{**base,"hook_event_name":"PostToolUse","tool_name":"Edit","tool_input":{"file_path":f},"tool_response":{}})
    else: timed("Prompt",{**base,"hook_event_name":"UserPromptSubmit","prompt":f"Now please fix the billing retry in {f} and test it"})
for i in range(15): timed("SessionStart (new)",{"hook_event_name":"SessionStart","session_id":f"new{i}","cwd":wt})
for i in range(5): timed("SessionStart (known)",{"hook_event_name":"SessionStart","session_id":live[0][0],"cwd":wt})
def pc(v,p): v=sorted(v); return round(v[int((len(v)-1)*p)],2)
out["hooks"]={k:{"n":len(v),"p50":pc([x[0] for x in v],.5),"p99":pc([x[0] for x in v],.99),"max":pc([x[0] for x in v],1),"bytes":max(x[1] for x in v)} for k,v in hk.items()}
m=json.loads(d.rpc("metrics"))["result"]; out["metrics"]={k:m[k] for k in ("commit_p50_us","commit_p99_us","hook_p50_us","hook_p99_us","snapshots","git_scan_avg_ms","git_scans")}
out["rss_end"]=d.rss()
t=time.perf_counter(); d.stop(); out["stop_ms"]=round((time.perf_counter()-t)*1000)
print(json.dumps(out,indent=1))
json.dump(out,open(os.path.join(os.path.dirname(__file__),f"m-{tag}.json"),"w"))
if not os.environ.get("KEEP"): shutil.rmtree(W)
