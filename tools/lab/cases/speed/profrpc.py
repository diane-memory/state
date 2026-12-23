"""profrpc.py AGED BIN 'METHOD' 'PARAMS' N: call a method in a loop while sampling its stacks"""
import sys,os,shutil,json,time,pathlib,threading,subprocess
sys.path.insert(0,os.path.dirname(__file__))
from daemon import D
src=pathlib.Path(sys.argv[1]); W=src.parent/f"prof-{os.getpid()}"; W.mkdir(); shutil.copytree(src/"data",W/"data")
d=D(W/"data",bin=sys.argv[2]); time.sleep(5); live=open(src/"live.tsv").read().split("\n")[0].split("\t")
p=json.loads(sys.argv[4].replace("@A",live[2])); stop=[0]; ts=[]
def loop():
    while not stop[0]: t=time.time(); d.rpc(sys.argv[3],p,op="agent" not in p); ts.append(time.time()-t)
t=threading.Thread(target=loop); t.start(); time.sleep(.5)
o=subprocess.run([os.path.dirname(os.path.abspath(__file__))+"/sample.sh",str(d.p.pid),sys.argv[5]],capture_output=True,text=True).stdout; stop[0]=1
open("/dev/shm/speed-lab/o-%d.txt"%os.getpid()+"","w").write(o); print(subprocess.run(["python3",os.path.dirname(os.path.abspath(__file__))+"/prof.py","/dev/shm/speed-lab/o-%d.txt"%os.getpid()+"","state::(view|rpc)::"],capture_output=True,text=True).stdout)
t.join(); d.p.kill(); d.p.wait(); shutil.rmtree(W)
