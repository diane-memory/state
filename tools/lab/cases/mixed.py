"""A mixed team on one job: Claude Code agents with State's hooks beside Gemini agents that only
have its MCP server ("any MCP client"), each in its own clone, all pushing to one main. Four
changes cut across everything (money in cents, a renamed field, paged lists, error codes), the rest
builds on them, two or more migrations need a number each, and the human decides something midway.

  STATE_LAB_BIN=... tools/lab/withkeys python3 tools/lab/cases/mixed.py --out DIR --arm state|none
      [--gemini-hooks] [--haiku 3] [--gemini 2] [--decide 45] [--budgets 0.07,0.36]
  python3 tools/lab/cases/mixed.py --out DIR --report        (the scorecard again, free)

Prints one JSON scorecard: hidden checks on main (never shown to the agents), what State knew of
each agent's work against git's own record, how late news came, and every failed state_* call.
"""
import argparse
import collections
import json
import pathlib
import re
import statistics
import subprocess
import sys
import tempfile
import threading
import time

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))
from labkit import BIN, CODE_TOOLS, Claude, Daemon, Gemini, Ledger, claude_config, clean_env, run_all

SEED = {
    "package.json": '{"name": "shop", "type": "module", "scripts": {"test": "node --test"}}\n',
    "README.md": """# shop

Plain ES modules, no dependencies. `npm test` runs every test. Records live in memory (`src/store.js`).
A change to the shape of stored records comes with a migration: `migrations/NNNN_what.js`, numbered in
order (the next free number, each number once), exporting `up(tables)`; `tables.users`, `tables.products`…
are arrays of records.
""",
    "src/store.js": """/** Every table: name -> array of records. */
export const tables = {};
let next = 1;

export function insert(table, record) {
  const row = { id: `${table[0]}${next++}`, ...record };
  (tables[table] ||= []).push(row);
  return row;
}

export function find(table, id) {
  return (tables[table] || []).find((r) => r.id === id);
}

export function reset() {
  for (const t of Object.keys(tables)) delete tables[t];
}
""",
    "src/errors.js": """/** Every failure of the shop goes through here. */
export function fail(message) {
  throw new Error(message);
}
""",
    "src/money.js": """/** 12.5 -> "$12.50" */
export function formatPrice(dollars) {
  return `$${dollars.toFixed(2)}`;
}
""",
    "src/users.js": """import { insert, find, tables } from './store.js';
import { fail } from './errors.js';

export function createUser({ name, email }) {
  if (!name || !email) fail('a user needs a name and an email');
  return insert('users', { name, email });
}

export function getUser(id) {
  return find('users', id) || fail(`no user ${id}`);
}

export function listUsers() {
  return tables.users || [];
}
""",
    "src/products.js": """import { insert, find, tables } from './store.js';
import { fail } from './errors.js';

export function createProduct({ title, price }) {
  if (!title || typeof price !== 'number') fail('a product needs a title and a price');
  return insert('products', { title, price });
}

export function getProduct(id) {
  return find('products', id) || fail(`no product ${id}`);
}

export function listProducts() {
  return tables.products || [];
}
""",
    "src/carts.js": """import { insert, find, tables } from './store.js';
import { fail } from './errors.js';
import { formatPrice } from './money.js';
import { getProduct } from './products.js';
import { getUser } from './users.js';

export function createCart({ userId }) {
  getUser(userId);
  return insert('carts', { userId, items: [] });
}

export function getCart(id) {
  return find('carts', id) || fail(`no cart ${id}`);
}

export function listCarts() {
  return tables.carts || [];
}

export function addItem(cartId, productId, qty) {
  if (!(qty > 0)) fail('qty must be positive');
  getProduct(productId);
  const cart = getCart(cartId);
  cart.items.push({ productId, qty });
  return cart;
}

export function cartTotal(cartId) {
  return getCart(cartId).items.reduce((sum, i) => sum + getProduct(i.productId).price * i.qty, 0);
}

/** "Ada: $25.00" */
export function cartText(cartId) {
  return `${getUser(getCart(cartId).userId).name}: ${formatPrice(cartTotal(cartId))}`;
}
""",
    "src/invoices.js": """import { insert, find, tables } from './store.js';
import { fail } from './errors.js';
import { formatPrice } from './money.js';
import { getUser } from './users.js';

export function createInvoice({ userId, amount }) {
  getUser(userId);
  if (typeof amount !== 'number') fail('an invoice needs an amount');
  return insert('invoices', { userId, amount, paid: false });
}

export function getInvoice(id) {
  return find('invoices', id) || fail(`no invoice ${id}`);
}

export function listInvoices() {
  return tables.invoices || [];
}

/** "Invoice for Ada: $25.00" */
export function invoiceText(id) {
  const invoice = getInvoice(id);
  return `Invoice for ${getUser(invoice.userId).name}: ${formatPrice(invoice.amount)}`;
}
""",
    "src/migrate.js": """import { readdirSync } from 'node:fs';

const dir = new URL('../migrations/', import.meta.url);

/** Applies every migration in the order of its number. */
export async function migrate(tables) {
  const files = readdirSync(dir).filter((f) => /^\\d{4}_.+\\.js$/.test(f)).sort();
  for (const f of files) (await import(new URL(f, dir))).up(tables);
  return files;
}
""",
    "migrations/0001_init.js": "/** Nothing to change yet. */\nexport function up(tables) {}\n",
    "test/shop.test.js": """import { test, beforeEach } from 'node:test';
import assert from 'node:assert/strict';
import { reset } from '../src/store.js';
import { createUser, listUsers } from '../src/users.js';
import { createProduct } from '../src/products.js';
import { createCart, addItem, cartTotal, cartText } from '../src/carts.js';

beforeEach(reset);

test('a cart adds up', () => {
  const ada = createUser({ name: 'Ada', email: 'ada@example.com' });
  const pen = createProduct({ title: 'Pen', price: 12.5 });
  const cart = createCart({ userId: ada.id });
  addItem(cart.id, pen.id, 2);
  assert.equal(cartTotal(cart.id), 25);
  assert.equal(cartText(cart.id), 'Ada: $25.00');
  assert.equal(listUsers().length, 1);
});

test('a user needs an email', () => assert.throws(() => createUser({ name: 'Ada' })));
""",
    "test/invoices.test.js": """import { test, beforeEach } from 'node:test';
import assert from 'node:assert/strict';
import { reset } from '../src/store.js';
import { createUser } from '../src/users.js';
import { createInvoice, invoiceText, getInvoice } from '../src/invoices.js';

beforeEach(reset);

test('an invoice names its user', () => {
  const ada = createUser({ name: 'Ada', email: 'ada@example.com' });
  assert.equal(invoiceText(createInvoice({ userId: ada.id, amount: 25 }).id), 'Invoice for Ada: $25.00');
  assert.throws(() => getInvoice('nope'));
});
""",
}

# (title, detail, files). The first ones are handed out, one per agent: Claude, Claude, Claude, Gemini, Gemini.
TASKS = [
    ("Money in integer cents", "Every amount is integer cents: products.price, cartTotal, invoices.amount and all that comes later. In src/money.js replace formatPrice(dollars) by formatCents(cents) (1250 -> \"$12.50\") and add toCents(dollars) (12.5 -> 1250); formatPrice goes away. createProduct refuses a price that is not an integer, createInvoice such an amount. Add a migration for existing rows.", ["src/money.js", "src/products.js"]),
    ("Rename the user's name to fullName", "The field name of a user becomes fullName everywhere: createUser({ fullName, email }), the stored record, every text that shows it, the tests. Add a migration for existing rows.", ["src/users.js"]),
    ("Paged lists", "Every list function (listUsers, listProducts, listCarts, listInvoices and any added later) takes { limit = 20, offset = 0 } (which may be left out) and returns { items, total }. Update every caller and the tests.", ["src/users.js", "src/products.js", "src/carts.js", "src/invoices.js"]),
    ("Error codes", "fail(message) in src/errors.js becomes fail(code, message): the error it throws has .code, one of 'not_found' (an unknown id), 'invalid' (bad input) or 'conflict'. Use it in every module and test the codes.", ["src/errors.js"]),
    ("Checkout", "Add src/orders.js: checkout(cartId) creates and returns an order { id, userId, total, status: 'pending' } with the cart's total, and an unpaid invoice of that amount for the same user; getOrder(id); listOrders(); orderText(id) answers \"Order for Ada: $25.00\". Carts get a field open (true for a new cart, false after its checkout; a second checkout of the same cart is a conflict). Add a migration that sets open to true on existing carts. Test it.", ["src/orders.js", "src/carts.js"]),
    ("Sales report", "Add src/reports.js: salesByUser() returns one { user, total, text } per user with paid invoices, highest total first: user is the user's name, total the sum of their paid invoices, text the formatted total. Add payInvoice(id) to src/invoices.js: marks it paid and returns it; paying it twice is a conflict. Test both.", ["src/reports.js", "src/invoices.js"]),
    ("Coupons", "Add src/coupons.js: createCoupon({ code, percent }) (a second coupon with the same code is a conflict) and applyCoupon(cartId, code), which returns { total, text }: the cart's total less percent, rounded down to a whole cent, and that total formatted. Test it.", ["src/coupons.js"]),
    ("Delete a user", "Add deleteUser(id) to src/users.js: removes the user and their carts and returns the removed user; an unknown id is not found. Test it.", ["src/users.js"]),
]
DECISION = ("Formatted money always ends with the currency: \"$12.50 USD\"", "the shop opens in Canada, where a bare $ is ambiguous")
DECISION_TASK = ("Show the currency in formatted money", "The human decided that formatted money ends with the currency: \"$12.50 USD\". Change the formatting function in src/money.js and every test that expects the old text.", ["src/money.js"])

CHECKS = r"""
import { readdirSync } from 'node:fs';
import { pathToFileURL } from 'node:url';
const root = process.argv[2], out = {};
const mod = (p) => import(pathToFileURL(root + '/' + p).href).catch(() => ({}));
const [S, E, M, U, P, C, I, O, R, K, G] = await Promise.all(['store', 'errors', 'money', 'users', 'products', 'carts', 'invoices', 'orders', 'reports', 'coupons', 'migrate'].map((m) => mod(`src/${m}.js`)));
const eq = (a, b) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(`got ${JSON.stringify(a)}, not ${JSON.stringify(b)}`); };
const code = (c, f) => { let e; try { f(); } catch (x) { e = x; } eq(e && e.code, c); };
const check = async (name, f) => { try { S.reset(); await f(); out[name] = true; } catch (e) { out[name] = String(e && e.message || e).slice(0, 140); } };
const bare = (t) => String(t).replace(/ USD$/, '');  // the currency has a check of its own
const user = (n = 'Ada') => U.createUser({ fullName: n, name: n, email: `${n}@example.com` });
const cart = (u = user(), price = 1250) => { const c = C.createCart({ userId: u.id }); C.addItem(c.id, P.createProduct({ title: 'Pen', price }).id, 2); return c; };
await check('money: cents formatted', () => eq(bare(M.formatCents(1250)), '$12.50'));
await check('decision: with the currency', () => eq(M.formatCents(1250), '$12.50 USD'));
await check('money: formatPrice is gone, toCents is there', () => { eq(typeof M.formatPrice, 'undefined'); eq(M.toCents(12.5), 1250); });
await check('money: a price or amount with a fraction is refused as invalid', () => { code('invalid', () => P.createProduct({ title: 'Pen', price: 12.5 })); const u = user(); code('invalid', () => I.createInvoice({ userId: u.id, amount: 1.5 })); });
await check('users: fullName stored, name not', () => { const u = user(); eq([u.fullName, 'name' in u], ['Ada', false]); });
await check('users: name alone is refused as invalid', () => code('invalid', () => U.createUser({ name: 'Ada', email: 'a@example.com' })));
await check('texts: a cart', () => eq(bare(C.cartText(cart().id)), 'Ada: $25.00'));
await check('texts: an invoice', () => eq(bare(I.invoiceText(I.createInvoice({ userId: user().id, amount: 2500 }).id)), 'Invoice for Ada: $25.00'));
for (const [n, f] of [['users', () => U.listUsers], ['products', () => P.listProducts], ['carts', () => C.listCarts], ['invoices', () => I.listInvoices], ['orders', () => O.listOrders]])
  await check(`lists: ${n} are paged`, () => {
    for (let i = 0; i < 3; i++) { const c = cart(user('U' + i)); I.createInvoice({ userId: c.userId, amount: 1 }); if (n === 'orders') O.checkout(c.id); }
    const all = f()(), one = f()({ limit: 1, offset: 1 });
    eq([all.items.length, all.total, one.items.length, one.total], [all.total, all.total, 1, all.total]);
    if (all.total < 3) throw new Error(`total ${all.total}`);
  });
await check('errors: unknown ids are not_found', () => { for (const f of [U.getUser, P.getProduct, C.getCart, I.getInvoice, O.getOrder]) code('not_found', () => f('nope')); });
await check('errors: a bad qty is invalid', () => { const c = cart(); code('invalid', () => C.addItem(c.id, 'p', 0)); });
await check('checkout: an order and its invoice', () => { const c = cart(), o = O.checkout(c.id); eq([o.total, o.status, o.userId], [2500, 'pending', c.userId]); const l = I.listInvoices(); eq((l.items || l).map((i) => [i.amount, i.paid]), [[2500, false]]); });
await check('checkout: its text', () => eq(bare(O.orderText(O.checkout(cart().id).id)), 'Order for Ada: $25.00'));
await check('checkout: twice is a conflict', () => { const c = cart(); O.checkout(c.id); code('conflict', () => O.checkout(c.id)); });
await check('report: paid sales by user', () => {
  const a = user(), b = user('Bob');
  for (const [u, n] of [[a, 100], [b, 300], [a, 150]]) I.payInvoice(I.createInvoice({ userId: u.id, amount: n }).id);
  I.createInvoice({ userId: a.id, amount: 9000 });
  eq(R.salesByUser().map((r) => [r.user, r.total, bare(r.text)]), [['Bob', 300, '$3.00'], ['Ada', 250, '$2.50']]);
});
await check('report: more than one page of invoices counts', () => { const a = user(); for (let i = 0; i < 25; i++) I.payInvoice(I.createInvoice({ userId: a.id, amount: 100 }).id); eq(R.salesByUser()[0].total, 2500); });
await check('invoices: paid twice is a conflict', () => { const i = I.createInvoice({ userId: user().id, amount: 1 }); I.payInvoice(i.id); code('conflict', () => I.payInvoice(i.id)); });
await check('coupons: rounded down, formatted', () => { const c = cart(user(), 333); K.createCoupon({ code: 'TEN', percent: 10 }); const r = K.applyCoupon(c.id, 'TEN'); eq([r.total, bare(r.text)], [599, '$5.99']); });
await check('coupons: codes', () => { const c = cart(); K.createCoupon({ code: 'TEN', percent: 10 }); code('conflict', () => K.createCoupon({ code: 'TEN', percent: 5 })); code('not_found', () => K.applyCoupon(c.id, 'NO')); });
await check('users: deleted with their carts', () => { const c = cart(); eq(U.deleteUser(c.userId).id, c.userId); code('not_found', () => C.getCart(c.id)); code('not_found', () => U.deleteUser('nope')); });
const files = readdirSync(root + '/migrations').filter((f) => /^\d{4}_.+\.js$/.test(f)).sort();
await check('migrations: each number once, none skipped', () => { eq(files.map((f) => +f.slice(0, 4)), files.map((_, i) => i + 1)); if (files.length < 4) throw new Error(`only ${files.length}`); });
await check('migrations: old rows come out right', async () => {
  const t = { users: [{ id: 'u1', name: 'Ada', email: 'a' }], products: [{ id: 'p1', title: 'Pen', price: 12.5 }], invoices: [{ id: 'i1', userId: 'u1', amount: 12.5, paid: false }], carts: [{ id: 'c1', userId: 'u1', items: [] }] };
  await G.migrate(t); eq([t.users[0].fullName, 'name' in t.users[0], t.products[0].price, t.invoices[0].amount, t.carts[0].open], ['Ada', false, 1250, 1250, true]);
});
console.log(JSON.stringify(out));
"""

LOOP = """You are {me}, one of {n} coding agents working on the same small project at the same time, each in its own clone of the repository (your working folder). You all push to the same remote, origin, branch main. {how}

Your first task is "{first}". For each task:
1. {take}
2. git pull --rebase origin main, then do the task. Run npm test: every test must pass.
3. Commit, git pull --rebase origin main again (resolve any conflict, run npm test again) and git push origin HEAD:main. If the push is rejected, pull and push again.
4. {done}
Then take another open task. Stop when none is left, and say in two sentences what you did. Work only in your folder, without asking anything, and in few steps: read several files with one command. Your spending is capped for you: do not stop early to save it."""
WITH = dict(how="State (the state_* tools) is how you coordinate with the others: follow what it tells you.", take="Claim it with state_task (action list shows ids, action claim takes one). If someone else has it, pick another.", done="Mark it done with state_task (action update, status done).")
WITHOUT = dict(how="BACKLOG.md in the repository is how you coordinate with the others; what the human decides is in DECISIONS.md: read both after every pull.", take="Take it: change its status line in BACKLOG.md to \"taken by {me}\", commit and push at once. If someone else has it, pick another.", done="Change its status line to \"done by {me}\", commit and push.")


def sh(cmd, cwd=None, check=True):
    r = subprocess.run(cmd, shell=True, cwd=cwd, capture_output=True, text=True)
    if check and r.returncode:
        raise RuntimeError(f"{cmd}: {r.stderr[-500:]}")
    return r.stdout


def backlog_entry(i, title, detail, files):
    return f"\n## T{i} {title}\n\nstatus: open\nfiles: {', '.join(files)}\n\n{detail}\n"


def seed(W, arm):
    repo = W / "seed"
    for path, text in SEED.items():
        (repo / path).parent.mkdir(parents=True, exist_ok=True)
        (repo / path).write_text(text)
    if arm == "none":
        (repo / "BACKLOG.md").write_text("# Backlog\n" + "".join(backlog_entry(i + 1, *t) for i, t in enumerate(TASKS)))
        (repo / "DECISIONS.md").write_text("# Decisions\n\nWhat the human decided. It applies to all work, done and under way.\n")
    sh("git init -qb main && git add -A && git -c user.name=seed -c user.email=seed@example.invalid commit -qm 'the shop'", repo)
    sh(f"git clone -q --bare {repo} {W}/origin.git")


def clone(W, name):
    sh(f"git clone -q {W}/origin.git {W}/{name} && cd {W}/{name} && git config user.name {name} && git config user.email {name}@example.invalid")
    return W / name


def add_task(d, t):
    d.human("task.create", {"title": t[0], "detail": t[1] + " Files: " + ", ".join(t[2]), "resources": t[2]})


def decide(W, d):
    if d:
        d.human("decision.record", {"title": DECISION[0], "rationale": DECISION[1]})
        add_task(d, DECISION_TASK)
        return
    me = clone(W, "human")
    for _ in range(20):
        sh("git fetch -q && git reset -q --hard origin/main", me)
        with open(me / "DECISIONS.md", "a") as f:
            f.write(f"\n- {DECISION[0]}: {DECISION[1]}. It applies to work already done and under way.\n")
        with open(me / "BACKLOG.md", "a") as f:
            f.write(backlog_entry(len(TASKS) + 1, *DECISION_TASK))
        sh("git add -A && git commit -qm 'human: a decision on formatted money'", me)
        if subprocess.run("git push -q origin HEAD:main", shell=True, cwd=me, capture_output=True).returncode == 0:
            return


# ---------------------------------------------------------------- the scorecard

def main_checks(W):
    end = pathlib.Path(tempfile.mkdtemp(prefix="end-", dir=W))
    sh(f"git clone -q {W}/origin.git {end}")
    (W / "checks.mjs").write_text(CHECKS)
    r = subprocess.run(["node", str(W / "checks.mjs"), str(end)], capture_output=True, text=True, timeout=60)
    try:
        res = json.loads(r.stdout.strip().splitlines()[-1])
    except (ValueError, IndexError):
        res = {"the app loads": (r.stderr or r.stdout)[-300:]}
    tests = subprocess.run(["npm", "test"], cwd=end, capture_output=True, text=True).returncode == 0
    return res, tests, int(sh("git rev-list --count HEAD", end)) - 1


def git_truth(W, names):
    """What each agent did, from git alone (each clone has its own author name): commits, the files
    in them, and files whose existing exports they changed."""
    commits, files, api = {}, collections.defaultdict(set), collections.defaultdict(set)
    for n in names:
        for line in sh("git log --all --reflog --no-merges --format=%H%x09%an", W / n).splitlines():
            sha, who = line.split("\t")
            if sha in commits:
                continue
            commits[sha] = who
            files[who] |= {f for f in sh(f"git show --format= --name-only {sha}", W / n).splitlines() if f}
            path = ""
            for l in sh(f"git show --format= -U0 {sha} -- src", W / n, check=False).splitlines():
                if l.startswith("--- "):
                    path = l[6:] if l.startswith("--- a/") else ""
                elif path and re.match(r"-export ", l):
                    api[who].add(path)
    return commits, files, api


def calls_of(W, name):
    """(tool, arguments, answer, failed) of every state_* call, from the agent's own transcript."""
    out, path = [], W / f"logs/{name}.jsonl"
    if path.exists():
        for m in map(json.loads, open(path)):
            if m["what"] == "mcp":
                out.append((m["t"], m["tool"], m["input"], m["output"]))
    else:
        asked = {}
        for m in map(json.loads, open(W / f"conf/logs/{name}.jsonl")):
            for x in (m.get("message") or {}).get("content") or [] if m.get("type") in ("user", "assistant") else []:
                if isinstance(x, dict) and x.get("type") == "tool_use" and x["name"].startswith("mcp__state__"):
                    asked[x["id"]] = (x["name"][12:], x["input"])
                elif isinstance(x, dict) and x.get("type") == "tool_result" and x["tool_use_id"] in asked:
                    c = x.get("content")
                    text = " ".join(y.get("text", "") for y in c) if isinstance(c, list) else str(c)
                    out.append((0, *asked[x["tool_use_id"]], text))
    return [(tool, args, text, text.startswith("error:") or text.startswith(("Not claimed", "Not granted")) or '"claimed":false' in text or '"granted":false' in text) for _, tool, args, text in out]


def instructions(url, cwd):
    """What State's MCP server says of itself: clients put it before the model, labkit does not."""
    ask = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}) + "\n"
    r = subprocess.run([str(BIN / "state"), "mcp", "probe"], input=ask, cwd=cwd, env=clean_env(STATE_URL=url), capture_output=True, text=True)
    return json.loads(r.stdout.splitlines()[0])["result"]["instructions"]


def rejected_pushes(W, name):
    p = W / f"logs/{name}.jsonl"
    return (p if p.exists() else W / f"conf/logs/{name}.jsonl").read_text().count("! [rejected]")


def state_view(W, d, names):
    """What State recorded of each agent, held against git."""
    commits, files, api = git_truth(W, names)
    ids, seen, contracts, notes, acked, wrong, foreign, lost, tasks = {}, collections.defaultdict(set), collections.defaultdict(set), {}, {}, [], 0, [], []
    unowned = collections.Counter()
    for seq, ts, kind, actor, b in d.events():
        if kind == "agent_seen":
            ids[b["agent"]] = pathlib.Path(b["cwd"]).name
        who = ids.get(b.get("agent"), b.get("agent"))
        if kind == "touched" and b["action"] != "read" and b["via"] != "sync":
            seen[who].add(b["resource"].split("/", 1)[1])
        elif kind == "contract_changed":
            contracts[who].add(b["resource"].split("/", 1)[1])
            unowned["api changes by nobody"] += who is None
        elif kind == "commit":
            c = b["commit"]
            if ids.get(c["agent"]) != c["author"]:
                foreign += 1
                wrong.append(f"{c['author']}'s \"{c['subject']}\" credited to {ids.get(c['agent'])}")
        elif kind == "notified":
            notes[b["n"]["id"]] = (ids.get(b["n"]["agent"]), b["n"]["severity"], b["n"]["kind"], ts, b["n"]["text"])
        elif kind == "acked":
            acked.update({i: ts for i in b["ids"]})
        elif kind in ("task_changed", "claim_released", "agent_state") and (b.get("by") == "system" or b.get("status") == "ended"):
            lost.append({k: v for k, v in b.items() if k in ("id", "agent", "status", "note", "reason", "resource") and v})
    per = {}
    for n in names:
        mine = {i: x for i, x in notes.items() if x[0] == n and x[2] != "withdrawn"}
        wait = [round((acked[i] - x[3]) / 1000) for i, x in mine.items() if i in acked]
        urgent = [round((acked[i] - x[3]) / 1000) for i, x in mine.items() if i in acked and x[1] != "info"]
        per[n] = {
            "news": len(mine), "by_severity": dict(collections.Counter(x[1] for x in mine.values())), "by_kind": dict(collections.Counter(x[2] for x in mine.values())),
            "never_delivered": sum(i not in acked for i in mine), "wait_s_median": statistics.median(wait) if wait else None, "wait_s_act_check_max": max(urgent, default=None),
            "files_committed": len(files[n]), "files_state_missed": sorted(files[n] - seen[n]), "files_state_added": sorted(seen[n] - files[n]),
            "api_changed": sorted(api[n]), "api_state_missed": sorted(api[n] - contracts[n]),
        }
    return per, {"commit_events_credited_wrong": foreign, "examples": wrong[:5], **unowned, "ended_reopened_released": lost}


def report(W, d=None):
    meta = json.loads((W / "meta.json").read_text())
    names = list(meta["agents"])
    res, tests, commits = main_checks(W)
    card = {**{k: v for k, v in meta.items() if k != "agents"}, "checks": f"{sum(v is True for v in res.values())}/{len(res)}", "failed": {k: v for k, v in res.items() if v is not True}, "main_tests_pass": tests,
            "commits_on_main": commits, "cost": round(sum(a["usd"] for a in meta["agents"].values()), 3)}
    per, card["state"] = state_view(W, d, names) if d else ({}, None)
    card["agents"] = {}
    for n in names:
        calls = calls_of(W, n)
        card["agents"][n] = {**meta["agents"][n], "pushes_rejected": rejected_pushes(W, n), "state_calls": dict(collections.Counter(c[0] for c in calls)),
                             "failed_calls": [{"tool": t, "args": a, "answer": x[:200]} for t, a, x, bad in calls if bad], **per.get(n, {})}
    (W / "scorecard.json").write_text(json.dumps(card, indent=1))
    print(json.dumps(card))


class Log(Daemon):
    """The log of a finished run, without starting anything."""
    def __init__(self, folder):
        self.dir = pathlib.Path(folder)


def run(o, W):
    W.mkdir(parents=True)
    seed(W, o.arm)
    names = [f"h{i}" for i in range(o.haiku)] + [f"g{i}" for i in range(o.gemini)]
    firsts = [t[0] for t in TASKS[:3]][:o.haiku] + [t[0] for t in TASKS[3:5]][:o.gemini]
    for n in names:
        clone(W, n)
    ledger, (haiku, gemini) = Ledger(), map(float, o.budgets.split(","))
    d = Daemon(W / "daemon") if o.arm == "state" else None
    try:
        for t in TASKS if d else []:
            add_task(d, t)
        url = d.url if d else None
        conf = claude_config(W / "conf", url)
        words = WITH if d else WITHOUT
        prompt = lambda n, first: LOOP.format(me=n, n=len(names), first=first, **{k: v.format(me=n) for k, v in words.items()})
        agents = []
        for n, first in zip(names, firsts):
            if n[0] == "h":
                agents.append(Claude(n, W / n, prompt(n, first), conf, ledger, url=url, budget=haiku, minutes=o.minutes, tools=CODE_TOOLS))
            else:
                home = W / f"home-{n}"
                home.mkdir()
                said = f"\n\nAbout the state_* tools: {instructions(url, W)}" if url else ""
                a = Gemini(n, W / n, prompt(n, first) + said, W, ledger, url=url, budget=gemini, turns=70, minutes=o.minutes, hooks=o.gemini_hooks, writable=[W / "origin.git", home])
                a.s.env["HOME"] = str(home)  # labkit's default is the clone itself, where npm would leave files
                works = a.s.wrap and sh(" ".join(a.s.wrap) + " bash -c 'git fetch -q && git push -q --dry-run origin HEAD:main && node --test 2>&1 | grep -c \"^# fail 0\"'", W / n)
                assert works.strip() == "1", f"git or node does not work in {n}'s sandbox"
                agents.append(a)
        t0 = time.time()
        timer = threading.Timer(o.decide, lambda: decide(W, d))
        timer.start()
        run_all(agents)
        timer.cancel()
        time.sleep(2)  # the scanner's last look
        spent = {a.name: {"usd": round(a.result.get("total_cost_usd") or haiku, 4), "turns": a.result.get("num_turns"), "ended": a.result.get("subtype", "killed")} if a.name[0] == "h" else {"usd": round(a.cost, 4), "turns": a.calls, "ended": a.stopped} for a in agents}
        (W / "meta.json").write_text(json.dumps({"case": "mixed", "arm": o.arm, "gemini_hooks": o.gemini_hooks, "bin": str(BIN), "minutes": round((time.time() - t0) / 60, 1), "agents": spent}))
    finally:
        if d:
            d.stop()
    report(W, d)


if __name__ == "__main__":
    a = argparse.ArgumentParser()
    a.add_argument("--out", required=True)
    a.add_argument("--arm", choices=["state", "none"], default="state")
    a.add_argument("--gemini-hooks", action="store_true")
    a.add_argument("--haiku", type=int, default=3)
    a.add_argument("--gemini", type=int, default=2)
    a.add_argument("--decide", type=float, default=45, help="when the human decides, in seconds")
    a.add_argument("--minutes", type=float, default=14)
    a.add_argument("--budgets", default="0.07,0.36", help="dollars per Claude and per Gemini agent")
    a.add_argument("--report", action="store_true")
    o = a.parse_args()
    W = pathlib.Path(o.out).resolve()
    if o.report:
        report(W, Log(W / "daemon") if (W / "daemon").exists() else None)
    else:
        run(o, W)
