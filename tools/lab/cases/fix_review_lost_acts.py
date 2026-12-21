"""In the event logs of finished runs: how often news that asked something ([act], [check]) about a
file was replaced, unheard, by "changed since you read it" (same key), and how often an agent was
told "nothing in it has to change". Usage: fix_review_lost_acts.py FOLDER... (finds state.db below)"""
import json, pathlib, sqlite3, sys
tot = {"asked": 0, "lost": 0, "added": 0}
for root in sys.argv[1:]:
    for db in sorted(pathlib.Path(root).rglob("state.db")):
        if "fix-review" in str(db):
            continue
        try:
            rows = list(sqlite3.connect(f"file:{db}?mode=ro", uri=True).execute("SELECT seq, kind, body FROM events WHERE kind IN ('notified','acked') ORDER BY seq"))
        except sqlite3.Error:
            continue
        open_, n = {}, {"asked": 0, "lost": 0, "added": 0}
        for seq, kind, body in rows:
            b = json.loads(body)
            if kind == "acked":
                open_ = {k: v for k, v in open_.items() if v["id"] not in b["ids"]}
                continue
            x = b["n"]; k = (x["agent"], x["key"])
            if x["kind"] == "contract_changed":
                n["added" if x["key"].startswith("added:") else "asked"] += 1
            old = open_.pop(k, None)
            if old and old["kind"] == "contract_changed" and old["severity"] != "info" and x["kind"] == "changed":
                n["lost"] += 1
                print(f"  {db.relative_to(root)} seq {seq}: {old['severity']} for {x['agent']}: {old['text'][:150]}")
            if x["kind"] != "withdrawn":
                open_[k] = x
        for a in tot: tot[a] += n[a]
        if n["asked"] or n["added"]: print(db.relative_to(root), n)
print("total", tot)
