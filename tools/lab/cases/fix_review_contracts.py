"""Sequences of edits to one file's API, and what the agent that builds on it hears (no models).
  STATE_LAB_BIN=... python3 tools/lab/cases/fix_review_contracts.py --out DIR [--only S1,S3]
Prints, per sequence, every news line the second agent got, in order, and the open problems."""
import argparse, pathlib, re, subprocess, sys, time
sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))
from labkit import BIN, Daemon, Session

ap = argparse.ArgumentParser()
ap.add_argument("--out", required=True)
ap.add_argument("--only", default="")
o = ap.parse_args()
OUT = pathlib.Path(o.out).resolve()
API = "export interface Login {\n  email: string;\n}\nexport function login(a: string): void {}\n"
USE = "import { login } from './api';\nexport const go = 1;\nlogin('x');\n"
git = lambda cwd, c: subprocess.run(f"git {c}", shell=True, cwd=cwd, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def news(text):
    return [l.replace("\n", " ") for l in (text or "").split("\n") if re.match(r"^\[(act|check|fyi)\]", l)]


class Run:
    def __init__(self, name, two=False, files=None, dep="src/use.ts", read_api=False):
        self.name, w = name, OUT / name
        self.a = w / "shop"
        (self.a / "src").mkdir(parents=True)
        for p, t in (files or {"src/api.ts": API, "src/use.ts": USE}).items():
            (self.a / p).write_text(t)
        git(self.a, "init -qb main"); git(self.a, "add -A"); git(self.a, "-c user.name=l -c user.email=l@example.invalid commit -qm i")
        self.b = self.a
        if two:
            self.b = w / "other"
            git(self.a, f"worktree add -q {self.b} -b other")
        self.d = Daemon(w / "daemon")
        self.A = Session(self.a, self.d.url, "claude"); self.B = Session(self.b, self.d.url, "codex")
        self.heard = []
        self.A.start("change the api"); self.B.start("work on the page")
        self.dep = dep
        if read_api:
            self.B.read("src/api.ts")
        if dep:
            self.touch_dep("start")

    def touch_dep(self, when="edits its file"):
        full = self.b / self.dep
        t = full.read_text() + ("// x\n" if self.dep.endswith((".ts", ".rs")) else "# x\n")
        self.hear(when, self.B.write(self.dep, t))

    def hear(self, when, text):
        for l in news(text):
            self.heard.append((when, l))

    def api(self, text, p="src/api.ts"):
        self.A.write(p, text)

    def done(self):
        time.sleep(0.2)
        self.hear("next prompt", self.B.prompt("go on"))
        ev = self.d.events()
        sent = [(b["n"]["severity"], b["n"]["kind"]) for _, _, k, _, b in ev if k == "notified" and b["n"]["agent"].startswith("codex")]
        opened = [b["conflict"]["title"] for _, _, k, _, b in ev if k == "conflict_opened"]
        print(f"\n== {self.name}")
        for w, l in self.heard:
            print(f"   ({w}) {l}")
        print(f"   notified events to it: {sent}\n   problems opened: {opened}")
        self.d.stop()


def s1():  # a break nobody had time to hear of, then an edit of a function's body
    r = Run("S1-break-then-body-edit", read_api=True)
    r.api(API.replace("email: string;", "email: string;\n  tenant: string;"))
    r.api(API.replace("email: string;", "email: string;\n  tenant: string;").replace("void {}", "void { return }"))
    r.hear("next step", r.B.sh("ls")); r.done()


def s1b():  # the same without the second edit
    r = Run("S1b-break-only", read_api=True)
    r.api(API.replace("email: string;", "email: string;\n  tenant: string;"))
    r.hear("next step", r.B.sh("ls")); r.done()


def s2():  # an added export, then a break, before the other agent's digest
    r = Run("S2-add-then-break")
    r.api(API + "export function logout(): void {}\n")
    r.hear("step 1", r.B.sh("ls"))
    r.api(API.replace("(a: string)", "(a: string, b: string)") + "export function logout(): void {}\n")
    r.hear("step 2", r.B.sh("ls")); r.done()


def s3():  # another worktree: add foo, change foo, then break login
    r = Run("S3-add-tweak-break-other-worktree", two=True)
    r.api(API + "export function foo(a: string): void {}\n"); r.touch_dep("after add")
    r.api(API + "export function foo(a: string, b: string): void {}\n"); r.touch_dep("after tweak of the new export")
    r.api(API.replace("login(a: string)", "login(a: string, tenant: string)") + "export function foo(a: string, b: string): void {}\n"); r.touch_dep("after the break of login")
    r.done()


def s3b():  # the same without the tweak
    r = Run("S3b-add-break-other-worktree", two=True)
    r.api(API + "export function foo(a: string): void {}\n"); r.touch_dep("after add")
    r.api(API.replace("login(a: string)", "login(a: string, tenant: string)") + "export function foo(a: string): void {}\n"); r.touch_dep("after the break of login")
    r.done()


def s4():  # one folder: an author who writes new functions and adjusts them; nobody uses them
    r = Run("S4-iterating-on-new-exports-same-folder")
    t = API
    for i in range(3):
        r.api(t + f"export function new{i}(a: string): void {{}}\n"); r.hear(f"added new{i}", r.B.sh("ls"))
        t += f"export function new{i}(a: string, b: string): void {{}}\n"
        r.api(t); r.hear(f"adjusted new{i}", r.B.sh("ls"))
    r.done()


def s5():  # one folder: an export added to a file the other one read
    r = Run("S5-add-to-a-file-it-read", dep=None, read_api=True)
    r.api(API + "export function logout(): void {}\n"); r.done()


def s6():  # one folder: a break, then an addition; the other agent comes to it after both
    r = Run("S6-break-add-late-arrival", dep=None)
    r.api(API.replace("(a: string)", "(a: string, b: string)"))
    r.api(API.replace("(a: string)", "(a: string, b: string)") + "export function logout(): void {}\n")
    r.dep = "src/use.ts"; r.touch_dep("first edit of use.ts"); r.done()


def s7():  # Rust: a public struct gains a public field; the user of it builds it
    api, use = "pub struct Login {\n    pub email: String,\n}\n", "use crate::api::Login;\npub fn go() -> Login {\n    Login { email: String::new() }\n}\n"
    r = Run("S7-rust-struct-field", files={"Cargo.toml": "[package]\nname=\"shop\"\nversion=\"0.1.0\"\nedition=\"2021\"\n", "src/lib.rs": "pub mod api;\npub mod page;\n", "src/api.rs": api, "src/page.rs": use}, dep="src/page.rs")
    r.api(api.replace("pub email: String,", "pub email: String,\n    pub tenant: String,"), "src/api.rs")
    r.hear("next step", r.B.sh("ls")); r.done()
    p = subprocess.run("PATH=$HOME/.cargo/bin:$PATH rustc --edition 2021 --crate-type lib --emit=metadata -o /dev/null src/lib.rs", shell=True, cwd=r.a, capture_output=True, text=True)
    print("   rustc:", p.stderr.split("\n")[0])


def s8():  # Python: a class gains a constructor argument
    api, use = "class Db:\n    def q(self, s): return s\n", "from api import Db\ndef go(): return Db().q('x')\n"
    r = Run("S8-python-constructor", files={"api.py": api, "page.py": use, "src/x.txt": ""}, dep="page.py")
    r.api("class Db:\n    def __init__(self, url): self.url = url\n    def q(self, s): return s\n", "api.py")
    r.hear("next step", r.B.sh("ls")); r.done()
    p = subprocess.run([sys.executable, "-c", "import page; page.go()"], cwd=r.a, capture_output=True, text=True)
    print("   python:", p.stderr.strip().split("\n")[-1])


print("bin", BIN)
for k, f in {"S1": s1, "S1b": s1b, "S2": s2, "S3": s3, "S3b": s3b, "S4": s4, "S5": s5, "S6": s6, "S7": s7, "S8": s8}.items():
    if not o.only or k in o.only.split(","):
        f()
