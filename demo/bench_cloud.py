#!/usr/bin/env python3
"""Load test for cloud mode: N agents hammer edge A with hook calls (prompts with lots of text,
reads, shell commands), while we watch how fast the steps reach the cloud and edge B.

  KEEP=1 demo/cloud.sh &   then   demo/bench_cloud.py [agents] [calls_per_agent]
"""
import http.client, json, sys, threading, time, statistics, os

AG = int(sys.argv[1]) if len(sys.argv) > 1 else 20
N = int(sys.argv[2]) if len(sys.argv) > 2 else 200
A, B, C = ("127.0.0.1", 17771), ("127.0.0.1", 17772), ("127.0.0.1", 18080)
ADMIN = [l.split()[1] for l in open("/tmp/state-cloud-demo/init.txt") if l.startswith("admin")][0]
WT = "/tmp/state-cloud-demo/repo/laptop/shop-auth"
TEXT = ("Refactor the session layer so tokens rotate every hour; keep the public API stable, " * 40)  # ~3.4 KB

def conn(hp): return http.client.HTTPConnection(*hp, timeout=10)

def version(hp, path, body=None, auth=None):
    c = conn(hp)
    h = {"content-type": "application/json", "x-state": "1"}
    if auth: h["authorization"] = "Bearer " + auth
    if body is None: c.request("GET", path, headers=h)
    else: c.request("POST", path, body=json.dumps(body), headers=h)
    d = json.loads(c.getresponse().read())
    return d

def cloud_version():
    d = version(C, "/w/demo/v1/rpc", {"method": "metrics", "params": {}}, ADMIN)
    return d["result"]["events_total"]

def edge_version(hp): return version(hp, "/v1/health")["version"]

lat = []
lock = threading.Lock()
def agent(i):
    c = conn(A)
    sid = f"bench-{i:03d}-session"
    mine = []
    for k in range(N):
        if k == 0: ev = {"hook_event_name": "SessionStart", "source": "startup"}
        elif k % 10 == 1: ev = {"hook_event_name": "UserPromptSubmit", "prompt": f"[{i}/{k}] " + TEXT}
        elif k % 3 == 0: ev = {"hook_event_name": "PostToolUse", "tool_name": "Read", "tool_use_id": f"r{k}", "tool_input": {"file_path": f"{WT}/server/auth.ts"}, "tool_response": {"content": TEXT[:800]}}
        else: ev = {"hook_event_name": "PostToolUse", "tool_name": "Bash", "tool_use_id": f"b{k}", "tool_input": {"command": f"npm test -- --grep case{k}"}, "tool_response": {"stdout": TEXT[:1500], "exit_code": 0}}
        body = json.dumps({"session_id": sid, "cwd": WT, "transcript_path": "", **ev})
        t = time.perf_counter()
        c.request("POST", "/v1/hook/claude", body=body, headers={"content-type": "application/json"})
        c.getresponse().read()
        mine.append((time.perf_counter() - t) * 1000)
    with lock: lat.extend(mine)

v0c, v0b = cloud_version(), edge_version(B)
t0 = time.perf_counter()
ths = [threading.Thread(target=agent, args=(i,)) for i in range(AG)]
for t in ths: t.start()
for t in ths: t.join()
t_sent = time.perf_counter() - t0
# wait until the cloud stops moving, then until edge B has all of it
last, still = cloud_version(), 0
while still < 3:
    time.sleep(0.05); v = cloud_version()
    still = still + 1 if v == last else 0; last = v
t_cloud = time.perf_counter() - t0 - 0.15
while edge_version(B) < last: time.sleep(0.005)
t_b = time.perf_counter() - t0
lat.sort()
q = lambda p: lat[min(len(lat) - 1, int(len(lat) * p))]
calls = AG * N
print(f"{AG} agents × {N} hook calls = {calls} calls, {sum(len(TEXT) for _ in range(calls//10))/1e6:.1f}+ MB of prompt text")
print(f"  hook latency at the edge: p50 {q(.5):.2f} ms  p99 {q(.99):.2f} ms  max {lat[-1]:.1f} ms")
print(f"  sent in {t_sent:.2f} s = {calls/t_sent:,.0f} calls/s")
print(f"  cloud log +{last - v0c} events, settled after {t_cloud:.2f} s")
print(f"  edge B replica had all of it {t_b:.2f} s after the start")

# propagation: one step on edge A → visible in edge B's replica
ca, probe = conn(A), []
for k in range(40):
    vb = edge_version(B)
    body = json.dumps({"session_id": "probe-session", "cwd": WT, "transcript_path": "", "hook_event_name": "UserPromptSubmit", "prompt": f"probe {k}: rename the session cookie"})
    t = time.perf_counter()
    ca.request("POST", "/v1/hook/claude", body=body, headers={"content-type": "application/json"}); ca.getresponse().read()
    while edge_version(B) <= vb:
        if time.perf_counter() - t > 3: break
    probe.append((time.perf_counter() - t) * 1000)
    time.sleep(0.02)
probe.sort()
print(f"  edge A → cloud → edge B: p50 {probe[len(probe)//2]:.1f} ms  p90 {probe[int(len(probe)*.9)]:.1f} ms  max {probe[-1]:.1f} ms")
