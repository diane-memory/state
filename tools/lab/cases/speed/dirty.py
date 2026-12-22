"""dirty.py N: N untracked files that .gitignore does not cover; then 20 edits, one a second. How big is the log, what does it cost?"""
import sys,os,subprocess,time,shutil,pathlib,json,sqlite3
sys.path.insert(0,os.path.dirname(__file__))
from daemon import D
B=os.environ["STATE_LAB_BIN"]
for N in map(int,sys.argv[1:]):
    W=pathlib.Path(f"/dev/shm/speed-lab/dirty-{N}"); shutil.rmtree(W,ignore_errors=True); W.mkdir()
    subprocess.run([B+"/state","bench","swarm","--setup",str(W/"repo"),"--files","200"],stdout=subprocess.DEVNULL)
    for i in range(N):
        p=W/f"repo/out/run{i%50}"; p.mkdir(parents=True,exist_ok=True); (p/f"result-{i}.json").write_text(f'{{"i":{i}}}')
    d=D(W/"data",log=W/"log"); s={"session_id":"s0","cwd":str(W/"repo")}
    d.hook({**s,"hook_event_name":"SessionStart"}); time.sleep(8)
    q=lambda: sqlite3.connect(f"file:{W}/data/state.db?mode=ro",uri=True).execute("select count(*),sum(length(body)),max(length(body)) from events where kind='worktree_state'").fetchone()
    a=q(); c0=d.cpu(); t0=time.time(); 
    m0=json.loads(d.rpc("metrics"))["result"]
    for i in range(20):
        f=str(W/f"repo/src/m{i%4}.ts"); open(f,"a").write(f"//{i}\n")
        d.hook({**s,"hook_event_name":"PostToolUse","tool_name":"Edit","tool_input":{"file_path":f},"tool_response":{}}); time.sleep(1)
    time.sleep(3); b=q(); c1=d.cpu(); el=time.time()-t0; m1=json.loads(d.rpc("metrics"))["result"]
    k=sqlite3.connect(f"file:{W}/data/state.db?mode=ro",uri=True).execute("select kind,count(*),sum(length(body)) from events group by kind order by 3 desc limit 4").fetchall()
    t=time.perf_counter(); snap=d.rpc("state.snapshot"); st=(time.perf_counter()-t)*1000
    print(f"{N} untracked: 20 edits -> {b[0]-a[0]} worktree_state events, {(b[1]-a[1])/1e6:.2f} MB (largest {b[2]/1e3:.0f} KB); top kinds {k}; dashboard {len(snap)/1e3:.0f} KB in {st:.0f} ms; cpu daemon {100*(c1['self']-c0['self'])/el:.0f}% git {100*(c1['children']-c0['children'])/el:.0f}%, scans {m1['git_scans']-m0['git_scans']}",flush=True)
    d.stop(); shutil.rmtree(W)
