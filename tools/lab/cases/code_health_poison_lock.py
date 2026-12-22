"""Poisoned daemon: is a held lock still enforced? Which calls still answer?"""
import sys,pathlib,subprocess
sys.path.insert(0,str(pathlib.Path(__file__).resolve().parents[1]))
from labkit import *
out=pathlib.Path(sys.argv[1]); out.mkdir(parents=True,exist_ok=True); repo=out/'repo'; repo.mkdir()
for c in (["git","init","-qb","main"],["git","-c","user.name=t","-c","user.email=t@t","commit","-q","--allow-empty","-m","x"]): subprocess.run(c,cwd=repo,check=True)
(repo/'migrations').mkdir()
ru="Вернуть итог заказа с учётом налога и проверить что экспорт совпадает со счетами для каждого клиента".split()
t=lambda i,n:" ".join(ru[(i*7+k*5)%len(ru)] for k in range(n))
with Daemon(out/'d') as d:
    A=[Session(repo,d.url) for _ in range(9)]
    for i,s in enumerate(A): s.start(t(i,14))
    a=A[0]; P={"kind":"claude","agent":None,"cwd":str(repo),"process":a.process}; P.pop("agent")
    r=rpc(d.url,"claim.acquire",{**P,"resources":["migrations/0001_x.sql"],"reason":"schema"})
    edit=lambda s:s.hook("PreToolUse",tool_name="Write",tool_use_id=uuid.uuid4().hex,tool_input={"file_path":str(repo/'migrations/0001_x.sql'),"content":"x"})
    print("lock granted:",r["granted"],"| another session's edit refused:",bool(edit(A[1])[0]))
    for i,x in enumerate(A[1:],2): rpc(d.url,"claim.acquire",{"kind":"claude","cwd":str(repo),"process":x.process,"resources":[f"migrations/{i:04}_x.sql"],"reason":t(i,6)})
    n=0; big=0
    try:
        for i in range(60):
            rpc(d.url,"task.create",{**P,"title":t(i,12)})
            rpc(d.url,"decision.record",{**P,"title":t(i+3,13),"rationale":"x"})
            rpc(d.url,"memory.remember",{**P,"title":t(i+5,11),"body":t(i,9)+str(i)})
            n+=1
            s=Session(repo,d.url); big=max(big,len(s.start(t(i,14)).encode()))
            rpc(d.url,"agents.list",{})
    except urllib.error.HTTPError as e: print(f"after {n} rounds of a task, a decision and a note (titles of 11-13 words), and {9+n} sessions:",e.code,"longest briefing before that",big)
    print("longest briefing",big); print("the same edit refused now:",bool(edit(A[1])[0]), "| daemon process alive:",d.proc.poll() is None)
    print([l for l in open(out/'d/daemon.log') if 'boundary' in l])
