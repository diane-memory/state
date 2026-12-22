#!/usr/bin/env python3
"""Check a server against the State protocol (spec/), over HTTP only.

    python3 conformance/run.py --url http://127.0.0.1:7777 --operator-key-file ~/.local/share/state/operator.token
    python3 conformance/run.py --url https://host/w/team --token st_... [--other-token st_...]

Reports PASS, FAIL, SKIP or NOT COVERED for every requirement id in spec/, and exits 1 if any
requirement failed. Python 3.8+ standard library only.
"""
import argparse
import json
import os
import re
import sys
import time
import traceback
import urllib.parse

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

from stateconf import core  # noqa: E402
from stateconf import checks_hooks, checks_locks, checks_log, checks_remote, checks_transport, checks_work  # noqa: E402,F401
from stateconf.schema import Schemas  # noqa: E402

VERSION = "0.1"
REQ = re.compile(r"(?m)^\s*- \*\*\[((?:(?:LOG|ID|RES|LOCK|HTTP|RPC|MCP|HOOK|EDGE|G-[A-Z]+|M-[A-Z]+)-|AUTH-[LCW])\d+)\]\*\*")
ORDER = ["LOG", "ID", "RES", "LOCK", "HTTP", "AUTH", "RPC", "MCP", "HOOK", "EDGE", "M", "G"]


def requirements(spec):
    """Every requirement id defined in the spec, with the file that defines it."""
    out = {}
    for name in ["protocol.md", "methods.md", "events.md"]:
        path = os.path.join(spec, name)
        if not os.path.exists(path):
            continue
        with open(path) as f:
            for m in REQ.finditer(f.read()):
                # two requirements under one id: a check of the one would count for the other
                if m.group(1) in out:
                    sys.exit(f"{path}: [{m.group(1)}] is defined twice")
                out[m.group(1)] = name
    return out


def sort_key(rid):
    head = rid.split("-")[0]
    m = re.match(r"(.*?)(\d+)$", rid)
    return (ORDER.index(head) if head in ORDER else 99, m.group(1), int(m.group(2)))


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--url", required=True, help="the server: http://host:port (local) or https://host/w/<workspace> (cloud)")
    ap.add_argument("--profile", choices=["local", "cloud"], help="default: cloud when the URL has /w/<workspace>")
    ap.add_argument("--operator-key", help="local: the operator key")
    ap.add_argument("--operator-key-file", help="local: a file holding the operator key")
    ap.add_argument("--token", help="cloud: an admin token of the workspace")
    ap.add_argument("--token-file", help="cloud: a file holding an admin token")
    ap.add_argument("--other-token", help="cloud: a token of another workspace (AUTH-C1)")
    ap.add_argument("--restart-cmd", help="a shell command that restarts the server on the same data (G-REPLAY-1)")
    ap.add_argument("--shared-fs", dest="shared_fs", action="store_true", default=None, help="the server reads this machine's files (default: yes for a local server on localhost)")
    ap.add_argument("--no-shared-fs", dest="shared_fs", action="store_false")
    ap.add_argument("--skip-slow", action="store_true", help="skip checks that wait for a lease to run out (~35 s)")
    ap.add_argument("--only", help="comma-separated requirement ids or check names")
    ap.add_argument("--spec", default=os.path.join(os.path.dirname(HERE), "spec"), help="the spec folder (default: ../spec)")
    ap.add_argument("--json", help="write the report as JSON to this file")
    ap.add_argument("--version", default=VERSION, help="the protocol version to check (only 0.1 exists)")
    ap.add_argument("-v", "--verbose", action="store_true", help="print each check as it runs, and tracebacks")
    cfg = ap.parse_args()

    if cfg.version != VERSION:
        sys.exit(f"this suite checks protocol {VERSION}, not {cfg.version}")
    cfg.profile = cfg.profile or ("cloud" if "/w/" in cfg.url else "local")
    if cfg.operator_key_file and not cfg.operator_key:
        cfg.operator_key = open(os.path.expanduser(cfg.operator_key_file)).read().strip()
    if cfg.token_file and not cfg.token:
        cfg.token = open(os.path.expanduser(cfg.token_file)).read().strip()
    if cfg.profile == "cloud" and not cfg.token:
        sys.exit("a cloud workspace needs --token (an admin token)")
    if cfg.shared_fs is None:
        host = urllib.parse.urlparse(cfg.url).hostname
        cfg.shared_fs = cfg.profile == "local" and host in ("127.0.0.1", "localhost", "::1")
    cfg.restart = bool(cfg.restart_cmd)

    srv = core.Server(cfg)
    srv.schemas = Schemas(os.path.join(cfg.spec, "schemas"))
    if not srv.wait_up(10):
        sys.exit(f"no server answers at {cfg.url}")

    reqs = requirements(cfg.spec)
    only = set(x.strip() for x in cfg.only.split(",")) if cfg.only else None
    results = []  # (check, status, message, seconds)
    t0 = time.time()
    for c in core.CHECKS:
        if only and c["name"] not in only and not (only & set(c["reqs"])):
            continue
        why = None
        if cfg.profile not in c["profiles"]:
            why = f"{'/'.join(c['profiles'])} only"
        elif c["slow"] and cfg.skip_slow:
            why = "slow (--skip-slow)"
        else:
            for n in c["needs"]:
                if not getattr(cfg, n, None):
                    why = {"restart": "needs --restart-cmd", "shared_fs": "needs --shared-fs"}.get(n, f"needs {n}")
        if why:
            results.append((c, "SKIP", why, 0.0))
            continue
        if cfg.verbose:
            print(f"… {c['name']}", file=sys.stderr, flush=True)
        s = time.time()
        try:
            c["fn"](srv)
            results.append((c, "PASS", "", time.time() - s))
        except core.Skip as e:
            results.append((c, "SKIP", str(e), time.time() - s))
        except core.Fail as e:
            results.append((c, "FAIL", str(e), time.time() - s))
        except Exception as e:  # noqa: BLE001 - an error in a check is a failure of that check
            msg = f"{type(e).__name__}: {e}"
            if cfg.verbose:
                msg += "\n" + traceback.format_exc()
            results.append((c, "FAIL", msg, time.time() - s))

    # [RPC-5]: every result the suite received validates against its method's schema
    bad_results = [x for x in srv.schema_errors if x[1] != "params"]
    bad_params = [x for x in srv.schema_errors if x[1] == "params"]
    if not only or "RPC-5" in only:
        schema_check = {"name": "results_validate", "reqs": ["RPC-5"], "doc": ""}
        if bad_results:
            seen = {}
            for m, where, errs in bad_results:
                seen.setdefault((m, where), errs)
            msg = "; ".join(f"{m} {w}: {e[0]}" for (m, w), e in list(seen.items())[:8])
            results.append((schema_check, "FAIL", msg, 0.0))
        else:
            results.append((schema_check, "PASS", "", 0.0))

    # per requirement
    by_req = {r: [] for r in reqs}
    for c, status, msg, _ in results:
        for r in c["reqs"]:
            by_req.setdefault(r, []).append((c["name"], status, msg))
    report = {}
    for r, rs in by_req.items():
        st = [s for _, s, _ in rs]
        if not rs:
            status = "NOT COVERED"
        elif "FAIL" in st:
            status = "FAIL"
        elif "PASS" in st:
            status = "PASS"
        else:
            status = "SKIP"
        report[r] = {"status": status, "defined_in": reqs.get(r, "?"), "checks": [{"check": n, "status": s, "message": m} for n, s, m in rs]}

    width = max(len(r) for r in report)
    print(f"State protocol {VERSION} conformance — {cfg.url} ({cfg.profile})\n")
    for r in sorted(report, key=sort_key):
        x = report[r]
        line = f"{r:<{width}}  {x['status']}"
        notes = [f"{c['check']}: {c['message']}" for c in x["checks"] if c["status"] in ("FAIL", "SKIP") and c["message"]]
        if x["status"] == "FAIL":
            notes = [f"{c['check']}: {c['message']}" for c in x["checks"] if c["status"] == "FAIL"]
        if notes:
            line += "  — " + notes[0].splitlines()[0][:300]
        print(line)
        for n in notes[1:]:
            print(" " * (width + 2) + "  — " + n.splitlines()[0][:300])
    counts = {}
    for x in report.values():
        counts[x["status"]] = counts.get(x["status"], 0) + 1
    checks = {}
    for _, s, _, _ in results:
        checks[s] = checks.get(s, 0) + 1
    print(f"\nrequirements: " + ", ".join(f"{counts.get(k, 0)} {k.lower()}" for k in ["PASS", "FAIL", "SKIP", "NOT COVERED"]))
    print(f"checks: " + ", ".join(f"{checks.get(k, 0)} {k.lower()}" for k in ["PASS", "FAIL", "SKIP"]) + f" in {time.time() - t0:.0f} s")
    if bad_params:
        print(f"note: the suite sent {len(bad_params)} calls whose params do not match the schemas (a suite or schema bug): " + "; ".join(f"{m}: {e[0]}" for m, _, e in bad_params[:3]))
    if cfg.json:
        with open(cfg.json, "w") as f:
            json.dump({"version": VERSION, "url": cfg.url, "profile": cfg.profile, "requirements": report, "counts": counts}, f, indent=2)
    sys.exit(1 if counts.get("FAIL") else 0)


if __name__ == "__main__":
    main()
