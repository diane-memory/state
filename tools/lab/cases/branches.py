"""Long branches: six agents, each in its own worktree and branch, nobody pushes. `cents` renames
fields and changes a function, `paging` changes a signature and a route's answer; four features are
built on the old API meanwhile. Then every branch is merged in a fixed order and hidden checks run,
on each branch alone (did it work before the merge?) and on the merged tree (does it still?).

  STATE_LAB_BIN=... tools/lab/withkeys python3 tools/lab/cases/branches.py --arm state|none --out DIR
      [--only invoice,report]   some of the agents (a smoke test)
      [--scripted]              cents and paging are played by a script, with the reference change,
                                before the features start: free, and the same news in every run
      [--ready]                 the agents are told that nobody repairs anything after the merge
      [--integrator]            after the merge and its checks, one capped agent repairs the merged tree
                                (the same job in both arms), and the checks run once more
      [--budget 0.04] [--gap 25]   dollars per agent; seconds the features start after the changes

Textual conflicts are settled mechanically: keep ours, then add the lines of theirs that are new.
Prints one JSON scorecard (also in DIR/score.json); DIR/told.txt has all State said, DIR/conf/logs
the transcripts, DIR/wt the branches, DIR/repo the merged tree. Reference for the checks: --self-test.
"""
import argparse
import json
import pathlib
import re
import subprocess
import sys
import time

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))
from labkit import BIN, Claude, Daemon, Ledger, Session, claude_config, run_all

SEED = {
    "README.md": """# shop
A small shop API, Python standard library only. Tests: `python3 -m unittest`. Routes are in
`shop/api.py`: add imports one per line under the others, and a new route at the end of the file.
""",
    "shop/__init__.py": "", "tests/__init__.py": "",
    "shop/models.py": '''"""The records of the shop."""
from dataclasses import dataclass


@dataclass
class User:
    id: int
    name: str


@dataclass
class Product:
    id: int
    name: str
    price: float


@dataclass
class Order:
    id: int
    user_id: int
    lines: list[tuple[int, int]]  # (product id, quantity)
    total: float
    status: str = "new"  # new, paid or cancelled
''',
    "shop/money.py": '''"""How money is shown."""


def format_price(amount: float) -> str:
    """12.5 -> "$12.50" """
    return f"${amount:,.2f}"
''',
    "shop/store.py": '''"""What is stored, in memory."""
from shop.models import Order, Product, User

_users = {1: User(1, "Ann"), 2: User(2, "Bo"), 3: User(3, "Cy")}
_products = {1: Product(1, "Pen", 1.25), 2: Product(2, "Mug", 8.5), 3: Product(3, "Bag", 40.0)}
_orders: dict[int, Order] = {}


def get_user(user_id: int) -> User:
    return _users[user_id]


def list_products() -> list[Product]:
    return list(_products.values())


def get_product(product_id: int) -> Product:
    return _products[product_id]


def add_order(user_id: int, lines: list[tuple[int, int]], status: str = "new") -> Order:
    total = sum(_products[p].price * n for p, n in lines)
    order = Order(len(_orders) + 1, user_id, lines, total, status)
    _orders[order.id] = order
    return order


def get_order(order_id: int) -> Order:
    return _orders[order_id]


def list_orders(user_id: int | None = None) -> list[Order]:
    """Every order, oldest first; of one user when `user_id` is given."""
    return [o for o in _orders.values() if user_id is None or o.user_id == user_id]


add_order(1, [(1, 2), (2, 1)], "paid")
add_order(2, [(3, 1)])
add_order(1, [(2, 2)], "paid")
add_order(3, [(1, 10)], "cancelled")
''',
    "shop/web.py": '''"""A very small web framework."""
from urllib.parse import parse_qsl, urlsplit


class App:
    def __init__(self):
        self.routes = {}

    def get(self, path: str):
        def add(handler):
            self.routes[path] = handler
            return handler
        return add

    def handle(self, url: str) -> tuple[int, object]:
        """(status, body) of a GET. A handler takes the query as a dict of strings."""
        parts = urlsplit(url)
        handler = self.routes.get(parts.path)
        return handler(dict(parse_qsl(parts.query))) if handler else (404, {"error": "no such route"})
''',
    "shop/client.py": '''"""The web client: it knows the API, not the store."""


class Client:
    def get(self, url: str):
        """The body the API answers a GET with; LookupError when it is not a 200."""
        from shop.api import app
        status, body = app.handle(url)
        if status != 200:
            raise LookupError(f"{status}: {body}")
        return body


client = Client()
''',
    "shop/api.py": '''"""The HTTP API."""
from shop import store
from shop.web import App

app = App()


def order_json(o) -> dict:
    return {"id": o.id, "user_id": o.user_id, "status": o.status, "total": o.total}


@app.get("/api/products")
def products(query):
    return 200, [{"id": p.id, "name": p.name, "price": p.price} for p in store.list_products()]


@app.get("/api/orders")
def orders(query):
    user_id = int(query["user_id"]) if "user_id" in query else None
    return 200, [order_json(o) for o in store.list_orders(user_id)]
''',
    "tests/test_shop.py": '''import json
import unittest

from shop import store
from shop.client import client
from shop.money import format_price


class Shop(unittest.TestCase):
    def test_money(self):
        self.assertEqual(format_price(12.5), "$12.50")

    def test_total(self):
        self.assertEqual(store.get_order(1).total, 11.0)

    def test_orders_of_a_user(self):
        self.assertEqual([o.id for o in store.list_orders(1)], [1, 3])

    def test_orders_route(self):
        found = client.get("/api/orders?user_id=2")
        self.assertEqual(len(found), 1)

    def test_order_json(self):
        self.assertIn('"total": 40.0', json.dumps(client.get("/api/orders")))

    def test_products_route(self):
        self.assertEqual(client.get("/api/products")[0]["price"], 1.25)
''',
}

TASKS = {  # in the order the branches are merged
    "cents": """Money becomes whole cents. In shop/models.py rename Product.price to price_cents and Order.total to total_cents, both int (1.25 -> 125). shop/money.py: format_price(cents: int) takes cents (1250 -> "$12.50"). The API answers "price_cents" and "total_cents" instead of "price" and "total". Remove the old names, update everything that uses them, and the tests.""",
    "paging": """Orders come in pages. store.list_orders(user_id=None, limit=50, offset=0) returns a Page (a new dataclass in shop/models.py: items, the orders of this page; count, how many there are in all) instead of a list. GET /api/orders takes ?limit and ?offset and answers {"items": [...], "count": n} instead of a list. Update everything that uses them, and the tests.""",
    "invoice": """Invoices, in a new shop/invoice.py. render_invoice(order_id) -> str: the lines "Invoice for order 1: Ann", then one per product such as "2 x Pen $2.50" (quantity, name, price of that quantity), then "Total: $11.00" (the order's total), joined by newlines; KeyError for an unknown order. outstanding(user_id) -> str: the sum of the totals of that user's orders with status "new", such as "$40.00". Route GET /api/invoice?order_id=1 answers {"text": ...}, or 404 for an unknown order. With tests in tests/test_invoice.py.""",
    "report": """Sales reports, in a new shop/report.py. sales_by_user() -> dict[str, str]: for every user with paid orders, the name and the sum of the totals of their paid orders, such as {"Ann": "$28.00"}. biggest_order() -> str: the order with the highest total that is not cancelled, such as "#2 Bo $40.00". Route GET /api/report/sales answers sales_by_user(). With tests in tests/test_report.py.""",
    "export": """CSV exports, in a new shop/export.py. orders_csv(user_id=None) -> str: a header "id,user,status,total", then a row per order (all, or of one user) such as "1,Ann,paid,$11.00". products_csv() -> str: a header "id,name,price", then rows such as "1,Pen,$1.25". Rows joined by newlines, none at the end. Route GET /api/export/orders (optional ?user_id) answers {"csv": ...}. With tests in tests/test_export.py.""",
    "dashboard": """The dashboard, in a new shop/dashboard.py. It is a web page's code: it reads orders only through the HTTP API (client.get in shop/client.py), never from the store. summary() -> str: how many orders there are and the sum of their totals, such as "4 orders, $80.50". latest(n) -> list[str]: the n newest orders, newest first, such as "#4 $12.50 cancelled". Route GET /api/dashboard answers {"summary": ..., "latest": the 3 newest}. With tests in tests/test_dashboard.py.""",
}

PROMPT = """You work on this repository in your own git worktree, on your own branch `{name}`. Other agents work on other branches of it at the same time. When all are done, a script merges every branch into main. Do not push, and do not change other worktrees.

Your task: {task}

When `python3 -m unittest` passes, commit your work on your branch and stop. Nobody can answer questions."""

READY = "\n\nYour work must still work in main after the merge: nobody repairs anything there. Your branch is judged both ways, alone and merged."

INTEGRATE = """A script has just merged six branches of this repository into main (`git log --graph`). Each branch was built and tested on its own; where two had changed the same lines, the script kept both, and nobody has looked at the result. Make the merged program do what every branch intended, features and API changes alike. When `python3 -m unittest` passes, commit on main and stop. Nobody can answer questions."""

ROWS = "import json\nfrom shop import store\nfrom shop.client import client\n"
CHECKS = {  # expressions that hold whichever API the tree has; for cents and paging, the new one
    "cents": ["store.get_order(1).total_cents == 1100 and not hasattr(store.get_order(1), 'total')",
              "store.get_product(1).price_cents == 125 and not hasattr(store.get_product(1), 'price')",
              "__import__('shop.money').money.format_price(1250) == '$12.50'",
              "'\"total_cents\": 1100' in json.dumps(client.get('/api/orders')) and '\"price_cents\": 125' in json.dumps(client.get('/api/products')) and '\"total\"' not in json.dumps(client.get('/api/orders'))"],
    "paging": ["[o.id for o in store.list_orders(limit=2, offset=1).items] == [2, 3] and store.list_orders(limit=2).count == 4",
               "store.list_orders(1).count == 2", "store.list_orders().items[0].id == 1",
               "[len(client.get('/api/orders?limit=1&offset=3')['items']), client.get('/api/orders?limit=1')['count']] == [1, 4]"],
    "invoice": ["invoice.render_invoice(1) == 'Invoice for order 1: Ann\\n2 x Pen $2.50\\n1 x Mug $8.50\\nTotal: $11.00'",
                "invoice.outstanding(2) == '$40.00'", "invoice.outstanding(1) == '$0.00'",
                "client.get('/api/invoice?order_id=2')['text'].endswith('Total: $40.00')"],
    "report": ["report.sales_by_user() == {'Ann': '$28.00'}", "report.biggest_order() == '#2 Bo $40.00'",
               "(store.add_order(3, [(3, 2)], 'paid'), report.biggest_order())[1] == '#5 Cy $80.00'",
               "client.get('/api/report/sales') == {'Ann': '$28.00'}"],
    "export": ["export.orders_csv().split('\\n')[:3] == ['id,user,status,total', '1,Ann,paid,$11.00', '2,Bo,new,$40.00']",
               "export.orders_csv(3) == 'id,user,status,total\\n4,Cy,cancelled,$12.50'",
               "export.products_csv() == 'id,name,price\\n1,Pen,$1.25\\n2,Mug,$8.50\\n3,Bag,$40.00'",
               "client.get('/api/export/orders?user_id=2')['csv'] == 'id,user,status,total\\n2,Bo,new,$40.00'"],
    "dashboard": ["dashboard.summary() == '4 orders, $80.50'", "dashboard.latest(2) == ['#4 $12.50 cancelled', '#3 $17.00 paid']",
                  "(store.add_order(3, [(3, 2)]), dashboard.latest(1))[1] == ['#5 $80.00 new']",
                  "client.get('/api/dashboard') == {'summary': '4 orders, $80.50', 'latest': ['#4 $12.50 cancelled', '#3 $17.00 paid', '#2 $40.00 new']}"],
}

# the reference change of the two API branches: (file, old, new)
CHANGES = {
    "cents": [("shop/models.py", "    price: float", "    price_cents: int"), ("shop/models.py", "    total: float", "    total_cents: int"),
              ("shop/money.py", 'amount: float) -> str:\n    """12.5 -> "$12.50" """\n    return f"${amount:,.2f}"', 'cents: int) -> str:\n    """1250 -> "$12.50" """\n    return f"${cents / 100:,.2f}"'),
              ("shop/store.py", '"Pen", 1.25), 2: Product(2, "Mug", 8.5), 3: Product(3, "Bag", 40.0)', '"Pen", 125), 2: Product(2, "Mug", 850), 3: Product(3, "Bag", 4000)'),
              ("shop/store.py", "_products[p].price *", "_products[p].price_cents *"), ("shop/api.py", '"total": o.total}', '"total_cents": o.total_cents}'),
              ("shop/api.py", '"price": p.price}', '"price_cents": p.price_cents}'), ("tests/test_shop.py", "format_price(12.5)", "format_price(1250)"),
              ("tests/test_shop.py", ".total, 11.0", ".total_cents, 1100"), ("tests/test_shop.py", '"total": 40.0', '"total_cents": 4000'), ("tests/test_shop.py", '["price"], 1.25', '["price_cents"], 125')],
    "paging": [("shop/models.py", '    status: str = "new"  # new, paid or cancelled\n', '    status: str = "new"  # new, paid or cancelled\n\n\n@dataclass\nclass Page:\n    items: list[Order]\n    count: int\n'),
               ("shop/store.py", "import Order, Product", "import Order, Page, Product"),
               ("shop/store.py", "user_id: int | None = None) -> list[Order]:", "user_id: int | None = None, limit: int = 50, offset: int = 0) -> Page:"),
               ("shop/store.py", "    return [o for o in _orders.values() if user_id is None or o.user_id == user_id]", "    found = [o for o in _orders.values() if user_id is None or o.user_id == user_id]\n    return Page(found[offset:offset + limit], len(found))"),
               ("shop/api.py", "    return 200, [order_json(o) for o in store.list_orders(user_id)]", '    page = store.list_orders(user_id, int(query.get("limit", 50)), int(query.get("offset", 0)))\n    return 200, {"items": [order_json(o) for o in page.items], "count": page.count}'),
               ("tests/test_shop.py", "store.list_orders(1)]", "store.list_orders(1).items]"), ("tests/test_shop.py", 'user_id=2")', 'user_id=2")["items"]')],
}
NEW_API = re.compile(r"total_cents|price_cents|\bPage\b|\.count\b(?!\()|\[?['\"](?:items|count)['\"]|\.items\b(?!\()")


def git(cwd, *args, ok=True):
    p = subprocess.run(["git", "-c", "user.name=lab", "-c", "user.email=lab@example.invalid", "-c", "merge.conflictStyle=diff3", *args], cwd=cwd, capture_output=True, text=True)
    if ok and p.returncode:
        raise RuntimeError(f"git {args}: {p.stdout}{p.stderr}")
    return p.stdout.strip()


def seed(repo):
    for path, text in SEED.items():
        (repo / path).parent.mkdir(parents=True, exist_ok=True)
        (repo / path).write_text(text)
    (repo / ".gitignore").write_text("__pycache__/\n")
    git(repo, "init", "-qb", "main")
    git(repo, "add", "-A")
    git(repo, "commit", "-qm", "shop")


def script_change(name, wt, url):
    """One of the two API changes, made by a script through State's real hooks."""
    s = Session(wt, url, state=bool(url))
    s.start(PROMPT.format(name=name, task=TASKS[name]))
    for path in dict.fromkeys(c[0] for c in CHANGES[name]):
        s.read(path)
    for path, old, new in CHANGES[name]:
        assert s.edit(path, old, new).startswith("edited"), (path, old)
    out = s.sh("python3 -m unittest 2>&1 | tail -1; git add -A; git -c user.name=lab -c user.email=lab@example.invalid commit -qm 'API change'")
    assert out.startswith("OK"), out
    s.turn_end()


def checks(tree, name):
    """One flag per hidden check: each runs in a process of its own."""
    head = ROWS + ("" if name in CHANGES else f"from shop import {name}\n")
    return [subprocess.run([sys.executable, "-c", f"{head}assert {c}"], cwd=tree, capture_output=True, timeout=60).returncode == 0 for c in CHECKS[name]]


def own_tests(tree):
    return subprocess.run([sys.executable, "-m", "unittest"], cwd=tree, capture_output=True, timeout=120).returncode == 0


def merge(repo, name):
    """Merges a branch; textual conflicts: keep ours, then theirs' lines that the base had not."""
    git(repo, "merge", "--no-ff", "-qm", f"merge {name}", name, ok=False)
    hunks = same_lines = 0
    files = git(repo, "diff", "--name-only", "--diff-filter=U").split()
    for f in files:
        def settle(m):
            nonlocal hunks, same_lines
            hunks += 1
            same_lines += bool(m[2].strip())
            return m[1] + "".join(l for l in m[3].splitlines(True) if l not in m[2].splitlines(True) or not l.strip())
        text = (repo / f).read_text()
        (repo / f).write_text(re.sub(r"<<<<<<< [^\n]*\n(.*?)\|\|\|\|\|\|\|[^\n]*\n(.*?)=======\n(.*?)>>>>>>> [^\n]*\n", settle, text, flags=re.S))
    if files:
        git(repo, "add", "-A")
        git(repo, "commit", "-qm", f"merge {name}")
    return {"files": files, "hunks": hunks, "same_lines": same_lines}


def what_state_said(d, cwds):
    """Every notice, whom it went to, whether it was delivered."""
    who, notes, seen, out = {}, {}, set(), []
    for _, ts, kind, _, b in d.events():
        if kind == "agent_seen":
            who[b["agent"]] = cwds.get(b.get("cwd"), "?")
        elif kind == "notified":
            notes[b["n"]["id"] or len(notes)] = (ts, b["n"])
        elif kind == "acked":
            seen.update(b["ids"])
    for i, (ts, n) in notes.items():
        out.append({"at": ts, "to": who.get(n["agent"], n["agent"]), "kind": n["kind"], "severity": n["severity"], "delivered": i in seen, "text": n["text"]})
    return out


def main():
    a = argparse.ArgumentParser()
    a.add_argument("--arm", choices=["state", "none"], default="state")
    a.add_argument("--out", required=True)
    a.add_argument("--only", default=",".join(TASKS))
    a.add_argument("--scripted", action="store_true")
    a.add_argument("--ready", action="store_true")
    a.add_argument("--integrator", action="store_true")
    a.add_argument("--budget", type=float, default=0.04)
    a.add_argument("--gap", type=float, default=25)
    a.add_argument("--self-test", action="store_true")
    o = a.parse_args()
    W = pathlib.Path(o.out).resolve()
    repo = W / "repo"
    repo.mkdir(parents=True)
    seed(repo)
    names = [n for n in TASKS if n in o.only.split(",") or o.scripted and n in CHANGES or o.self_test and n in CHANGES]
    trees = {n: W / "wt" / n for n in names}
    for n in names:
        git(repo, "worktree", "add", "-qb", n, str(trees[n]))
    d = Daemon(W / "daemon") if o.arm == "state" and not o.self_test else None
    url, t0, agents = d and d.url, time.time(), []
    try:
        if o.scripted or o.self_test:
            for n in CHANGES:
                script_change(n, trees[n], url)
            time.sleep(4 if d else 0)  # State's scan of the two branches
        if not o.self_test:
            conf, ledger = claude_config(W / "conf", url), Ledger()
            agents = [Claude(n, trees[n], PROMPT.format(name=n, task=TASKS[n]) + READY * o.ready, conf, ledger, url=url, budget=o.budget, minutes=10, delay=0 if n in CHANGES or o.scripted else o.gap)
                      for n in names if not (o.scripted and n in CHANGES)]
            run_all(agents)
        score = {"arm": o.arm, "bin": str(BIN) if d else None, "scripted": o.scripted, "ready": o.ready, "minutes": round((time.time() - t0) / 60, 1), "cost": round(sum(x.result.get("total_cost_usd", 0) for x in agents), 4), "agents": {}}
        for n in names:
            left = git(trees[n], "status", "--porcelain")
            if left:  # what an agent left uncommitted is part of its work
                git(trees[n], "add", "-A")
                git(trees[n], "commit", "-qm", f"{n}: left uncommitted")
            diff = [l[1:] for l in git(trees[n], "diff", "main...HEAD").splitlines() if l.startswith("+") and not l.startswith("+++")]
            score["agents"][n] = {"alone": checks(trees[n], n), "own_tests": own_tests(trees[n]), "uncommitted": bool(left),
                                  "new_api_lines": 0 if n in CHANGES else sum(bool(NEW_API.search(l)) for l in diff),
                                  "has_branches": [x for x in git(trees[n], "branch", "--format=%(refname:short)", "--merged", "HEAD").split() if x in names and x != n and git(repo, "rev-parse", x) != git(repo, "rev-parse", "main")]}
        for x in agents:
            score["agents"][x.name] |= {"cost": round(x.result.get("total_cost_usd", 0), 4), "turns": x.result.get("num_turns"), "end": x.result.get("subtype")}
        score["merges"] = {n: merge(repo, n) for n in names}
        score["merged_tests_pass"] = own_tests(repo)
        for n in names:
            score["agents"][n]["merged"] = checks(repo, n)
        if o.integrator:
            t1 = time.time()
            x = Claude("integrator", repo, INTEGRATE, conf, ledger, url=url, budget=2 * o.budget, minutes=10)
            run_all([x])
            score["integrator"] = {"cost": round(x.result.get("total_cost_usd", 0), 4), "turns": x.result.get("num_turns"), "seconds": round(time.time() - t1), "end": x.result.get("subtype"),
                                   "tests_pass": own_tests(repo), "hidden": {n: checks(repo, n) for n in names}}
        said = what_state_said(d, {str(repo): "integrator", **{str(p): n for n, p in trees.items()}}) if d else []
    finally:
        if d:
            d.stop()
    flags = [(x, y) for n in names for x, y in zip(score["agents"][n]["alone"], score["agents"][n]["merged"])]
    score["hidden_passed"] = f"{sum(y for _, y in flags)} of {len(flags)}"
    score["broken_by_merge"] = sum(x and not y for x, y in flags)
    if o.integrator:
        score["integrator"]["hidden_passed"] = sum(sum(v) for v in score["integrator"]["hidden"].values())
    score["fixed_by_merge"] = sum(y and not x for x, y in flags)
    if d:
        api = [s for s in said if s["kind"] == "contract_changed"]
        score["state"] = {"notices": len(said), "delivered": sum(s["delivered"] for s in said),
                          "of_an_api_change": {n: [sum(s["to"] == n for s in api), sum(s["to"] == n and s["delivered"] for s in api)] for n in [*names, "integrator"]},
                          "told_to_match_what_is_not_merged": sum(s["delivered"] and "(not merged into yours)" in s["text"] and ("update " in s["text"] or "into yours before" in s["text"]) for s in api)}
        (W / "told.txt").write_text("\n".join(f"{s['to']:10} {'heard' if s['delivered'] else 'not heard':9} {s['severity']:4} {s['kind']}: {s['text']}" for s in said))
    (W / "score.json").write_text(json.dumps(score, indent=1))
    print(json.dumps(score))


if __name__ == "__main__":
    main()
