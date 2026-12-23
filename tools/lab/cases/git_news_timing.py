"""Two races behind git_news.py's misses, measured. Costs nothing.

    STATE_LAB_BIN=... python3 tools/lab/cases/git_news_timing.py commit|tick [--n N]

commit: an agent edits an API from the shell and commits in the same command, `sleep D` between the
        two: how often its dependent hears, by D.
tick:   two agents create one file on two branches at a random moment of the daemon's 10 s cycle: how
        often the warning is taken back before the second one hears it, with file events and polling.
"""
import argparse
import collections
import concurrent.futures as cf
import random
import tempfile
import time

import git_news as g


def named(n):
    return next(c for c in g.CASES if c["name"] == n)


def commit(out, n):
    s = "sed -i 's/loadUser(id: string)/loadUser(id: string, tenant: string)/' src/user.ts"
    jobs = [(d, dict(named("git-sed-and-commit"), name=f"commit-{d}-{i}", change=g.sh(f"{s}; sleep {d}; git commit -qam sig"))) for d in (0, 0.05, 0.1, 0.2, 0.5, 1.0) for i in range(n)]
    with cf.ThreadPoolExecutor(6) as ex:
        rows = list(ex.map(lambda j: (j[0], g.run(j[1], out, False)), jobs))
    by = collections.defaultdict(list)
    for d, r in rows:
        by[d].append(r.get("b_verdict"))
    for d, v in by.items():
        print(f"{d:>5} s between edit and commit: told {v.count('right')} of {len(v)}")


def tick(out, n):
    base = named("overlap-new-file")
    for poll in (False, True):
        def one(i):
            d = (i + random.random()) * 10 / n
            # cat: not "overlap", which waits for a quiet phase of the tick
            return g.run(dict(base, cat="timing", name=f"tick-{poll}-{i}", poll=poll, wait=3, change=lambda x: (time.sleep(d), base["change"](x))), out, False)
        with cf.ThreadPoolExecutor(10) as ex:
            rows = list(ex.map(one, range(n)))
        lost = sum(r.get("b_verdict") == "missed" for r in rows)
        print(f"{'polling' if poll else 'file events'}: warning taken back before it was heard {lost} of {n} ({', '.join(sorted({r.get('watch', '?') for r in rows}))})")


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("what", choices=["commit", "tick"])
    p.add_argument("--n", type=int, default=0)
    a = p.parse_args()
    out = tempfile.mkdtemp(prefix="git-news-timing-")
    commit(out, a.n or 5) if a.what == "commit" else tick(out, a.n or 40)
