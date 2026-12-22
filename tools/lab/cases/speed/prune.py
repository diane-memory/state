"""prune.py AGED OUT: the same log with a latest snapshot that forgets what is over for more than a day"""
import sqlite3,json,os,sys,shutil,pathlib
src,dst=map(pathlib.Path,sys.argv[1:3]); shutil.rmtree(dst,ignore_errors=True); dst.mkdir(); shutil.copytree(src/"data",dst/"data"); shutil.copy(src/"live.tsv",dst/"live.tsv")
c=sqlite3.connect(dst/"data/state.db"); q,data=c.execute('select seq,data from snapshots order by seq desc limit 1').fetchone(); s=json.loads(data); ag=s['agents']; now=max(a['last_seen'] for a in ag.values()); D=86400000
ended=lambda a: ag.get(a,{}).get('status')=='ended'
s['notifications']={k:n for k,n in s['notifications'].items() if not ended(n['agent'])}
s['conflicts']={k:x for k,x in s['conflicts'].items() if (now-(x.get('resolved_at') or 0)<D if x['status']!='open' else (not all(ended(a) for a in x['agents']) or now-x['created']<D))}
s['touches']={r:m for r,m in ((r,{a:t for a,t in m.items() if now-max(t['last_write'],t['last_read'])<D}) for r,m in s['touches'].items()) if m}
s['files']={r:{w:f for w,f in m.items() if '/wt/' not in w or os.path.isdir(w)} for r,m in s['files'].items()}; s['worktrees']={w:x for w,x in s['worktrees'].items() if os.path.isdir(w)}
s['agents']={k:a for k,a in ag.items() if a['status']!='ended' or now-a['last_seen']<D}
c.execute('delete from snapshots'); c.execute('insert into snapshots values(?,?,?)',(q,now,json.dumps(s,separators=(',',':'),ensure_ascii=False).encode())); c.commit(); print(len(s['agents']),'agents')
