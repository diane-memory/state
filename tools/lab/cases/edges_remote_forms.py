"""Which spellings of one remote give one project id. No daemon needed beyond a local one."""
import json
from edges_stand import *
d = fresh("forms"); o = origin(d / "git"); D = Daemon(d / "local"); out = {}
forms = ["git@github.com:acme/shop.git", "https://github.com/acme/shop", "https://github.com/acme/shop.git/", "ssh://git@github.com/acme/shop.git", "ssh://git@github.com:22/acme/shop.git", "https://user:pw@github.com/acme/shop.git", "git@github.com:Acme/Shop.git", "https://www.github.com/acme/shop.git", "ssh://git@ssh.github.com:443/acme/shop.git", "git@github-work:acme/shop.git", "gh:acme/shop.git", "git@github.com:/acme/shop.git", "git@gitlab.com:2048/shop.git", "https://gitlab.com/2048/shop.git"]
try:
    for i, u in enumerate(forms):
        k = clone(o, d / f"c{i}/shop", u)
        Session(k, D.url).start("x")
        out[u] = next(a["repo"] for a in D.human("agents.list") if f"/c{i}/" in a["cwd"])
    # a fork: origin is the fork, upstream the shared repository
    k = clone(o, d / "fork/shop", "git@github.com:me/shop.git"); sh(k, "git", "remote", "add", "upstream", "git@github.com:acme/shop.git")
    Session(k, D.url).start("x"); out["fork, upstream=acme/shop"] = next(a["repo"] for a in D.human("agents.list") if "/fork/" in a["cwd"])
    k = clone(o, d / "ren/shop"); sh(k, "git", "remote", "rename", "origin", "gh"); Session(k, D.url).start("x"); out["the remote is not called origin"] = next(a["repo"] for a in D.human("agents.list") if "/ren/" in a["cwd"])
finally: D.stop()
print(json.dumps(out, indent=1))
