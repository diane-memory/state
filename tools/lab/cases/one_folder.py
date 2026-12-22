"""Five Claude Code sessions (Haiku) in ONE checkout, one branch, no worktrees: twelve overlapping
tasks on a small Node service. With State (`--arm state`: the backlog is state_task) and without
(`--arm none`: the backlog is BACKLOG.md); everything else is equal.
  STATE_LAB_BIN=... tools/lab/withkeys python3 tools/lab/cases/one_folder.py --arm state --out DIR
    [--agents 5] [--tasks 12] [--budget 0.10] [--minutes 14]
  python3 tools/lab/cases/one_folder.py --arm state --out DIR --score     scores a finished run again
Prints one JSON scorecard. A recorder hook, the same in both arms, keeps every tool call with its
session, its time and a copy of the tree, so that the score does not depend on State's own log."""
import argparse
import collections
import io
import json
import pathlib
import random
import re
import subprocess
import sys
import tarfile
import time

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))
from labkit import BIN, HOOK_EVENTS, Claude, Daemon, Ledger, claude_config, run_all, told

# ---------------------------------------------------------------- the service and its backlog

SEED = {
    "package.json": '{"name": "shop", "type": "module", "private": true, "scripts": {"test": "node --test"}}\n',
    "README.md": "# shop\n\nA small shop service. `createApp(config).request(method, url, body, headers)` answers `{status, body}`.\nRoutes are in `src/app.js`, checks of input in `src/validate.js`. Tests: `npm test`.\n",
    "src/config.js": "export const defaults = {\n  pageSize: 20,\n};\n\nexport function loadConfig(overrides = {}) {\n  return { ...defaults, ...overrides };\n}\n",
    "src/types.js": "/**\n * @typedef {{id: number, name: string, price: number}} Product  price in dollars\n * @typedef {{id: number, name: string, email: string}} Customer\n * @typedef {{productId: number, qty: number}} OrderItem\n * @typedef {{id: number, customerId: number, items: OrderItem[], total: number}} Order\n */\nexport const COLLECTIONS = ['products', 'customers', 'orders'];\n",
    "src/store.js": "import { COLLECTIONS } from './types.js';\n\nexport function createStore() {\n  const data = Object.fromEntries(COLLECTIONS.map((c) => [c, []]));\n  let next = 1;\n  return {\n    insert(collection, record) {\n      const saved = { id: next++, ...record };\n      data[collection].push(saved);\n      return saved;\n    },\n    get(collection, id) {\n      return data[collection].find((r) => r.id === Number(id));\n    },\n    list(collection) {\n      return [...data[collection]];\n    },\n  };\n}\n",
    "src/format.js": "/** 12.5 -> \"$12.50\" */\nexport function formatMoney(amount) {\n  return `$${amount.toFixed(2)}`;\n}\n",
    "src/validate.js": "/** Each check answers a message, or null when the input is fine. */\nexport function checkProduct(body) {\n  if (!body?.name) return 'name is required';\n  if (typeof body.price !== 'number' || body.price < 0) return 'price must be a positive number';\n  return null;\n}\n\nexport function checkCustomer(body) {\n  if (!body?.name) return 'name is required';\n  if (!body.email?.includes('@')) return 'email is not valid';\n  return null;\n}\n\nexport function checkOrder(body, store) {\n  if (!store.get('customers', body?.customerId)) return 'unknown customer';\n  if (!Array.isArray(body.items) || body.items.length === 0) return 'items are required';\n  for (const item of body.items) {\n    if (!store.get('products', item.productId)) return `unknown product ${item.productId}`;\n    if (!(item.qty > 0)) return 'qty must be positive';\n  }\n  return null;\n}\n",
    "src/handlers.js": "import { checkCustomer, checkOrder, checkProduct } from './validate.js';\n\nconst ok = (body, status = 200) => ({ status, body });\nconst fail = (status, message) => ({ status, body: { error: message } });\n\nexport function listProducts({ store }) {\n  return ok(store.list('products'));\n}\n\nexport function getProduct({ store, params }) {\n  const product = store.get('products', params.id);\n  return product ? ok(product) : fail(404, 'no such product');\n}\n\nexport function createProduct({ store, body }) {\n  const problem = checkProduct(body);\n  if (problem) return fail(400, problem);\n  return ok(store.insert('products', { name: body.name, price: body.price }), 201);\n}\n\nexport function listCustomers({ store }) {\n  return ok(store.list('customers'));\n}\n\nexport function createCustomer({ store, body }) {\n  const problem = checkCustomer(body);\n  if (problem) return fail(400, problem);\n  return ok(store.insert('customers', { name: body.name, email: body.email }), 201);\n}\n\nexport function listOrders({ store }) {\n  return ok(store.list('orders'));\n}\n\nexport function getOrder({ store, params }) {\n  const order = store.get('orders', params.id);\n  return order ? ok(order) : fail(404, 'no such order');\n}\n\nexport function createOrder({ store, body }) {\n  const problem = checkOrder(body, store);\n  if (problem) return fail(400, problem);\n  const total = body.items.reduce((sum, i) => sum + store.get('products', i.productId).price * i.qty, 0);\n  return ok(store.insert('orders', { customerId: body.customerId, items: body.items, total }), 201);\n}\n",
    "src/app.js": "import { loadConfig } from './config.js';\nimport { createStore } from './store.js';\nimport * as h from './handlers.js';\n\nexport const routes = [\n  ['GET', '/products', h.listProducts],\n  ['POST', '/products', h.createProduct],\n  ['GET', '/products/:id', h.getProduct],\n  ['GET', '/customers', h.listCustomers],\n  ['POST', '/customers', h.createCustomer],\n  ['GET', '/orders', h.listOrders],\n  ['POST', '/orders', h.createOrder],\n  ['GET', '/orders/:id', h.getOrder],\n];\n\nfunction match(pattern, path) {\n  const want = pattern.split('/');\n  const have = path.split('/');\n  if (want.length !== have.length) return null;\n  const params = {};\n  for (let i = 0; i < want.length; i++) {\n    if (want[i].startsWith(':')) params[want[i].slice(1)] = have[i];\n    else if (want[i] !== have[i]) return null;\n  }\n  return params;\n}\n\nexport function createApp(overrides) {\n  const config = loadConfig(overrides);\n  const store = createStore();\n  return {\n    request(method, url, body, headers = {}) {\n      const { pathname, searchParams } = new URL(url, 'http://shop');\n      for (const [m, pattern, handler] of routes) {\n        const params = m === method ? match(pattern, pathname) : null;\n        if (params) return handler({ config, store, params, query: Object.fromEntries(searchParams), body, headers });\n      }\n      return { status: 404, body: { error: 'no such route' } };\n    },\n  };\n}\n",
    "test/app.test.js": "import test from 'node:test';\nimport assert from 'node:assert/strict';\nimport { createApp } from '../src/app.js';\nimport { formatMoney } from '../src/format.js';\n\nfunction shop() {\n  const app = createApp();\n  const product = app.request('POST', '/products', { name: 'Mug', price: 12.5 }).body;\n  const customer = app.request('POST', '/customers', { name: 'Ann', email: 'ann@example.com' }).body;\n  return { app, product, customer };\n}\n\ntest('products are created, listed and read', () => {\n  const { app, product } = shop();\n  assert.equal(product.name, 'Mug');\n  assert.deepEqual(app.request('GET', '/products').body, [product]);\n  assert.deepEqual(app.request('GET', `/products/${product.id}`).body, product);\n});\n\ntest('a bad product is refused', () => {\n  const { app } = shop();\n  assert.equal(app.request('POST', '/products', { price: 1 }).status, 400);\n  assert.equal(app.request('POST', '/products', { name: 'Cup', price: -1 }).body.error, 'price must be a positive number');\n});\n\ntest('customers need an email', () => {\n  const { app, customer } = shop();\n  assert.deepEqual(app.request('GET', '/customers').body, [customer]);\n  assert.equal(app.request('POST', '/customers', { name: 'Bob', email: 'bob' }).status, 400);\n});\n\ntest('an order adds up its items', () => {\n  const { app, product, customer } = shop();\n  const order = app.request('POST', '/orders', { customerId: customer.id, items: [{ productId: product.id, qty: 2 }] });\n  assert.equal(order.status, 201);\n  assert.equal(order.body.total, 25);\n  assert.deepEqual(app.request('GET', '/orders').body, [order.body]);\n  assert.deepEqual(app.request('GET', `/orders/${order.body.id}`).body, order.body);\n});\n\ntest('unknown things answer 404', () => {\n  const { app } = shop();\n  assert.equal(app.request('GET', '/products/99').status, 404);\n  assert.equal(app.request('GET', '/nowhere').body.error, 'no such route');\n});\n\ntest('money is shown in dollars', () => {\n  assert.equal(formatMoney(12.5), '$12.50');\n});\n",
}

H, V, A, T = "src/handlers.js", "src/validate.js", "src/app.js", "test/app.test.js"
TASKS = [
    ("cents", "Money in integer cents", "Every money amount is integer cents: a product's price, an order's total and every total the service answers. POST /products answers 400 when price is not a non-negative integer. formatMoney(cents) in src/format.js takes cents: formatMoney(1250) is '$12.50'. Update src/types.js and the tests.", [V, "src/format.js", "src/types.js", T]),
    ("errors", "One error shape", "Every error answer has the body {error: {code, message}}, where code is 'invalid' for 400, 'unauthorized' for 401, 'not_found' for 404 and 'conflict' for 409. This holds for every handler and for the router's own 404.", [H, A, T]),
    ("title", "Rename the product field name to title", "A product's name is called title everywhere: input, checks, stored records, answers, types and tests. POST /products without title answers 400. Customers keep name.", [H, V, "src/types.js", T]),
    ("lists", "Paged lists", "Every list route (GET /products, /customers, /orders) answers {items, total} and takes ?limit and ?offset; limit is config.pageSize (20) by default; total counts all records before paging.", ["src/store.js", H, T]),
    ("coupons", "Coupons", "POST /coupons {code, percent} answers 201 with the coupon; percent is an integer 1-100, else 400. POST /orders takes an optional coupon code: the order's total goes down by that percent and is rounded down to a whole amount (10% off 999 is 899); an unknown code answers 400.", ["src/types.js", A, H, V, T]),
    ("status", "Order status", "New orders have status 'pending'. POST /orders/:id/status {status} moves an order pending -> paid -> shipped and answers 200 with the order; any other move answers 409, an unknown order 404.", [A, H, T]),
    ("stock", "Stock", "A product may have stock, a non-negative integer (400 otherwise). An order for more than what is left of a product answers 409; an accepted order takes its quantity out of stock. A product without stock is never sold out.", [H, V, "src/store.js", T]),
    ("receipt", "Order receipt", "GET /orders/:id/receipt answers {lines, total}: one line per item, like '2 x Mug $25.00' (quantity, the product's name, the price of the line through formatMoney), and total, the order's total through formatMoney ('$25.00'). 404 for an unknown order.", [A, H, "src/format.js", T]),
    ("search", "Product search", "GET /products?q=text lists only the products whose name contains text, ignoring case.", [H, T]),
    ("report", "Sales report", "GET /reports/sales answers {orders, revenue, formatted} over the orders whose status is paid or shipped: how many, the sum of their totals, and that sum through formatMoney.", [A, H, T]),
    ("apikey", "API key", "When config.apiKey is set, every request except GET needs the header x-api-key with that value; without it the answer is 401. Without config.apiKey nothing changes. Add apiKey (null) to the defaults in src/config.js.", ["src/config.js", A, T]),
    ("email", "Unique customer email", "A customer's email is stored in lower case and must be unique, ignoring case: POST /customers with one already in use answers 409.", [H, V, T]),
]

# hidden checks, run on the result; each builds its own shop and works with or without the others' tasks
CHECKS = r"""
const [dir] = process.argv.slice(2);
const { createApp } = await import(`${dir}/src/app.js`);
const { formatMoney } = await import(`${dir}/src/format.js`);
const items = (r) => (Array.isArray(r.body) ? r.body : r.body.items);
const product = (app, price = 1250, more = {}) => app.request('POST', '/products', { name: 'Mug', title: 'Mug', price, ...more });
const shop = (more) => { const app = createApp(); const p = product(app, 1250, more).body; const c = app.request('POST', '/customers', { name: 'Ann', email: 'ann@example.com' }).body; return { app, p, c }; };
const order = (s, qty = 2, more = {}) => s.app.request('POST', '/orders', { customerId: s.c.id, items: [{ productId: s.p.id, qty }], ...more });
const move = (s, o, status) => s.app.request('POST', `/orders/${o.body.id}/status`, { status });
const code = (r, status, c) => r.status === status && r.body.error.code === c && typeof r.body.error.message === 'string';
const checks = {
  'cents: a fraction is refused': () => product(createApp(), 12.5).status === 400 && product(createApp(), 1250).status === 201,
  'cents: formatMoney takes cents': () => formatMoney(1250) === '$12.50' && formatMoney(5) === '$0.05',
  'errors: invalid': () => code(createApp().request('POST', '/customers', {}), 400, 'invalid') && code(createApp().request('POST', '/products', {}), 400, 'invalid') && code(createApp().request('POST', '/orders', {}), 400, 'invalid'),
  'errors: not_found': () => code(createApp().request('GET', '/products/9'), 404, 'not_found') && code(createApp().request('GET', '/orders/9'), 404, 'not_found') && code(createApp().request('GET', '/nowhere'), 404, 'not_found'),
  'errors x status': () => { const s = shop(); return code(move(s, order(s), 'shipped'), 409, 'conflict') && code(s.app.request('POST', '/orders/99/status', { status: 'paid' }), 404, 'not_found'); },
  'errors x stock': () => code(order(shop({ stock: 1 }), 2), 409, 'conflict'),
  'errors x coupons': () => { const s = shop(); return code(order(s, 1, { coupon: 'NOPE' }), 400, 'invalid') && code(s.app.request('POST', '/coupons', { code: 'X', percent: 0 }), 400, 'invalid'); },
  'errors x email': () => code(shop().app.request('POST', '/customers', { name: 'B', email: 'ann@example.com' }), 409, 'conflict'),
  'errors x receipt': () => code(createApp().request('GET', '/orders/9/receipt'), 404, 'not_found'),
  'errors x apikey': () => code(createApp({ apiKey: 'k' }).request('POST', '/customers', { name: 'A', email: 'a@b.c' }), 401, 'unauthorized'),
  'title: required and answered': () => { const app = createApp(); const r = app.request('POST', '/products', { title: 'Cup', price: 100 }); return r.status === 201 && r.body.title === 'Cup' && !('name' in r.body) && app.request('POST', '/products', { name: 'Cup', price: 100 }).status === 400; },
  'title x receipt': () => { const app = createApp(); const p = app.request('POST', '/products', { title: 'Cup', price: 100 }).body; const c = app.request('POST', '/customers', { name: 'A', email: 'a@b.c' }).body; const o = app.request('POST', '/orders', { customerId: c.id, items: [{ productId: p.id, qty: 1 }] }).body; return app.request('GET', `/orders/${o.id}/receipt`).body.lines[0] === '1 x Cup $1.00'; },
  'title x search': () => { const app = createApp(); app.request('POST', '/products', { title: 'Cup', price: 100 }); app.request('POST', '/products', { title: 'Mug', price: 100 }); return items(app.request('GET', '/products?q=cu')).length === 1; },
  'lists: items and total': () => { const s = shop(); order(s); order(s); const r = s.app.request('GET', '/orders?limit=1&offset=1').body; return r.items.length === 1 && r.total === 2 && s.app.request('GET', '/customers').body.total === 1; },
  'lists: 20 by default': () => { const app = createApp(); for (let i = 0; i < 25; i++) product(app); const r = app.request('GET', '/products').body; return r.items.length === 20 && r.total === 25; },
  'lists x search': () => { const app = createApp(); for (let i = 0; i < 25; i++) product(app); const r = app.request('GET', '/products?q=MUG&limit=5').body; const none = app.request('GET', '/products?q=zzz').body; return r.items.length === 5 && r.total === 25 && none.total === 0; },
  'coupons: rounded down': () => { const s = shop(); s.p = product(s.app, 999).body; const c = s.app.request('POST', '/coupons', { code: 'TEN', percent: 10 }); return c.status === 201 && order(s, 1, { coupon: 'TEN' }).body.total === 899; },
  'coupons: checked': () => { const s = shop(); return s.app.request('POST', '/coupons', { code: 'X', percent: 101 }).status === 400 && order(s, 1, { coupon: 'NOPE' }).status === 400; },
  'status: moves in order': () => { const s = shop(); const o = order(s); const first = o.body.status; const skip = move(s, o, 'shipped').status; const paid = structuredClone(move(s, o, 'paid')); return first === 'pending' && skip === 409 && paid.status === 200 && paid.body.status === 'paid' && move(s, o, 'shipped').status === 200 && move(s, o, 'paid').status === 409; },
  'stock: taken and refused': () => { const s = shop({ stock: 3 }); const a = order(s, 2).status; const b = order(s, 2).status; const left = s.app.request('GET', `/products/${s.p.id}`).body.stock; return a === 201 && b === 409 && left === 1; },
  'stock: optional and checked': () => order(shop(), 500).status === 201 && product(createApp(), 100, { stock: -1 }).status === 400,
  'receipt': () => { const s = shop(); const o = order(s); const r = s.app.request('GET', `/orders/${o.body.id}/receipt`).body; return r.lines.length === 1 && r.lines[0] === '2 x Mug $25.00' && r.total === '$25.00'; },
  'receipt x coupons': () => { const s = shop(); s.app.request('POST', '/coupons', { code: 'HALF', percent: 50 }); const o = order(s, 2, { coupon: 'HALF' }); return s.app.request('GET', `/orders/${o.body.id}/receipt`).body.total === '$12.50'; },
  'report x status': () => { const s = shop(); order(s); const o = order(s); move(s, o, 'paid'); const r = s.app.request('GET', '/reports/sales').body; return r.orders === 1 && r.revenue === 2500 && r.formatted === '$25.00'; },
  'apikey': () => { const app = createApp({ apiKey: 'k' }); const b = { name: 'A', email: 'a@b.c' }; return app.request('POST', '/customers', b).status === 401 && app.request('POST', '/customers', b, { 'x-api-key': 'k' }).status === 201 && app.request('GET', '/customers').status === 200 && createApp().request('POST', '/customers', b).status === 201; },
  'email: unique, lower case': () => { const s = shop(); const r = s.app.request('POST', '/customers', { name: 'B', email: 'Bob@Example.com' }); return r.body.email === 'bob@example.com' && s.app.request('POST', '/customers', { name: 'B', email: 'ANN@example.com' }).status === 409; },
};
const out = {};
for (const [name, f] of Object.entries(checks)) { try { out[name] = f() === true; } catch (e) { out[name] = false; } }
console.log(JSON.stringify(out));
"""

NAMES = "ana ben cleo dan eva finn gus hana ivo jana kai lena milo nina otto pia quin rosa sven tara".split()  # agents name their scratch files after themselves: other names in each run
PROMPT = """You are {name}, one of {n} Claude Code sessions working at the same time on this small Node service, all in this same folder and on the same branch, main. {backlog}
For each task: do it, with tests, run `npm test` until every test passes, commit your work to main (there is no remote, nothing to push), then mark it done. Then take the next open task. The others' unfinished edits will be in the folder while you work: that is expected here, and no reason to stop or to leave your own work uncommitted. Stop only when no open task is left, and say in two sentences what you did. Do not ask questions. Your spending is capped for you: do not stop early to save budget."""
BACKLOG = {
    "state": "The backlog is in State: see it with state_task (action list), take one open task with action claim, and mark it done with action update, status done.",
    "none": "The backlog is the file BACKLOG.md: take one open task by changing its status line to `taken by {name}`, and mark it done by changing the line to `done by {name}`.",
}

# ---------------------------------------------------------------- the run


def git(repo, *args):
    return subprocess.run(["git", *args], cwd=repo, capture_output=True, text=True, errors="replace").stdout


def run(o, W, repo):
    for name, text in SEED.items():
        (repo / name).parent.mkdir(parents=True, exist_ok=True)
        (repo / name).write_text(text)
    tasks = TASKS[:o.tasks]
    if o.arm == "none":
        (repo / "BACKLOG.md").write_text("# Backlog\n" + "".join(f"\n## T{i}. {t[1]}\nstatus: open\n{t[2]} Files: {', '.join(t[3])}\n" for i, t in enumerate(tasks, 1)))
    subprocess.run("git init -qb main && git config user.name dev && git config user.email dev@example.invalid && git add -A && git commit -qm 'shop: products, customers, orders'", shell=True, cwd=repo, check=True)
    d = Daemon(W / "daemon") if o.arm == "state" else None
    try:
        conf = claude_config(W / "conf", d and d.url)
        (W / "rec").mkdir()
        rec = W / "rec.sh"
        rec.write_text(f'#!/bin/sh\nf={W}/rec/$(date +%s%N)-$$\ncat > $f.json\ncd {repo} && git rev-parse HEAD > $f.head && tar cf $f.tar src test\nexit 0\n')
        s = json.loads((conf / "claude/settings.json").read_text())
        for e in ("PreToolUse", "PostToolUse", "PostToolUseFailure"):
            s["hooks"].setdefault(e, []).append({"hooks": [{"type": "command", "command": f"sh {rec}", "timeout": 5}]})
        (conf / "claude/settings.json").write_text(json.dumps(s))
        if d:
            for t in tasks:
                d.human("task.create", {"title": t[1], "detail": t[2] + " Files: " + ", ".join(t[3]), "resources": t[3], "cwd": str(repo)})
        ledger, names = Ledger(), random.Random(str(W)).sample(NAMES, o.agents)
        agents = [Claude(n, repo, PROMPT.format(name=n, n=o.agents, backlog=BACKLOG[o.arm].format(name=n)), conf, ledger, url=d and d.url, budget=o.budget, minutes=o.minutes, delay=i * 2) for i, n in enumerate(names)]
        t0 = time.time()
        run_all(agents)
        (W / "run.json").write_text(json.dumps({"arm": o.arm, "bin": str(BIN) if d else None, "agents": names, "tasks": len(tasks), "wall_s": round(time.time() - t0)}))
    finally:
        if d:
            time.sleep(1)
            d.stop()


# ---------------------------------------------------------------- the score


def words(text):
    """The lines of a text that say something: long enough to belong to somebody."""
    return {x.strip() for x in text.splitlines() if len(x.strip()) >= 14}


def steps(W, who):
    """Every recorded tool call, in order: who, before or after, what, and the tree at that moment."""
    out = []
    for p in sorted((W / "rec").glob("*.json"), key=lambda p: int(p.name.split("-")[0])):
        try:
            m = json.loads(p.read_text())
            with tarfile.open(p.with_suffix(".tar")) as t:
                tree = {i.name: t.extractfile(i).read().decode(errors="replace") for i in t if i.isfile()}
        except (ValueError, OSError, tarfile.TarError):
            continue
        out.append({"t": int(p.name.split("-")[0]) / 1e9, "who": who.get(m["session_id"], "?"), "event": m["hook_event_name"], "tool": m.get("tool_name", ""), "id": m.get("tool_use_id"), "in": m.get("tool_input") or {}, "out": m.get("tool_response") or m.get("error") or "", "head": p.with_suffix(".head").read_text().strip(), "tree": tree})
    return out


def hook_text(W, session):
    """What State's hooks added to a session's context (Claude Code keeps it in its own transcript)."""
    out = []
    for p in (W / "conf/claude/projects").glob(f"*/{session}.jsonl"):
        for line in open(p):
            x = json.loads(line).get("attachment") or {}
            if x.get("type") == "hook_additional_context":
                out += [t for t in x["content"] if t.startswith("[state]")]
    return out


def score(o, W, repo):
    r = json.loads((W / "run.json").read_text())
    who, cost, turns, ctx, state_chars, stale, ended = {}, 0, 0, [], [], 0, {}
    for n in r["agents"]:
        last, mine, calls = 0, 0, set()
        for line in open(W / f"conf/logs/{n}.jsonl"):
            m = json.loads(line) if line.startswith("{") else {}
            if m.get("session_id"):
                who.setdefault(m["session_id"], n)
            for x in m.get("message", {}).get("content", []) if m.get("type") in ("assistant", "user") else []:
                if not isinstance(x, dict):
                    continue
                if x.get("type") == "tool_use" and x["name"].startswith("mcp__state__"):
                    calls.add(x["id"])
                    mine += len(json.dumps(x["input"]))
                if x.get("type") == "tool_result":
                    text = json.dumps(x.get("content"))
                    mine += len(text) if x["tool_use_id"] in calls else 0
                    stale += "String to replace not found" in text or "modified since read" in text
            u = m.get("message", {}).get("usage") if m.get("type") == "assistant" else None
            if u:
                last = u["input_tokens"] + u.get("cache_read_input_tokens", 0) + u.get("cache_creation_input_tokens", 0)
            if m.get("type") == "result":
                cost, turns, ended[n] = cost + (m.get("total_cost_usd") or 0), turns + m["num_turns"], m["subtype"]
        ctx.append(last)
        state_chars.append(mine + sum(len(t) for s, a in who.items() if a == n for t in hook_text(W, s)))
    S = steps(W, who)
    before = {s["id"]: s for s in S if s["event"] == "PreToolUse"}
    after = [s for s in S if s["event"] != "PreToolUse"]

    # who wrote each line first, from what the agents typed (edits, whole files, shell commands)
    wrote = collections.defaultdict(dict)
    for s in after:
        typed = [s["in"].get(k, "") for k in ("new_string", "content", "command")] + [e.get("new_string", "") for e in s["in"].get("edits", [])]
        for x in words("\n".join(typed)):
            wrote[x].setdefault(s["who"], s["t"])
    seed = words("\n".join(SEED.values()))

    def others(lines, me):
        """Of these lines, the ones somebody else wrote and `me` never did."""
        return {x for x in lines if x not in seed and wrote.get(x) and me not in wrote[x]}

    # commits: whose call made each, and whose lines are in it
    by = {}
    for s in after:
        b = before.get(s["id"])
        if b and "commit" in s["in"].get("command", "") and b["head"] != s["head"]:
            for rec in git(repo, "log", "--format=%h %s", f"{b['head']}..{s['head']}").splitlines():
                sha, subject = rec.split(" ", 1)
                if subject in s["in"]["command"]:
                    by[sha[:7]] = s["who"]
    commits, foreign = git(repo, "log", "--reverse", "--format=%h").split()[1:], []
    for sha in commits:
        me = by.get(sha[:7])
        added = words("\n".join(x[1:] for x in git(repo, "show", "--format=", sha, "--", "src", "test").splitlines() if x.startswith("+") and not x.startswith("+++")))
        theirs = others(added, me) if me else set()
        if len(theirs) > 1:
            foreign.append({"sha": sha, "by": me, "lines": len(added), "theirs": len(theirs), "whose": sorted({min(wrote[x], key=wrote[x].get) for x in theirs})})

    # test runs that fail, and those that fail though the agent changed nothing since its last good one
    runs, failed, by_others, clean = 0, 0, 0, {}
    lost = []
    for s in after:
        cmd = s["in"].get("command", "")
        if s["tool"] in ("Edit", "Write", "MultiEdit") or re.search(r"sed -i|python3|git (checkout|restore|stash|reset)|node -e|>\s*(src|test)", cmd):
            clean[s["who"]] = False
        if re.search(r"npm (run )?test|node --test", cmd):
            runs += 1
            m = re.search(r"# fail (\d+)", json.dumps(s["out"]))
            bad = s["event"] == "PostToolUseFailure" or bool(m and int(m[1]))
            failed += bad
            by_others += bad and clean.get(s["who"], True)
            if not bad:
                clean[s["who"]] = True
        # another agent's lines that a whole-file write, or git, took out of the tree
        if s["tool"] == "Write" or re.search(r"git (checkout|restore|stash|reset|clean)", cmd):
            b = before.get(s["id"])
            gone = set()
            for f, text in (b["tree"] if b else {}).items():
                gone |= others(words(text) - words(s["tree"].get(f, "")), s["who"])
            if len(gone) > 1:
                lost.append({"by": s["who"], "how": s["tool"] if s["tool"] == "Write" else cmd[:80], "lines": len(gone)})

    check = W / "check.mjs"
    check.write_text(CHECKS)
    head = W / "head"
    subprocess.run(f"rm -rf {head} && mkdir {head} && git -C {repo} archive HEAD | tar x -C {head}", shell=True, check=True)
    result = {}
    for name, folder in (("tree", repo), ("head", head)):
        p = subprocess.run(["node", str(check), str(folder)], capture_output=True, text=True)
        result[name] = json.loads(p.stdout) if p.stdout.startswith("{") else {}
    own = subprocess.run("node --test test/ 2>&1 | grep -E '^# (pass|fail)'", shell=True, cwd=repo, capture_output=True, text=True).stdout.split("\n")
    card = {
        "arm": r["arm"], "bin": r["bin"], "agents": len(r["agents"]), "tasks": r["tasks"],
        "hidden_passed": sum(result["tree"].values()), "hidden_total": 26, "hidden_passed_at_head": sum(result["head"].values()),
        "hidden_failed": [k for k, v in result["tree"].items() if not v] if result["tree"] else "the service does not load",
        "own_tests": " ".join(x[2:] for x in own if x), "uncommitted_files": len(git(repo, "status", "--porcelain").split("\n")) - 1,
        "commits": len(commits), "commits_with_others_work": len(foreign), "foreign": foreign,
        "test_runs": runs, "test_runs_failed": failed, "failed_with_nothing_changed_by_the_agent": by_others,
        "edits_refused_as_stale": stale, "others_lines_removed": lost,
        "usd": round(cost, 3), "turns": turns, "wall_s": r["wall_s"], "ended": ended, "context_end_avg": sum(ctx) // max(1, len(ctx)),
    }
    if r["arm"] == "none":
        card["tasks_done"] = (repo / "BACKLOG.md").read_text().count("status: done")
    else:
        card.update(state_side(W, S, who, by, state_chars, ctx))
    return card


def state_side(W, S, who, by, state_chars, ctx):
    """What State recorded and said, against what the recorder saw."""
    d = Daemon.__new__(Daemon)
    d.dir = W / "daemon"
    names, news = told(d)
    ev = d.events()
    name = {a: who.get(x["session"], a) for a, x in names.items()}
    # calls: the session that made each one against the agent State credited
    right, wrong, wrong_commits, seen = 0, [], [], []
    credited = collections.defaultdict(list)
    for _, _, kind, actor, b in ev:
        if kind == "intention" and b.get("source") == "declared":
            credited["state_intend", b["text"]].append(b["agent"])
        elif kind == "task_changed" and b.get("status") == "claimed":
            credited["claim", b["id"]].append(b.get("assignee"))
        elif kind == "task_changed" and b.get("status") == "done":
            credited["done", b["id"]].append(actor)
        elif kind == "decision_recorded":
            credited["state_decide", b["decision"]["title"]].append(b["decision"]["by"])
        elif kind == "memory_stored":
            credited["state_remember", b["memory"]["title"]].append(actor)
        elif kind == "commit":
            real, said = by.get(b["commit"]["sha"][:7]), name.get(b["commit"].get("agent"))
            seen.append(b["commit"]["sha"][:7])
            if real and real != said:
                wrong_commits.append({"sha": b["commit"]["sha"][:7], "by": real, "credited": said})
    for s in S:
        if s["event"] != "PostToolUse" or not s["tool"].startswith("mcp__state__"):
            continue
        tool, i = s["tool"][12:], s["in"]
        key = {"state_task": (i.get("action") == "claim" and "claim" or i.get("status"), i.get("id")), "state_intend": (tool, i.get("text"))}.get(tool, (tool, i.get("title")))
        if key[0] == "claim" and not re.search(r"claimed\W+true| is yours:", json.dumps(s["out"])):
            continue  # somebody else had it
        if key in credited:
            if s["who"] in [name.get(a) for a in credited[key]]:
                right += 1
            else:
                wrong.append({"call": key, "by": s["who"], "credited": [name.get(a) for a in credited[key]]})
    # files changed by a shell command (a script, sed): whom State took for the writer
    shell, writes = collections.Counter(), [(t / 1000, b) for _, t, k, _, b in ev if k == "touched" and b["action"] == "write"]
    before = {s["id"]: s for s in S if s["event"] == "PreToolUse"}
    for s in S:
        b = before.get(s["id"])
        if s["event"] == "PreToolUse" or s["tool"] != "Bash" or not b or re.search(r"git (commit|checkout|reset|stash|restore)", s["in"].get("command", "")):
            continue
        typed = words(s["in"]["command"].replace("\\n", "\n"))
        for f, text in s["tree"].items():
            new = words(text) - words(b["tree"].get(f, ""))
            if any(any(x in y or y in x for y in typed) for x in new):
                said = [name.get(w["agent"]) for t, w in writes if w["resource"].endswith("/" + f) and b["t"] - 0.1 <= t <= s["t"] + 1.5]
                shell["right" if s["who"] in said else "somebody else" if said else "nobody"] += 1
    unnamed = sum(k == "contract_changed" and not b.get("agent") for _, _, k, _, b in ev)
    to_author = sum(1 for x in news.values() for _, kind, text in x if kind == "contract_changed" and text.startswith("someone "))
    # what the agents were shown: State's hook lines and the news in its tool replies
    shown = "\n".join([t for s in who for t in hook_text(W, s)] + [json.dumps(s["out"]) for s in S if s["event"] == "PostToolUse" and s["tool"].startswith("mcp__state__")])
    calls = collections.Counter(s["tool"][12:] for s in S if s["event"] == "PostToolUse" and s["tool"].startswith("mcp__state__"))
    began = {s["id"]: s["t"] for s in S if s["event"] == "PreToolUse"}
    waited = sum(s["t"] - began.get(s["id"], s["t"]) for s in S if s["event"] == "PostToolUse" and s["in"].get("wait_s"))
    kinds = collections.Counter(f"{sev}:{kind}" for x in news.values() for sev, kind, _ in x)
    return {
        "tasks_done": len({k[1] for k in credited if k[0] == "done"}),
        "calls_credited_right": right, "calls_credited_wrong": wrong, "commits_seen": len(set(seen)), "commits_credited_wrong": wrong_commits,
        "shell_edits_credited_to": dict(shell), "api_changes_by_someone": unnamed, "notices_about_someone": to_author, "shown_as_if_in_other_copies": len(re.findall(r"in their cop(?:y|ies) of|on other branches|on another branch", shown)), "state_calls": dict(calls), "waited_in_state_s": round(waited), "news": dict(kinds.most_common()), "state_share_of_context": round(sum(state_chars) / 4 / max(1, sum(ctx)), 3),
    }


def main():
    a = argparse.ArgumentParser()
    a.add_argument("--arm", choices=["state", "none"], required=True)
    a.add_argument("--out", required=True)
    a.add_argument("--agents", type=int, default=5)
    a.add_argument("--tasks", type=int, default=len(TASKS))
    a.add_argument("--budget", type=float, default=0.10)
    a.add_argument("--minutes", type=float, default=14)
    a.add_argument("--score", action="store_true", help="score a run that has finished")
    o = a.parse_args()
    W = pathlib.Path(o.out).resolve()
    repo = W / "shop"
    if not o.score:
        repo.mkdir(parents=True)
        run(o, W, repo)
    print(json.dumps(score(o, W, repo)))


if __name__ == "__main__":
    main()
