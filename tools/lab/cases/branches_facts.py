"""Is what State says about other branches true and complete? Free: the agents are scripts that go
through State's real hooks, each in its own worktree of the shop in branches.py.

  STATE_LAB_BIN=... python3 tools/lab/cases/branches_facts.py --out DIR

One line per fact, then a JSON scorecard {fact: true|false}."""
import argparse
import json
import pathlib
import sys
import time

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import branches as b
from labkit import BIN, Daemon, Session

a = argparse.ArgumentParser()
a.add_argument("--out", required=True)
W = pathlib.Path(a.parse_args().out).resolve()
results = {}


class Stand:
    """A fresh repository, one worktree and one session per name, one daemon."""

    def __init__(self, fact, *names):
        self.fact, self.root = fact, W / fact
        self.repo = self.root / "repo"
        self.repo.mkdir(parents=True)
        b.seed(self.repo)
        self.wt = {n: self.root / "wt" / n for n in names}
        for n, p in self.wt.items():
            b.git(self.repo, "worktree", "add", "-qb", n, str(p))

    def __enter__(self):
        self.d = Daemon(self.root / "daemon")
        self.s = {n: Session(p, self.d.url) for n, p in self.wt.items()}
        for n, s in self.s.items():
            s.start(f"Work on {n}.")
        return self

    def __exit__(self, *_):
        self.d.stop()

    def commit(self, n):
        self.s[n].sh("git add -A; git -c user.name=lab -c user.email=lab@example.invalid commit -qm work")

    def told(self, n):
        """API news State raised for this agent, delivered or not."""
        self.s[n].mcp("state_sync")
        return [x["text"] for x in b.what_state_said(self.d, {str(p): k for k, p in self.wt.items()}) if x["to"] == n and x["kind"] == "contract_changed"]

    def verdict(self, good, saw):
        results[self.fact] = bool(good)
        print(f"{'ok  ' if good else 'FAIL'} {self.fact}: {saw}")


def change(s, name, *paths):
    for path, old, new in b.CHANGES[name]:
        if path in paths:
            s.edit(path, old, new)


ROUTE = '\n\n@app.get("/api/{0}")\ndef {0}(query):\n    return 200, "{0}"\n'
LAST = "    return 200, [order_json(o) for o in store.list_orders(user_id)]\n"

# `from shop import store` is a dependency on shop/store.py, though shop/__init__.py exists
with Stand("import_of_a_module_from_a_package", "paging", "user") as t:
    t.s["user"].write("shop/report.py", "from shop import store\n\n\ndef n():\n    return len(store.list_orders())\n")
    change(t.s["paging"], "paging", "shop/store.py")
    t.verdict(any("list_orders" in x for x in t.told("user")), t.told("user"))

# two branches change one file: whoever opens it later hears of both
with Stand("both_branches_that_changed_a_file", "cents", "paging", "user") as t:
    change(t.s["cents"], "cents", "shop/models.py")
    change(t.s["paging"], "paging", "shop/models.py")
    t.s["user"].read("shop/models.py")
    news = " ".join(t.told("user"))
    t.verdict("total_cents" in news and "class Page" in news, t.told("user"))

# a change made in two edits is told in full to an agent who heard of the first (K3)
with Stand("a_change_made_in_two_edits", "cents", "user") as t:
    t.s["user"].read("shop/models.py")
    change(t.s["cents"], "cents", "shop/models.py")
    t.verdict("total_cents" in " ".join(t.told("user")), t.told("user"))

# two branches each add a route: neither removed the other's
with Stand("nobody_removed_what_only_i_have", "one", "two") as t:
    for n in ("one", "two"):
        t.s[n].read("shop/api.py")
        t.s[n].edit("shop/api.py", LAST, LAST + ROUTE.format(n))
    t.verdict(not any("removed" in x for x in t.told("one") + t.told("two")), [x for x in t.told("one") + t.told("two") if "removed" in x])

# a branch that is merged into mine is not "not merged into yours"
with Stand("a_merged_branch_is_merged", "cents", "paging", "user") as t:
    for n in ("cents", "paging"):
        change(t.s[n], n, "shop/models.py")
        t.commit(n)
    t.s["user"].sh("git -c user.name=lab -c user.email=lab@example.invalid merge -q --no-edit cents; git -c user.name=lab -c user.email=lab@example.invalid merge -q --no-edit paging")
    time.sleep(4)
    t.s["user"].read("shop/models.py")
    t.s["user"].read("shop/store.py")
    both = b.git(t.wt["user"], "branch", "--format=%(refname:short)", "--merged", "HEAD").split()
    t.verdict({"cents", "paging"} <= set(both) and not any("not merged" in x for x in t.told("user")), t.told("user"))

# the answer of a route changed: whoever calls it hears of it
with Stand("the_answer_of_a_route", "paging", "user") as t:
    t.s["user"].write("shop/dashboard.py", 'from shop.client import client\n\n\ndef n():\n    return len(client.get("/api/orders"))\n')
    change(t.s["paging"], "paging", "shop/api.py")
    t.verdict(t.told("user"), t.told("user"))

# the check of a dependent file works for a field of a Python record
with Stand("a_python_field_can_be_checked", "cents", "user") as t:
    t.s["user"].write("shop/x.py", "from shop.models import Order\n\n\ndef total(o: Order):\n    return o.total\n")
    change(t.s["cents"], "cents", "shop/models.py")
    t.s["user"].edit("shop/x.py", "o.total\n", "o.total_cents\n")
    seen = [e[4]["verdict"] + ": " + e[4]["evidence"] for e in t.d.events() if e[2] == "conflict_checked"]
    t.verdict(any(x.startswith("ok") for x in seen), seen)

print(json.dumps({"bin": str(BIN), "true": sum(results.values()), "of": len(results), **results}))
