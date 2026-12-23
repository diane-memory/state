"""The event log, waiting, and guarantee 4 (replay): protocol.md §2, §11.5; methods.md §11."""
import json
import subprocess
import threading
import time

from .core import Skip, check, expect

WINDOW = 5000  # how much of the log the log-wide checks read


def recent(srv):
    v = srv.version()
    return srv.events_since(max(0, v - WINDOW)), v


@check("LOG-1", "M-LOG-1")
def the_log_has_no_gaps(srv):
    first = srv.log_after(0, 3)["events"]
    expect(first and first[0]["seq"] == 1, f"the log does not start at 1: {[e['seq'] for e in first]}")
    evs, v = recent(srv)
    seqs = [e["seq"] for e in evs]
    expect(seqs == list(range(seqs[0], seqs[0] + len(seqs))), "the log has a gap")
    expect(seqs[-1] <= v, f"version {v} is behind the last event {seqs[-1]}")
    page = srv.log_after(max(0, v - 10), 3)
    expect([e["seq"] for e in page["events"]] == list(range(max(0, v - 10) + 1, max(0, v - 10) + 4)), f"limit/since: {[e['seq'] for e in page['events']]}")


@check("LOG-2", "LOG-3", "M-LOG-1")
def every_event_validates(srv):
    evs, _ = recent(srv)
    s = srv.schemas
    env = s.doc("envelope.schema.json")
    bad = []
    for e in evs:
        errs = s.errors(e, env, "envelope.schema.json")
        if errs:
            bad.append((e["seq"], e["body"].get("type"), errs))
        if e.get("v") != 1:
            bad.append((e["seq"], "v", e.get("v")))
    expect(not bad, f"{len(bad)} events do not validate, first: {bad[:3]}")


@check("LOG-4", "LOG-5")
def a_step_shares_its_time_and_reactions_name_their_cause(srv):
    a, b = srv.agent(), srv.agent()
    before = srv.version()
    srv.ok("note.send", {"to": b.id, "text": "step"}, a)
    step = srv.events_since(before)
    note = [e for e in step if e["body"]["type"] == "note"][0]
    reactions = [e for e in step if e["body"]["type"] == "notified"]
    expect(reactions, "the note made no notification")
    for r in reactions:
        expect(r["actor"] == "reactor" and r.get("cause") == note["seq"] and r["ts"] == note["ts"], f"reaction {r} to {note}")
    evs, _ = recent(srv)
    by_seq = {e["seq"]: e for e in evs}
    bad = [e["seq"] for e in evs if e["actor"] == "reactor" and (e.get("cause") is None or e["cause"] >= e["seq"] or (e["cause"] in by_seq and by_seq[e["cause"]]["ts"] != e["ts"]))]
    expect(not bad, f"reactions without an earlier cause of the same step: {bad[:10]}")


@check("LOG-7", "M-LOG-2", "LOG-9")
def durable_answers_and_the_snapshot(srv):
    a = srv.agent()
    r = a.claim(srv.uniq("db:durable"))
    cid = r["claims"][0]
    seq = int(cid[1:], 36)
    page = srv.log_after(seq - 1, 1)
    expect(page["events"] and page["events"][0]["seq"] == seq, f"the event of an answered durable call is not in the log: {page}")
    snap = srv.snapshot()
    v = srv.version()
    expect(snap["state"]["version"] == snap["version"] and snap["version"] <= v, f"snapshot {snap['version']} / state {snap['state']['version']} / log {v}")
    expect(cid in snap["state"]["claims"], "the snapshot lacks an answered claim")
    expect(isinstance(snap["boot"], int) and snap["boot"] == srv.log_after(v, 1)["boot"], "boot differs between calls")


@check("LOG-10")
def reported_versions_are_in_the_log(srv):
    a = srv.agent()
    for _ in range(5):
        a.claim(srv.uniq("db:durable"))
        for v in [srv.ok("state.wait", {"since": 0, "timeout_s": 1}, a)["version"], (srv.health().json or {}).get("version")]:
            if v is None:
                continue
            evs = srv.log_after(v - 1, 1)["events"]
            expect(evs and evs[0]["seq"] == v, f"version {v} is not in the log: {evs}")


@check("M-WAIT-1")
def waiting_for_the_next_step(srv):
    a = srv.agent()
    v = srv.version()
    t = time.time()
    r = srv.ok("state.wait", {"since": v - 1, "timeout_s": 20}, a)
    expect(time.time() - t < 3 and r["version"] >= v, f"a wait for the past did not answer at once: {r}")
    out = {}

    def wait():
        out["r"] = srv.ok("state.wait", {"since": srv.version(), "timeout_s": 20, "events": True}, a)
        out["t"] = time.time()

    th = threading.Thread(target=wait)
    th.start()
    time.sleep(1.0)
    stepped = time.time()
    a.claim(srv.uniq("db:wake"))
    th.join(25)
    expect("r" in out and out["r"]["events"], f"the wait did not end with the step: {out}")
    expect(out["t"] - stepped < 5, f"the wait answered {out['t'] - stepped:.1f}s after the step")
    t = time.time()
    r = srv.ok("state.wait", {"since": 10**12, "timeout_s": 1}, a)
    expect(0.8 < time.time() - t < 5, f"a 1 s wait took {time.time() - t:.1f}s")


@check("M-WAIT-2")
def waiting_on_another_log(srv):
    a = srv.agent()
    a.claim(srv.uniq("db:other"))
    snap = srv.snapshot()
    v, at = snap["version"], snap["state"]["at"]
    expect(srv.log_after(v - 1, 1)["events"][0]["ts"] == at, f"`at` of a snapshot is not the ts of event {v}: {at}")
    for since, ts in [(v, at - 1), (10**12, at)]:
        t = time.time()
        r = srv.ok("state.wait", {"since": since, "ts": ts, "timeout_s": 20, "events": True}, a)
        expect(time.time() - t < 5 and r.get("other_log") is True and not r["events"], f"a wait after ({since}, {ts}), where the log has ({v}, {at}): {r}")
    r = srv.ok("state.wait", {"since": v, "ts": at, "timeout_s": 1, "events": True}, a)
    expect("other_log" not in r, f"a wait after the event it has: {r}")


@check("LOG-6")
def idempotent_steps(srv):
    a = srv.agent()
    key = srv.uniq("k")
    r1 = srv.ok("task.create", {"title": srv.uniq("once"), "idem": key}, a)
    v = srv.version()
    r2 = srv.ok("task.create", {"title": srv.uniq("twice"), "idem": key}, a)
    expect(r2["duplicate"] and srv.version() == v, f"{r1} {r2}")


def comparable(state):
    """The folded state, minus nothing: every field a client reads must survive a restart."""
    return json.loads(json.dumps(state, sort_keys=True))


@check("G-REPLAY-1", "G-REPLAY-2", "LOG-8", needs=("restart",))
def a_restart_gives_back_the_state(srv):
    a = srv.agent()
    # some of everything, so the fold has work to do
    a.claim(srv.uniq("db:replay"), reason="replay")
    t = srv.ok("task.create", {"title": srv.uniq("replay")}, a)["id"]
    srv.ok("task.claim", {"id": t}, a)
    srv.ok("decision.record", {"title": srv.uniq("replay decision"), "topic": srv.uniq("t"), "choice": "a"}, a)
    srv.ok("memory.remember", {"title": srv.uniq("replay memory"), "body": "b"}, a)
    srv.ok("conflict.open", {"title": "replay", "refs": [srv.uniq("r")]}, a)
    for attempt in range(3):
        before = srv.snapshot()
        log_before = srv.events_since(0)
        r = subprocess.run(srv.cfg.restart_cmd, shell=True, capture_output=True, text=True, timeout=120)
        expect(r.returncode == 0, f"the restart command failed ({r.returncode}): {r.stderr[-500:]}")
        expect(srv.wait_up(60), "the server did not come back within 60 s")
        after = srv.snapshot()
        h = srv.health()
        expect(h.json.get("skipped_events") == 0, f"the server skipped events on start: {h!r}")
        log_after = srv.events_since(0)
        expect(log_after[: len(log_before)] == log_before, "the log read back differs from the log before the restart")
        expect(after["boot"] != before["boot"], "boot did not change: did the server restart?")
        if after["version"] != before["version"]:
            # the server's timer stepped (an expiry, an idle agent) around the restart: try again
            continue
        x, y = comparable(before["state"]), comparable(after["state"])
        diff = [k for k in sorted(set(x) | set(y)) if x.get(k) != y.get(k)]
        expect(not diff, f"fields that differ after the restart: {diff}")
        return
    raise Skip("the server's timer appended events around every restart; the state could not be compared")


@check("G-REPLAY-2")
def no_events_skipped(srv):
    h = srv.health()
    expect(h.json.get("skipped_events") == 0, f"{h!r}")

