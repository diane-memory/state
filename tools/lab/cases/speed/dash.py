"""dash.py AGED_DIR TABS [SECONDS] [RATE]: hook latency while TABS dashboard pages are open (same refresh rule as web/index.html:
every log change schedules a load 150 ms later, whether or not the last one is back; a browser keeps 6 connections per host)."""
import sys,os,shutil,json,time,pathlib,random,threading,http.client,collections
sys.path.insert(0,os.path.dirname(__file__))
from daemon import D
src=pathlib.Path(sys.argv[1]); tabs=[int(x) for x in sys.argv[2].split(",")]; SEC=float(sys.argv[3]) if len(sys.argv)>3 else 30; RATE=float(sys.argv[4]) if len(sys.argv)>4 else 4
live=[l.split("\t") for l in open(src/"live.tsv").read().split("\n") if l]; live=[l for l in live if os.path.isdir(l[1])]
files=[f for f in os.listdir(live[0][1]+"/src") if f.endswith(".ts")]
for T in tabs:
    W=src.parent/(f"dash-{src.name}"); shutil.rmtree(W,ignore_errors=True); W.mkdir(); shutil.copytree(src/"data",W/"data")
    d=D(W/"data"); time.sleep(float(os.environ.get("SETTLE","15"))); stop=threading.Event(); loads=[]; bytes_=[0]
    def tab():
        sem=threading.Semaphore(5); key=d.key(); pend=[False]   # one of six connections is the event stream
        def load():
            pend[0]=False; t=time.time()
            def one(m,p):
                with sem:
                    if stop.is_set(): return
                    b=d.rpc(m,p); bytes_[0]+=len(b)
            ts=[threading.Thread(target=one,args=a) for a in (("state.snapshot",{}),("events",{"limit":300}))]; [x.start() for x in ts]; [x.join() for x in ts]; loads.append(time.time()-t)
        h=http.client.HTTPConnection("127.0.0.1",d.port,timeout=60); h.request("GET","/v1/stream"); r=h.getresponse()
        while not stop.is_set():
            l=r.fp.readline()
            if l.startswith(b"data") and not pend[0]: pend[0]=True; threading.Timer(.15,load).start()
    for _ in range(T): threading.Thread(target=tab,daemon=True).start()
    rng=random.Random(3); lat=[]; lock=threading.Lock(); c0=d.cpu(); t0=time.time()
    def agent(k):
        s=live[k%len(live)]; r=random.Random(k)
        while time.time()-t0<SEC:
            time.sleep(r.expovariate(RATE/12))
            f=f"{s[1]}/src/{r.choice(files)}"; w=r.random()<.35; t=time.time()
            base={"session_id":s[0],"cwd":s[1],"tool_input":{"file_path":f}}
            if w: d.hook({**base,"hook_event_name":"PreToolUse","tool_name":"Edit"}); lat.append(time.time()-t); open(f,"a").write("//x\n"); t=time.time()
            d.hook({**base,"hook_event_name":"PostToolUse","tool_name":"Edit" if w else "Read","tool_response":{}}); lat.append(time.time()-t)
    if os.environ.get("LOCKTEST"):
        import subprocess
        A,Bg=live[0],next(l for l in live if l[1]!=live[0][1]); B=os.environ.get("STATE_LAB_BIN",os.environ["STATE_LAB_BIN"])
        print("lock:",json.loads(d.rpc("claim.acquire",{"agent":A[2],"cwd":A[1],"resources":["package-lock.json"],"mode":"exclusive","reason":"dependency upgrade"}))["result"].get("granted"))
        def locktest():
            ok=[0,0]; ms=[]
            while time.time()-t0<SEC:
                t=time.time(); o=subprocess.run([B+"/state-hook","claude"],input=json.dumps({"hook_event_name":"PreToolUse","session_id":Bg[0],"cwd":Bg[1],"tool_name":"Write","tool_input":{"file_path":Bg[1]+"/package-lock.json","content":"{}"}}),capture_output=True,text=True,env={"STATE_URL":d.url,"PATH":os.environ["PATH"]}).stdout
                ms.append(time.time()-t); ok['"deny"' in o]+=1; time.sleep(.7)
            ms.sort(); print(f"   edits of a file another agent locked: refused {ok[1]}, LET THROUGH {ok[0]}; the hook took p50 {ms[len(ms)//2]*1000:.0f} ms, max {ms[-1]*1000:.0f}",flush=True)
        threading.Thread(target=locktest).start()
    th=[threading.Thread(target=agent,args=(k,)) for k in range(12)]; [x.start() for x in th]; [x.join() for x in th]
    c1=d.cpu(); el=time.time()-t0; stop.set(); lat.sort(); n=len(lat); q=lambda p:lat[int((n-1)*p)]*1000
    print(f"{src.name} tabs={T}: hooks n={n} p50 {q(.5):.1f} ms p90 {q(.9):.0f} p99 {q(.99):.0f} max {q(1):.0f}; over 1.5 s (hook gives up): {sum(x>1.5 for x in lat)} ({100*sum(x>1.5 for x in lat)/n:.0f}%); page loads {len(loads)} avg {sum(loads)/max(1,len(loads)):.2f} s, {bytes_[0]/1e6/el:.1f} MB/s; daemon cpu {100*(c1['self']-c0['self'])/el:.0f}%",flush=True)
    d.p.kill(); d.p.wait(); shutil.rmtree(W)
