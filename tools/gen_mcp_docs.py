#!/usr/bin/env python3
"""Regenerate docs/mcp.md from what the binary itself answers to tools/list in each MCP mode.
   python3 tools/gen_mcp_docs.py [path/to/state]"""
import json, subprocess, sys, os
BIN = sys.argv[1] if len(sys.argv) > 1 else os.path.join(os.path.dirname(__file__), "..", "target", "release", "state")
INIT = {"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "docs", "version": "0"}}}
LIST = {"jsonrpc": "2.0", "id": 1, "method": "tools/list"}

def tools(mode):
    out = subprocess.run([BIN, "mcp", mode], input=json.dumps(INIT) + "\n" + json.dumps(LIST) + "\n", capture_output=True, text=True,
                         env={**os.environ, "STATE_URL": "http://127.0.0.1:1"}, timeout=10).stdout
    for line in out.splitlines():
        msg = json.loads(line)
        if msg.get("id") == 1:
            return msg["result"]["tools"]
    raise SystemExit(f"no tools/list answer from `state mcp {mode}`")

def ptype(p):
    t = p.get("type", "")
    if t == "array":
        t = f"{p.get('items', {}).get('type', 'any')}[]"
    if "enum" in p:
        t += " (" + " | ".join(str(e) for e in p["enum"]) + ")"
    return t or "any"

def cell(s):
    return " ".join(str(s or "").split()).replace("|", "\\|")

worker, operator = tools("claude"), tools("operator")
names = {t["name"] for t in worker}
lines = ["# MCP reference", "",
         "Every tool the `state` MCP server offers, generated from the binary (`python3 tools/gen_mcp_docs.py`).",
         "Working agents get the first group (`state mcp claude`, `state mcp codex`, or the remote endpoint",
         "`/w/<workspace>/mcp`). Your own agent as operator (`state mcp operator`) or a supervisor",
         "(`state mcp supervisor`) gets both groups. Every reply also carries the news that concerns the caller.",
         "Parameter names agents guess (`message`, `files`, …) are understood; what a tool does not take is named",
         "in the reply. `format: \"json\"` in any call answers with the raw JSON result, for scripts.",
         "See [Agents](agents.md) and [Your agent as operator](operator.md).", ""]
def section(title, ts):
    lines.extend([f"## {title}", ""])
    for t in ts:
        lines.extend([f"### `{t['name']}`", "", cell(t.get("description", "")), ""])
        props = t.get("inputSchema", {}).get("properties", {}) or {}
        req = set(t.get("inputSchema", {}).get("required", []) or [])
        if props:
            lines.extend(["| parameter | type | required | meaning |", "|---|---|---|---|"])
            for n, p in props.items():
                lines.append(f"| `{n}` | {cell(ptype(p))} | {'yes' if n in req else ''} | {cell(p.get('description', ''))} |")
            lines.append("")
        else:
            lines.extend(["No parameters.", ""])
section("Tools for every agent", worker)
section("Operator and supervisor tools", [t for t in operator if t["name"] not in names])
path = os.path.join(os.path.dirname(__file__), "..", "docs", "mcp.md")
open(path, "w").write("\n".join(lines))
print(f"wrote {os.path.normpath(path)}: {len(worker)} + {len(operator) - len(worker)} tools")
