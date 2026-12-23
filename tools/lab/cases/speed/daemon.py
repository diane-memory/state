"""serve a data dir on a private port; prints start time; helpers"""
import sys,os,pathlib,subprocess,time,urllib.request,json,socket,signal
sys.path.insert(0,str(pathlib.Path(__file__).resolve().parents[2]))
pathlib.Path("/dev/shm/speed-lab").mkdir(exist_ok=True)
import labkit
class D:
    def __init__(s,data,env=None,bin=None,log="/dev/null",wait=120):
        s.port=labkit.free_port(); s.url=f"http://127.0.0.1:{s.port}"; s.data=pathlib.Path(data)
        home=s.data.parent/"home-daemon"; home.mkdir(exist_ok=True)
        e=labkit.clean_env(HOME=home,STATE_DIR=data,STATE_ADDR=f"127.0.0.1:{s.port}",**(env or {}))
        s.bin=bin or os.environ["STATE_LAB_BIN"]
        t=time.perf_counter()
        s.p=subprocess.Popen([s.bin+"/state","serve"],env=e,stdout=open(log,"a"),stderr=subprocess.STDOUT,start_new_session=True)
        while True:
            try: urllib.request.urlopen(s.url+"/v1/health",timeout=5).read(); break
            except OSError:
                if time.perf_counter()-t>wait: raise
                time.sleep(0.005)
        s.start_ms=(time.perf_counter()-t)*1000
    def rss(s):
        return {l.split(":")[0]:int(l.split()[1])//1024 for l in open(f"/proc/{s.p.pid}/status") if l.startswith(("VmRSS","VmHWM"))}
    def cpu(s):
        f=open(f"/proc/{s.p.pid}/stat").read().rsplit(")",1)[1].split(); hz=os.sysconf("SC_CLK_TCK")
        return dict(self=(int(f[11])+int(f[12]))/hz,children=(int(f[13])+int(f[14]))/hz)
    def key(s): return (s.data/"operator.token").read_text().strip()
    def rpc(s,m,p=None,op=True,timeout=120):
        h={"x-state-operator":s.key()} if op else {}
        q=dict(p or {})
        if op and "kind" not in q and "agent" not in q: q["kind"]="human"
        req=urllib.request.Request(s.url+"/v1/rpc",data=json.dumps({"method":m,"params":q}).encode(),headers={"content-type":"application/json","x-state":"1",**h})
        with urllib.request.urlopen(req,timeout=timeout) as r: b=r.read()
        return b
    def hook(s,payload):
        req=urllib.request.Request(s.url+"/v1/hook/claude",data=json.dumps(payload).encode(),headers={"content-type":"application/json"})
        with urllib.request.urlopen(req,timeout=60) as r: return r.read()
    def stop(s):
        if s.p.poll() is None: s.p.send_signal(signal.SIGTERM); s.p.wait(60)
