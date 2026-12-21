import subprocess,sys,time,statistics as st,os,json
B=sys.argv[1]; url=sys.argv[2]; n=int(sys.argv[3]) if len(sys.argv)>3 else 300
def run(cmd,inp,env):
    v=[]
    for _ in range(n):
        t=time.perf_counter(); subprocess.run(cmd,input=inp,capture_output=True,env=env); v.append((time.perf_counter()-t)*1000)
    v.sort(); return "p50 %.2f p99 %.2f"%(v[n//2],v[int(n*.99)])
env={"PATH":os.environ["PATH"],"STATE_URL":url}
print("/bin/true",run(["/bin/true"],b"",env))
print("state-hook disabled",run([B+"/state-hook","claude"],b"{}",{**env,"STATE_DISABLE":"1"}))
print("state-hook no daemon",run([B+"/state-hook","claude"],b"{}",{**env,"STATE_URL":"http://127.0.0.1:9"}))
p=json.dumps({"hook_event_name":"PostToolUse","session_id":"hc","cwd":"/tmp","tool_name":"Grep","tool_input":{"pattern":"x"},"tool_response":{}}).encode()
print("state-hook live",run([B+"/state-hook","claude"],p,env))
print("state hook (full binary) live",run([B+"/state","hook","claude"],p,env))
print("state version",run([B+"/state","version"],b"",env))
