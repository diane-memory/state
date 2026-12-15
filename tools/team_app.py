"""Generates the app and the backlog for tools/swarm-team.sh: a small Node service (plain ES
modules, no dependencies, `npm test` runs node:test) with ten resources that share types, money
helpers, an HTTP router and a client, and a backlog of tasks that overlap the way a real team's
do: per-resource features, and cross-cutting changes that touch every resource.

    python3 tools/team_app.py DIR          writes the app into DIR
    python3 tools/team_app.py --tasks      prints the backlog as JSON lines
"""
import json
import os
import sys

# name, singular, fields (name, type, required), what makes it special
RESOURCES = [
    ("users", "user", [("name", "string", True), ("email", "string", True)], "make email unique: POST with an email already in use answers 409 {error, field: 'email'}"),
    ("products", "product", [("name", "string", True), ("price", "number", True), ("stock", "number", False)], "add search: GET /api/products?q=text matches names case-insensitively"),
    ("orders", "order", [("userId", "string", True), ("items", "array", True), ("total", "number", True), ("status", "string", False)], "add status transitions: pending -> paid -> shipped -> delivered via POST /api/orders/:id/status {status}; any other move answers 409"),
    ("carts", "cart", [("userId", "string", True), ("items", "array", True)], "add GET /api/carts/:id/total: the sum of price*qty of its items, looked up in the products store, formatted with formatPrice"),
    ("reviews", "review", [("productId", "string", True), ("rating", "number", True), ("text", "string", False)], "add GET /api/products/:id/rating: the average rating of that product's reviews (null when none), rating must be 1..5 on POST"),
    ("invoices", "invoice", [("orderId", "string", True), ("amount", "number", True), ("paid", "boolean", False)], "add POST /api/invoices/from-order {orderId}: creates an invoice whose amount is the order's total; 404 when the order does not exist"),
    ("shipments", "shipment", [("orderId", "string", True), ("carrier", "string", True), ("tracking", "string", False)], "generate a tracking number on create: carrier prefix (first 3 letters, upper case) plus 8 digits, unique"),
    ("coupons", "coupon", [("code", "string", True), ("percent", "number", True)], "add POST /api/carts/:id/apply-coupon {code}: answers the cart total minus the coupon's percent; 404 for an unknown code"),
    ("inventory", "stockItem", [("productId", "string", True), ("qty", "number", True)], "reserve stock: POST /api/inventory/reserve {productId, qty} lowers qty, 409 when not enough"),
    ("payments", "payment", [("invoiceId", "string", True), ("amount", "number", True)], "creating a payment for the full invoice amount marks the invoice paid; a partial payment leaves it unpaid"),
    ("categories", "category", [("name", "string", True), ("parentId", "string", False)], "add GET /api/categories/:id/path: the names from the root category down to this one; reject a parentId that would make a cycle with 409"),
    ("addresses", "address", [("userId", "string", True), ("line1", "string", True), ("city", "string", True), ("country", "string", True)], "country must be a two-letter upper-case code (400 otherwise); add GET /api/users/:id/addresses"),
    ("wishlists", "wishlist", [("userId", "string", True), ("productIds", "array", True)], "add POST /api/wishlists/:id/move-to-cart {cartId}: moves every product into the cart with qty 1 and empties the wishlist"),
    ("returns", "returnRequest", [("orderId", "string", True), ("reason", "string", True), ("status", "string", False)], "a return can only be opened for an order whose status is delivered (409 otherwise) and within 30 days of the order"),
    ("suppliers", "supplier", [("name", "string", True), ("email", "string", True), ("productIds", "array", False)], "add GET /api/suppliers/:id/products: the supplier's products, looked up in the products store"),
    ("warehouses", "warehouse", [("name", "string", True), ("city", "string", True), ("capacity", "number", True)], "add GET /api/warehouses/:id/usage: the sum of inventory qty stored there (inventory items gain an optional warehouseId) against capacity"),
    ("notifications", "notification", [("userId", "string", True), ("text", "string", True), ("read", "boolean", False)], "add POST /api/notifications/:id/read and GET /api/users/:id/notifications?unread=1"),
    ("refunds", "refund", [("paymentId", "string", True), ("amount", "number", True)], "a refund cannot exceed what is left of its payment after earlier refunds (409 otherwise)"),
    ("discounts", "discount", [("productId", "string", True), ("percent", "number", True), ("until", "string", False)], "add GET /api/products/:id/price: the product price after its best active discount, formatted with formatPrice"),
    ("sessions", "session", [("userId", "string", True), ("token", "string", False)], "generate a random 32-hex-character token on create; GET /api/sessions/by-token/:token finds a session"),
]

# features that cross resources: the hard ones, each after the pieces it builds on
FLOWS = [
    ("checkout", "Checkout: POST /api/checkout {cartId, couponCode?} creates an order from the cart (prices from the products store, coupon applied), reserves the stock, creates the invoice, and answers {order, invoice}. Add src/checkout/routes.js, mount it in src/server.js, and an end-to-end test.", ["carts-feature", "coupons-feature", "inventory-feature", "invoices-feature"]),
    ("refund-flow", "Refund flow: POST /api/returns/:id/approve approves a return, refunds the order's payment in full and puts the items back in stock. End-to-end test.", ["returns-feature", "refunds-feature", "inventory-feature"]),
    ("sales-report", "Sales report: GET /api/reports/sales?from=YYYY-MM-DD&to=YYYY-MM-DD answers the total of paid invoices per day. Add src/reports/routes.js, mount it, and tests.", ["payments-feature", "timestamps"]),
    ("route-list", "GET /api/routes lists every route the router knows (method and path), sorted. Change src/shared/http.js to keep what is needed, and add a test.", ["errors"]),
    ("client-retry", "src/client/api.js: retry GET requests up to 3 times with 100/200/400 ms backoff on network errors and 5xx answers, never for POST, PATCH or DELETE. Test it with a fake fetch.", []),
    ("lifecycle-test", "Add test/lifecycle.test.js: one end-to-end test of a user registering, filling a cart, checking out, paying, the order shipping and being delivered, through the routers only.", ["checkout", "orders-feature", "shipments-feature", "payments-feature"]),
    ("user-delete-cascade", "Deleting a user also deletes their carts, wishlists, addresses, sessions and notifications, but not their orders. Test it.", ["users-delete", "carts-delete", "wishlists-delete", "addresses-delete", "sessions-delete", "notifications-delete"]),
    ("readme-api", "Document every route in README.md (method, path, body, answers), grouped by resource, generated from what the code actually serves.", ["route-list"]),
]

CROSS = [
    ("money-cents", "Store every money amount as integer cents instead of dollars: products.price, orders.total, invoices.amount, payments.amount. Change formatPrice in src/shared/money.js to take cents, add toCents(dollars), and update every resource, the client and the tests.", ["src/shared/money.js", "src/shared/types.js"]),
    ("errors", "Add sendError(res, status, message, field) to src/shared/http.js and use it for every error answer in every routes.js, so all errors have the shape {error, field?}.", ["src/shared/http.js"]),
    ("timestamps", "Add createdAt and updatedAt (ISO strings) to every record, set by the stores on create and update, and document them in src/shared/types.js.", ["src/shared/types.js"]),
    ("logging", "Add request logging to src/shared/http.js: one line per request (method, path, status, milliseconds), silenced when NODE_ENV is 'test'.", ["src/shared/http.js"]),
    ("fullname", "Rename the user field name to fullName everywhere: types, validation, store, routes, client and tests.", ["src/shared/types.js", "src/users/routes.js"]),
]


def cap(s):
    return s[0].upper() + s[1:]


def backlog():
    """Tasks as dicts: key, title, detail, deps (keys), resources."""
    out = []
    for key, title, files in CROSS:
        out.append({"key": key, "title": title.split(":")[0].split(".")[0][:90], "detail": title, "deps": [], "resources": files})
    for name, one, fields, special in RESOURCES:
        req = ", ".join(f for f, _, r in fields if r)
        base = [f"src/{name}/routes.js", f"src/{name}/store.js", f"test/{name}.test.js"]
        out += [
            {"key": f"{name}-page", "title": f"Paginate GET /api/{name}", "detail": f"GET /api/{name} takes ?limit (default 20, max 100) and ?offset and answers {{items, total}}. Update list{cap(name)} in src/client/api.js and the tests.", "deps": [], "resources": base + ["src/client/api.js"]},
            {"key": f"{name}-delete", "title": f"DELETE /api/{name}/:id", "detail": f"Add DELETE /api/{name}/:id (204, or 404 when missing) with a remove() in the store, delete{cap(one)} in src/client/api.js, and a test.", "deps": [], "resources": base + ["src/client/api.js"]},
            {"key": f"{name}-validate", "title": f"Validate POST /api/{name}", "detail": f"POST /api/{name} answers 400 {{error, field}} when a required field ({req}) is missing or has the wrong type. Use and extend the validator in src/shared/types.js. Add tests.", "deps": ["errors"], "resources": base + ["src/shared/types.js"]},
            {"key": f"{name}-patch", "title": f"PATCH /api/{name}/:id", "detail": f"Add PATCH /api/{name}/:id that updates only the known fields of a {one}, validates them, and answers the updated record (404 when missing). Add update{cap(one)} to src/client/api.js and a test.", "deps": [f"{name}-validate"], "resources": base + ["src/client/api.js"]},
            {"key": f"{name}-feature", "title": f"{cap(name)}: {special.split(':')[0][:60]}", "detail": f"{cap(special)}. Add tests.", "deps": ["money-cents"] if name in ("carts", "invoices", "coupons", "payments", "refunds", "discounts") else [], "resources": base},
        ]
    for key, text, deps in FLOWS:
        out.append({"key": key, "title": text.split(":")[0], "detail": text, "deps": deps, "resources": ["src/server.js"]})
    return out


def write(root, resources=None):
    resources = resources or RESOURCES
    def put(path, text):
        p = os.path.join(root, path)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "w") as f:
            f.write(text.lstrip("\n"))

    put("package.json", json.dumps({"name": "shop", "version": "0.1.0", "type": "module", "private": True, "scripts": {"test": "node --test test/"}}, indent=2) + "\n")
    put("README.md", "# shop\n\nA small order service. `npm test` runs the tests (Node 20, no dependencies).\n\nEach resource lives in `src/<name>/` (store and routes); `src/shared/` has the types, money helpers and the router; `src/client/api.js` is the client the web app uses.\n")
    typedefs = []
    shapes = []
    for name, one, fields, _ in resources:
        props = "\n".join(f" * @property {{{t if t != 'array' else 'Array<object>'}}} {'' if r else '['}{f}{'' if r else ']'}" for f, t, r in fields)
        typedefs.append(f"/**\n * @typedef {{object}} {cap(one)}\n * @property {{string}} id\n{props}\n */")
        shapes.append(f"  {name}: {{ " + ", ".join(f"{f}: {{ type: '{t}', required: {str(r).lower()} }}" for f, t, r in fields) + " },")
    put("src/shared/types.js", "\n\n".join(typedefs) + "\n\n/** The fields of each resource, used to validate what clients send. */\nexport const SHAPES = {\n" + "\n".join(shapes) + "\n};\n\n" + """
/**
 * The first required field that is missing, or null.
 * @param {string} resource
 * @param {object} body
 * @returns {string|null}
 */
export function missingField(resource, body) {
  for (const [field, spec] of Object.entries(SHAPES[resource])) {
    if (spec.required && (body == null || body[field] === undefined)) return field;
  }
  return null;
}
""")
    put("src/shared/money.js", """
/**
 * A price for display: 12.5 -> "$12.50".
 * @param {number} dollars
 * @returns {string}
 */
export function formatPrice(dollars) {
  return '$' + dollars.toFixed(2);
}

/**
 * The sum of the given amounts.
 * @param {number[]} amounts
 * @returns {number}
 */
export function sum(amounts) {
  return amounts.reduce((a, b) => a + b, 0);
}
""")
    put("src/shared/http.js", """
/** A tiny router: routes are matched in order, `:name` segments become params. */
export function createRouter() {
  const routes = [];
  const add = (method) => (path, handler) => routes.push({ method, parts: path.split('/'), handler });
  return {
    get: add('GET'),
    post: add('POST'),
    patch: add('PATCH'),
    delete: add('DELETE'),
    /**
     * Answers a request without a network: { method, path, query, body } -> { status, body }.
     */
    async handle(req) {
      const parts = req.path.split('/');
      for (const r of routes) {
        if (r.method !== req.method || r.parts.length !== parts.length) continue;
        const params = {};
        if (r.parts.every((p, i) => (p.startsWith(':') ? ((params[p.slice(1)] = parts[i]), true) : p === parts[i]))) {
          const res = { status: 200, body: null };
          await r.handler({ ...req, params, query: req.query || {} }, res);
          return res;
        }
      }
      return { status: 404, body: { error: 'not found' } };
    },
  };
}

/** Answers JSON. */
export function send(res, status, body) {
  res.status = status;
  res.body = body;
}
""")
    srv_imports, srv_mounts, client = [], [], ["/** The client the web app uses. `base` is the API's origin. */", "const base = '';", ""]
    for name, one, fields, _ in resources:
        C = cap(one)
        put(f"src/{name}/store.js", f"""
/** In-memory store of {name}. */
const rows = new Map();
let next = 1;

/** @returns {{import('../shared/types.js').{C}}} */
export function create(data) {{
  const row = {{ id: String(next++), ...data }};
  rows.set(row.id, row);
  return row;
}}

export function get(id) {{
  return rows.get(id) || null;
}}

export function list() {{
  return [...rows.values()];
}}

export function reset() {{
  rows.clear();
  next = 1;
}}
""")
        put(f"src/{name}/routes.js", f"""
import * as store from './store.js';
import {{ send }} from '../shared/http.js';
import {{ missingField }} from '../shared/types.js';

/** Mounts /api/{name} on the router. */
export function mount{cap(name)}(router) {{
  router.get('/api/{name}', (req, res) => send(res, 200, store.list()));
  router.get('/api/{name}/:id', (req, res) => {{
    const row = store.get(req.params.id);
    if (!row) return send(res, 404, {{ error: '{one} not found' }});
    send(res, 200, row);
  }});
  router.post('/api/{name}', (req, res) => {{
    const field = missingField('{name}', req.body);
    if (field) return send(res, 400, {{ error: 'missing ' + field }});
    send(res, 201, store.create(req.body));
  }});
}}
""")
        sample = ", ".join(f"{f}: {json.dumps({'string': 'x', 'number': 1, 'array': [], 'boolean': False}[t])}" for f, t, r in fields if r)
        put(f"test/{name}.test.js", f"""
import {{ test, beforeEach }} from 'node:test';
import assert from 'node:assert/strict';
import {{ createRouter }} from '../src/shared/http.js';
import {{ mount{cap(name)} }} from '../src/{name}/routes.js';
import * as store from '../src/{name}/store.js';

let router;
beforeEach(() => {{
  store.reset();
  router = createRouter();
  mount{cap(name)}(router);
}});

test('creates and reads a {one}', async () => {{
  const made = await router.handle({{ method: 'POST', path: '/api/{name}', body: {{ {sample} }} }});
  assert.equal(made.status, 201);
  const got = await router.handle({{ method: 'GET', path: '/api/{name}/' + made.body.id }});
  assert.equal(got.status, 200);
  assert.equal(got.body.id, made.body.id);
}});

test('answers 404 for an unknown {one}', async () => {{
  const got = await router.handle({{ method: 'GET', path: '/api/{name}/nope' }});
  assert.equal(got.status, 404);
}});
""")
        srv_imports.append(f"import {{ mount{cap(name)} }} from './{name}/routes.js';")
        srv_mounts.append(f"  mount{cap(name)}(router);")
        client += [
            f"/** @returns {{Promise<import('../shared/types.js').{C}[]>}} */",
            f"export async function list{cap(name)}() {{",
            f"  return (await fetch(base + '/api/{name}')).json();",
            "}",
            "",
            f"export async function get{C}(id) {{",
            f"  return (await fetch(base + '/api/{name}/' + id)).json();",
            "}",
            "",
            f"export async function create{C}(data) {{",
            f"  return (await fetch(base + '/api/{name}', {{ method: 'POST', headers: {{ 'content-type': 'application/json' }}, body: JSON.stringify(data) }})).json();",
            "}",
            "",
        ]
    put("src/server.js", "import { createRouter } from './shared/http.js';\n" + "\n".join(srv_imports) + "\n\n/** The whole API on one router. */\nexport function app() {\n  const router = createRouter();\n" + "\n".join(srv_mounts) + "\n  return router;\n}\n")
    put("src/client/api.js", "\n".join(client))


def task_ids():
    """Backlog keys to short ids (T001...), in backlog order."""
    return {t["key"]: f"T{i + 1:03}" for i, t in enumerate(backlog())}


def backlog_md():
    """The backlog as a file in the repository, for a team that coordinates without State: each
    task has one status line that an agent edits to take it and to finish it."""
    ids = task_ids()
    out = ["# Backlog", "", "Each task has a status line: `open`, `taken by <agent>` or `done by <agent>`.",
           "Take a task by changing its status to `taken by <you>` and pushing that at once; a task can be",
           "taken only when every task it depends on is done.", ""]
    for t in backlog():
        out += [f"## {ids[t['key']]} {t['title']}", "", "status: open"]
        if t["deps"]:
            out.append("depends on: " + ", ".join(ids[d] for d in t["deps"]))
        out += ["files: " + ", ".join(t["resources"]), "", t["detail"], ""]
    return "\n".join(out)


if __name__ == "__main__":
    if sys.argv[1:] == ["--tasks"]:
        for t in backlog():
            print(json.dumps(t))
    elif sys.argv[1:2] == ["--backlog-md"]:
        with open(sys.argv[2], "w") as f:
            f.write(backlog_md())
    else:
        write(sys.argv[1])
