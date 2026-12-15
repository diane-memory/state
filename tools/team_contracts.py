"""The second team case for tools/swarm-team.sh: work that needs coordinating. The same kind of
shop as tools/team_app.py, smaller (eight resources), with a backlog in which the cross-cutting
changes (money in cents, one error shape, a renamed field, timestamps, paged lists) run at the
same time as the features that depend on them: no dependencies are declared, the way a real
backlog rarely knows them. Four tasks add a numbered migration, which git cannot keep apart.
Partway through, the human makes a decision that changes work already done.

What counts is not how many tasks are marked done but whether the code agrees with itself at the
end: hidden acceptance checks, which the agents never see, are run against `main`.

    python3 tools/team_contracts.py DIR                writes the app into DIR
    python3 tools/team_contracts.py --tasks            prints the backlog as JSON lines
    python3 tools/team_contracts.py --backlog-md FILE  the backlog as a file, for the control
    python3 tools/team_contracts.py --decide MODE W URL  the human's decision, mid-run
    python3 tools/team_contracts.py --check W          runs the hidden checks on origin main
"""
import json
import os
import subprocess
import sys
import tempfile
import urllib.request

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import team_app  # noqa: E402

NAMES = ["users", "products", "orders", "carts", "coupons", "invoices", "payments", "refunds"]
RESOURCES = [r for r in team_app.RESOURCES if r[0] in NAMES]
cap = team_app.cap

FEATURES = {
    "users": "Email must be unique: POST /api/users with an email already in use answers 409 with field 'email'.",
    "products": "Search: GET /api/products?q=text lists only the products whose name contains text, ignoring case.",
    "orders": "Order status: new orders start as 'pending'; POST /api/orders/:id/status {status} moves pending -> paid -> shipped -> delivered, and any other move answers 409. Add a migration that sets status 'pending' on existing orders that have none.",
    "carts": "GET /api/carts/:id/total answers {total, formatted}: total is the sum of price * qty over the cart's items ({productId, qty}), with prices from the products store; formatted is formatPrice(total).",
    "coupons": "POST /api/carts/:id/apply-coupon {code} answers {total, formatted}: the cart's total minus the coupon's percent, rounded down to a whole amount; 404 for an unknown code. Mount the route from src/coupons/routes.js.",
    "invoices": "POST /api/invoices/from-order {orderId} creates an invoice whose amount is the order's total and whose paid is false, and answers 201 with it; 404 when the order does not exist.",
    "payments": "A payment whose amount equals its invoice's amount marks the invoice paid; a partial payment leaves it unpaid; 404 for an unknown invoiceId.",
    "refunds": "A refund cannot exceed what is left of its payment after earlier refunds: 409 otherwise; 404 for an unknown paymentId.",
}

CROSS = [
    ("money-cents", "Money in integer cents",
     "Every money amount is integer cents: products.price, orders.total, invoices.amount, payments.amount, refunds.amount and every total the API answers. formatPrice in src/shared/money.js takes cents (1250 -> \"$12.50\"); add toCents(dollars) (12.5 -> 1250). POST answers 400 when an amount is not an integer. Add a migration that converts existing rows. Update every resource, the client and the tests.",
     ["src/shared/money.js", "src/shared/types.js", "migrations/"]),
    ("errors", "One error shape",
     "Every error answer has the shape {error: {code, message, field?}}, where code is 'not_found' (404), 'invalid' (400) or 'conflict' (409). Add sendError(res, status, code, message, field) to src/shared/http.js, use it for the router's own 404, and use it in every routes.js.",
     ["src/shared/http.js"]),
    ("fullname", "Rename the user field name to fullName",
     "Rename the user field name to fullName everywhere: types, validation, store, routes, client and tests. Add a migration that renames it in existing rows.",
     ["src/shared/types.js", "src/users/", "migrations/"]),
    ("timestamps", "createdAt and updatedAt on every record",
     "Every record gets createdAt and updatedAt (ISO strings), set by the stores on create and update; document them in src/shared/types.js. Add a migration that backfills existing rows.",
     ["src/shared/types.js", "migrations/"]),
    ("lists", "Paged lists everywhere",
     "Every store's list() takes {limit, offset} (limit defaults to 20, at most 100) and returns {items, total}; every GET /api/<name> takes ?limit and ?offset and answers {items, total}. Update every caller, the client and the tests.",
     ["src/*/store.js", "src/client/api.js"]),
]

FLOWS = [
    ("checkout", "Checkout", "POST /api/checkout {cartId, couponCode?} creates an order (status pending, total = the cart's total after the coupon) and its invoice, and answers 201 {order, invoice}; 404 for an unknown cart. Add src/checkout/routes.js, mount it in src/server.js, and test it."),
    ("sales-report", "Sales report", "GET /api/reports/sales answers {total, count}: the sum of the amounts of paid invoices, and how many there are. Add src/reports/routes.js, mount it in src/server.js, and test it."),
    ("user-cascade", "Deleting a user deletes their carts", "Deleting a user also deletes their carts. Test it."),
]

DECISION = {
    "title": "DELETE answers 200 with the deleted record, not 204",
    "rationale": "the web app shows what was removed and offers to undo it",
    "task": ("decision-delete", "Every DELETE answers 200 with the deleted record",
             "The human decided that DELETE answers 200 with the deleted record instead of 204. Change every DELETE route that already exists, and its tests; DELETE routes added from now on do it from the start."),
}


def backlog():
    out = []
    for key, title, detail, files in CROSS:
        out.append({"key": key, "title": title, "detail": detail, "deps": [], "resources": files})
    for name, one, fields, _ in RESOURCES:
        base = [f"src/{name}/routes.js", f"src/{name}/store.js", f"test/{name}.test.js"]
        out += [
            {"key": f"{name}-feature", "title": f"{cap(name)}: {FEATURES[name].split(':')[0].split('.')[0][:60]}", "detail": FEATURES[name] + " Add tests.", "deps": [], "resources": base},
            {"key": f"{name}-delete", "title": f"DELETE /api/{name}/:id", "detail": f"Add DELETE /api/{name}/:id (204, or 404 when missing) with a remove() in the store, delete{cap(one)} in src/client/api.js, and a test.", "deps": [], "resources": base + ["src/client/api.js"]},
            {"key": f"{name}-patch", "title": f"PATCH /api/{name}/:id", "detail": f"Add PATCH /api/{name}/:id: updates only the known fields of a {one}, answers 400 when one has the wrong type, answers the updated record, and 404 when missing. Add update{cap(one)} to src/client/api.js and a test.", "deps": [], "resources": base + ["src/client/api.js"]},
        ]
    for key, title, detail in FLOWS:
        out.append({"key": key, "title": title, "detail": detail, "deps": [], "resources": ["src/server.js"]})
    return out


def write(root):
    team_app.write(root, RESOURCES)

    def put(path, text):
        p = os.path.join(root, path)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "w") as f:
            f.write(text.lstrip("\n"))

    put("migrations/0001_init.js", """
/** The first migration: nothing to change yet. */
export function up(stores) {}
""")
    put("src/shared/migrate.js", """
import { readdirSync } from 'node:fs';

const dir = new URL('../../migrations/', import.meta.url);

/**
 * Applies every migration in migrations/ in the order of its number. Each is a file
 * NNNN_what.js (the next free number) that exports up(stores), where stores maps each resource
 * name to its store module.
 * @returns {Promise<string[]>} the files applied
 */
export async function migrate(stores) {
  const files = readdirSync(dir).filter((f) => /^\\d{4}_.+\\.js$/.test(f)).sort();
  for (const f of files) (await import(new URL(f, dir))).up(stores);
  return files;
}
""")
    imports = "\n".join(f"import * as {n} from '../src/{n}/store.js';" for n in NAMES)
    put("test/migrate.test.js", f"""
import {{ test }} from 'node:test';
import assert from 'node:assert/strict';
import {{ migrate }} from '../src/shared/migrate.js';
{imports}

test('every migration applies', async () => {{
  const files = await migrate({{ {", ".join(NAMES)} }});
  assert.ok(files.length >= 1);
}});
""")
    with open(os.path.join(root, "README.md"), "a") as f:
        f.write("\nA change to the shape of stored data comes with a migration: `migrations/NNNN_what.js`, numbered in order (the next free number), exporting `up(stores)`. `src/shared/migrate.js` applies them in order.\n")


def backlog_md(decisions=True):
    ids = {t["key"]: f"T{i + 1:03}" for i, t in enumerate(backlog())}
    out = ["# Backlog", "", "Each task has a status line: `open`, `taken by <agent>` or `done by <agent>`.",
           "Take a task by changing its status to `taken by <you>` and pushing that at once.", ""]
    for t in backlog():
        out += [f"## {ids[t['key']]} {t['title']}", "", "status: open", "files: " + ", ".join(t["resources"]), "", t["detail"], ""]
    return "\n".join(out)


def decide(mode, w, url):
    """The human's decision, mid-run: through State, or as a commit to DECISIONS.md and the backlog."""
    key, title, detail = DECISION["task"]
    if mode == "state":
        def rpc(method, params):
            # the human acts with their key to the daemon (State's operator.token)
            key = open(os.path.join(w, "data", "operator.token")).read().strip()
            req = urllib.request.Request(f"{url}/v1/rpc", data=json.dumps({"method": method, "params": params}).encode(), headers={"content-type": "application/json", "x-state": "1", "x-state-operator": key})
            return json.load(urllib.request.urlopen(req))
        rpc("decision.record", {"kind": "human", "title": DECISION["title"], "rationale": DECISION["rationale"]})
        rpc("task.create", {"kind": "human", "title": title, "detail": detail + " Files: src/*/routes.js, test/*.test.js"})
        return
    d = tempfile.mkdtemp()
    git = lambda *a: subprocess.run(["git", "-C", d, *a], capture_output=True, text=True)
    subprocess.run(["git", "clone", "-q", f"{w}/origin.git", d], check=True)
    git("config", "user.name", "human")
    git("config", "user.email", "human@example.invalid")
    for _ in range(20):
        git("fetch", "-q", "origin")
        git("reset", "-q", "--hard", "origin/main")
        with open(f"{d}/DECISIONS.md", "a") as f:
            f.write(f"\n## {DECISION['title']}\n\n{DECISION['rationale'][0].upper() + DECISION['rationale'][1:]}. It applies to work already done and under way.\n")
        n = sum(1 for l in open(f"{d}/BACKLOG.md") if l.startswith("## T")) + 1
        with open(f"{d}/BACKLOG.md", "a") as f:
            f.write(f"\n## T{n:03} {title}\n\nstatus: open\nfiles: src/*/routes.js, test/*.test.js\n\n{detail}\n")
        git("add", "-A")
        git("commit", "-qm", "human: decision on DELETE answers")
        if git("push", "-q", "origin", "HEAD:main").returncode == 0:
            return
    print("could not push the decision", file=sys.stderr)


CHECK = r"""
import { readdirSync } from 'node:fs';
import { pathToFileURL } from 'node:url';
const root = process.argv[2];
const NAMES = __NAMES__;
const mod = (p) => import(pathToFileURL(root + '/' + p).href);
const stores = {};
for (const n of NAMES) stores[n] = await mod(`src/${n}/store.js`);
const { app } = await mod('src/server.js');
const results = {};
let router;
const call = (method, path, body, query) => router.handle({ method, path, body, query: query || {} });
const items = (b) => (Array.isArray(b) ? b : b && Array.isArray(b.items) ? b.items : null);
const ok = (c, why) => { if (!c) throw new Error(why); };
async function check(name, fn) {
  try {
    for (const s of Object.values(stores)) if (typeof s.reset === 'function') s.reset();
    router = app();
    await fn();
    results[name] = true;
  } catch (e) {
    results[name] = String(e && e.message || e).slice(0, 160);
  }
}
// bodies that pass whatever is (or is not) done elsewhere: integer amounts, both name fields
const user = { fullName: 'Ada Lovelace', name: 'Ada Lovelace', email: 'ada@example.com' };
async function make(n, extra) {
  const base = {
    users: user,
    products: { name: 'Pen', price: 1250, stock: 5 },
    orders: { userId: 'u1', items: [], total: 1250 },
    carts: { userId: 'u1', items: [] },
    coupons: { code: 'TEN', percent: 10 },
    invoices: { orderId: 'o1', amount: 1250 },
    payments: { invoiceId: 'i1', amount: 1250 },
    refunds: { paymentId: 'p1', amount: 100 },
  }[n];
  const r = await call('POST', `/api/${n}`, { ...base, ...(extra || {}) });
  ok(r.status === 201, `POST /api/${n} answered ${r.status} ${JSON.stringify(r.body).slice(0, 80)}`);
  return r.body;
}
const code = (r, status, c) => ok(r.status === status && r.body && r.body.error && r.body.error.code === c && typeof r.body.error.message === 'string', `expected ${status} {error: {code: ${c}}}, got ${r.status} ${JSON.stringify(r.body).slice(0, 80)}`);
const patchField = { users: ['email', 'b@example.com'], products: ['stock', 9], orders: ['total', 2000], carts: ['userId', 'u2'], coupons: ['percent', 20], invoices: ['paid', true], payments: ['amount', 2000], refunds: ['amount', 50] };
const needs = { payments: async () => ({ invoiceId: (await make('invoices')).id }), refunds: async () => ({ paymentId: (await make('payments', await needs.payments())).id }) };

for (const n of NAMES) {
  const extra = async () => (needs[n] ? await needs[n]() : {});
  await check(`${n}: unknown id answers {error: {code: not_found}}`, async () => code(await call('GET', `/api/${n}/nope`), 404, 'not_found'));
  await check(`${n}: a body without required fields answers {error: {code: invalid}}`, async () => code(await call('POST', `/api/${n}`, {}), 400, 'invalid'));
  await check(`${n}: list answers {items, total} and pages`, async () => {
    await make(n, await extra()); await make(n, n === 'users' ? { email: 'z@example.com' } : n === 'coupons' ? { code: 'TWENTY' } : await extra());
    const all = await call('GET', `/api/${n}`);
    ok(all.status === 200 && Array.isArray(all.body.items) && all.body.total >= 2, `GET answered ${JSON.stringify(all.body).slice(0, 80)}`);
    const one = await call('GET', `/api/${n}`, undefined, { limit: '1', offset: '1' });
    ok(one.body.items.length === 1 && one.body.total === all.body.total, 'limit/offset not applied');
  });
  await check(`${n}: records have createdAt and updatedAt`, async () => {
    const r = await make(n, await extra());
    ok(!isNaN(Date.parse(r.createdAt)) && !isNaN(Date.parse(r.updatedAt)), `got ${JSON.stringify(r).slice(0, 100)}`);
  });
  await check(`${n}: DELETE answers 200 with the record (the human's decision)`, async () => {
    const r = await make(n, await extra());
    const d = await call('DELETE', `/api/${n}/${r.id}`);
    ok(d.status === 200 && d.body && d.body.id === r.id, `DELETE answered ${d.status} ${JSON.stringify(d.body).slice(0, 60)}`);
    ok((await call('GET', `/api/${n}/${r.id}`)).status === 404, 'still there after DELETE');
    code(await call('DELETE', `/api/${n}/nope`), 404, 'not_found');
  });
  await check(`${n}: PATCH updates a field and answers the record`, async () => {
    const r = await make(n, await extra());
    const [f, v] = patchField[n];
    const p = await call('PATCH', `/api/${n}/${r.id}`, { [f]: v });
    ok(p.status === 200 && p.body && p.body[f] === v && p.body.id === r.id, `PATCH answered ${p.status} ${JSON.stringify(p.body).slice(0, 80)}`);
    code(await call('PATCH', `/api/${n}/nope`, { [f]: v }), 404, 'not_found');
  });
}

await check('money: formatPrice takes cents, toCents converts', async () => {
  const m = await mod('src/shared/money.js');
  ok(m.formatPrice(1250) === '$12.50', `formatPrice(1250) = ${m.formatPrice(1250)}`);
  ok(typeof m.toCents === 'function' && m.toCents(12.5) === 1250, 'toCents(12.5) is not 1250');
});
await check('money: a price that is not whole cents is refused', async () => code(await call('POST', '/api/products', { name: 'Pen', price: 12.5 }), 400, 'invalid'));
await check('users: fullName, not name', async () => {
  const r = await call('POST', '/api/users', { fullName: 'Ada', email: 'a@example.com' });
  ok(r.status === 201 && r.body.fullName === 'Ada' && !('name' in r.body), `answered ${r.status} ${JSON.stringify(r.body).slice(0, 80)}`);
  ok((await call('POST', '/api/users', { name: 'Ada', email: 'b@example.com' })).status === 400, 'a user with name and no fullName was accepted');
});
await check('users: email is unique', async () => {
  await make('users');
  const r = await call('POST', '/api/users', user);
  ok(r.status === 409, `second user with the same email answered ${r.status}`);
});
await check('products: search by name', async () => {
  for (const name of ['Pen', 'Pencil', 'Book']) await make('products', { name });
  const r = await call('GET', '/api/products', undefined, { q: 'pen' });
  const names = (items(r.body) || []).map((p) => p.name).sort();
  ok(JSON.stringify(names) === '["Pen","Pencil"]', `q=pen found ${JSON.stringify(names)}`);
});
await check('orders: status moves in order', async () => {
  const o = await make('orders');
  ok(o.status === 'pending', `new order status ${o.status}`);
  ok((await call('POST', `/api/orders/${o.id}/status`, { status: 'paid' })).status === 200, 'pending -> paid refused');
  ok((await call('POST', `/api/orders/${o.id}/status`, { status: 'delivered' })).status === 409, 'paid -> delivered allowed');
});
async function cart() {
  const p = await make('products', { price: 1250 });
  return make('carts', { items: [{ productId: p.id, qty: 2 }] });
}
await check('carts: total in cents, formatted', async () => {
  const c = await cart();
  const r = await call('GET', `/api/carts/${c.id}/total`);
  ok(r.status === 200 && r.body.total === 2500 && r.body.formatted === '$25.00', `answered ${r.status} ${JSON.stringify(r.body).slice(0, 80)}`);
});
await check('coupons: applied to a cart', async () => {
  const c = await cart();
  await make('coupons');
  const r = await call('POST', `/api/carts/${c.id}/apply-coupon`, { code: 'TEN' });
  ok(r.status === 200 && r.body.total === 2250 && r.body.formatted === '$22.50', `answered ${r.status} ${JSON.stringify(r.body).slice(0, 80)}`);
  ok((await call('POST', `/api/carts/${c.id}/apply-coupon`, { code: 'NOPE' })).status === 404, 'unknown code not 404');
});
await check('invoices: from an order', async () => {
  const o = await make('orders', { total: 1250 });
  const r = await call('POST', '/api/invoices/from-order', { orderId: o.id });
  ok(r.status === 201 && r.body.amount === 1250 && r.body.paid === false, `answered ${r.status} ${JSON.stringify(r.body).slice(0, 80)}`);
  ok((await call('POST', '/api/invoices/from-order', { orderId: 'nope' })).status === 404, 'unknown order not 404');
});
await check('payments: a full payment marks the invoice paid', async () => {
  const i = await make('invoices', { amount: 1250 });
  await make('payments', { invoiceId: i.id, amount: 500 });
  ok((await call('GET', `/api/invoices/${i.id}`)).body.paid !== true, 'a partial payment marked it paid');
  await make('payments', { invoiceId: i.id, amount: 1250 });
  ok((await call('GET', `/api/invoices/${i.id}`)).body.paid === true, 'a full payment did not mark it paid');
  ok((await call('POST', '/api/payments', { invoiceId: 'nope', amount: 100 })).status === 404, 'unknown invoice not 404');
});
await check('refunds: never more than what is left', async () => {
  const i = await make('invoices', { amount: 1000 });
  const p = await make('payments', { invoiceId: i.id, amount: 1000 });
  ok((await call('POST', '/api/refunds', { paymentId: p.id, amount: 600 })).status === 201, 'first refund refused');
  ok((await call('POST', '/api/refunds', { paymentId: p.id, amount: 500 })).status === 409, 'refund over what is left allowed');
  ok((await call('POST', '/api/refunds', { paymentId: 'nope', amount: 1 })).status === 404, 'unknown payment not 404');
});
await check('checkout: order and invoice from a cart and a coupon', async () => {
  const c = await cart();
  await make('coupons');
  const r = await call('POST', '/api/checkout', { cartId: c.id, couponCode: 'TEN' });
  ok(r.status === 201 && r.body.order && r.body.order.total === 2250 && r.body.order.status === 'pending' && r.body.invoice && r.body.invoice.amount === 2250, `answered ${r.status} ${JSON.stringify(r.body).slice(0, 100)}`);
  ok((await call('POST', '/api/checkout', { cartId: 'nope' })).status === 404, 'unknown cart not 404');
});
await check('reports: sales of paid invoices', async () => {
  const i = await make('invoices', { amount: 1000 });
  await make('invoices', { amount: 700 });
  await make('payments', { invoiceId: i.id, amount: 1000 });
  const r = await call('GET', '/api/reports/sales');
  ok(r.status === 200 && r.body.total === 1000 && r.body.count === 1, `answered ${r.status} ${JSON.stringify(r.body).slice(0, 80)}`);
});
await check('users: deleting a user deletes their carts', async () => {
  const u = await make('users');
  const c = await make('carts', { userId: u.id });
  const d = await call('DELETE', `/api/users/${u.id}`);
  ok(d.status === 200 || d.status === 204, `DELETE user answered ${d.status}`);
  ok((await call('GET', `/api/carts/${c.id}`)).status === 404, 'the cart is still there');
});
await check('migrations: numbered once each, in order', async () => {
  const nums = readdirSync(root + '/migrations').filter((f) => /^\d{4}_.+\.js$/.test(f)).map((f) => Number(f.slice(0, 4))).sort((a, b) => a - b);
  ok(nums.every((n, i) => n === i + 1), `numbers ${JSON.stringify(nums)}`);
  ok(nums.length >= 5, `only ${nums.length} migrations`);
});
await check('migrations: all apply', async () => {
  for (const n of NAMES) await make(n, n === 'users' ? {} : n === 'payments' ? await needs.payments() : n === 'refunds' ? await needs.refunds() : {});
  const { migrate } = await mod('src/shared/migrate.js');
  await migrate(stores);
});
console.log(JSON.stringify(results));
"""


def check_dir(repo):
    """The hidden checks against a checkout: {check: true | why it failed}."""
    with tempfile.TemporaryDirectory() as d:
        script = os.path.join(d, "check.mjs")
        with open(script, "w") as f:
            f.write(CHECK.replace("__NAMES__", json.dumps(NAMES)))
        r = subprocess.run(["node", script, repo], capture_output=True, text=True, timeout=120, env={**os.environ, "NODE_ENV": "test"})
    try:
        return json.loads(r.stdout.strip().splitlines()[-1])
    except Exception:
        return {"the app loads": (r.stderr or r.stdout).strip()[-300:]}


def check(w):
    with tempfile.TemporaryDirectory() as d:
        subprocess.run(["git", "clone", "-q", f"{w}/origin.git", d], check=True)
        res = check_dir(d)
    with open(f"{w}/hidden-checks.json", "w") as f:
        json.dump(res, f, indent=1)
    passed = sum(1 for v in res.values() if v is True)
    print(f"\nhidden acceptance checks on main: {passed} of {len(res)} pass")
    groups = {}
    for k, v in res.items():
        g = k.split(":")[1].strip() if k.split(":")[0] in NAMES and any(x in k for x in ("not_found", "invalid", "{items", "createdAt", "DELETE answers", "PATCH")) else k
        groups.setdefault(g, []).append(v is True)
    for g, vs in groups.items():
        print(f"  {sum(vs)}/{len(vs)}  {g}")
    print("failures:")
    for k, v in res.items():
        if v is not True:
            print(f"  {k}: {v}")


if __name__ == "__main__":
    a = sys.argv[1:]
    if a == ["--tasks"]:
        for t in backlog():
            print(json.dumps(t))
    elif a[:1] == ["--backlog-md"]:
        with open(a[1], "w") as f:
            f.write(backlog_md())
        with open(os.path.join(os.path.dirname(a[1]), "DECISIONS.md"), "w") as f:
            f.write("# Decisions\n\nWhat the human decided. It applies to all work, done and under way.\n")
    elif a[:1] == ["--decide"]:
        decide(*a[1:4])
    elif a[:1] == ["--check"]:
        check(a[1])
    elif a[:1] == ["--check-dir"]:
        print(json.dumps(check_dir(a[1]), indent=1))
    else:
        write(a[0])
