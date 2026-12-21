import sys,re,collections
"""prof.py FILE ROOTREGEX: share of samples per deepest state:: frame and per inclusive state:: function, for threads containing ROOTREGEX"""
t=open(sys.argv[1],errors="replace").read(); root=re.compile(sys.argv[2])
deep=collections.Counter(); inc=collections.Counter(); n=0
for smp in re.split(r"^=== \d+\n",t,flags=re.M):
    threads=re.split(r"(?=^#0 )",smp,flags=re.M)
    for th in threads:
        if not root.search(th): continue
        n+=1; seen=set(); d=None
        for l in th.split("\n"):
            m=re.search(r"\b(state::[\w:#{}]+).* at (src/\w+\.rs:\d+)",l)
            if m:
                f=re.sub(r"\{closure[^}]*\}|::\{impl#\d+\}","",m[1]).rstrip(":"); f=re.sub(":+","::",f)
                if d is None: d=f"{f} {m[2]}"
                if f not in seen: seen.add(f); inc[f]+=1
        deep[d]+=1
print("samples",n); print("-- deepest State line"); [print(f"{100*c/n:5.0f}%  {k}") for k,c in deep.most_common(14)]
print("-- inclusive"); [print(f"{100*c/n:5.0f}%  {k}") for k,c in inc.most_common(16)]
