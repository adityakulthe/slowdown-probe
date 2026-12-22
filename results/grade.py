"""Grades guest-cases output. Rules written 2026-12-22 23:08, before the results were read."""
import json,re,sys
O,L,I,A,D,M,S='others_on_host','own_cpu_limit','cpu_limit_inside_container','cpu_limit_above_container','disk_wait','memory_wait','hypervisor_steal'
TEXT={'because of others on the host':O,"this container's own CPU limit":L,'a CPU limit on a part of this container':I,'waiting for memory':M,'a CPU limit set above this container':A,'waiting for disk':D,'hypervisor steal':S}
MAYBE_O={'own_threads_or_others','mixed_with_limit','outside_not_identified','wait_not_split','averaged_over_cpus'}
MIX=['others may have added to the limit','its own threads or others','others or a CPU limit that is not visible','from inside or outside','may hide a longer wait']
OWN='its own threads waited for each other'
# case prefix -> (needed cause, others needed: no/doubt/cause/any, causes allowed)
R=[('idle:',None,'no',set()),('neighbour: box',O,'cause',{O}),('neighbour, quiet',None,'any',{O}),('neighbour on other',None,'no',set()),
('own limit 50000:',L,'no',{L}),('own limit 50000 and',L,'doubt',{L,O}),('limit 50000 on the parent group: ',A,'no',{A}),('own threads:','own','no',set()),
('disk:',D,'no',{D}),('own threads, small','own','any',{O}),('neighbour, bursty',O,'cause',{O}),('limit not reached',O,'cause',{O}),
('limit 50000 on the parent group and',A,'doubt',{A,O}),('limit 0.2 cores on the parent',A,'any',{A,O}),('short wide bursts:',L,'no',{L}),('short wide bursts and',L,'doubt',{L,O}),
('very small limit',None,'no',set()),('groups inside: ',I,'no',{I}),('groups inside and',O,'cause',{O}),('frozen','frozen','no',set()),
('many own','own','any',{O}),('web mode',O,'cause',{O}),('memory:',M,'no',{M,D}),('one CPU',None,'doubt',{O,I}),('low CPU',O,'cause',{O}),
('whole machine','part','no',set()),('one short pause',None,'no',set()),('own limit 0.2 cores and',L,'doubt',{L,O}),('limit inside and',I,'doubt',{I,O}),
('real steal: ',S,'no',{S}),('real steal, box',S,'any',{S,O}),('real steal, quiet',None,'any',{S,O}),('real steal and neighbour',S,'doubt',{S,O}),('real steal and own',L,'any',{L,S,O})]
def steal(b,a):
  g=lambda t:{l.split()[0]:int(l.split()[8]) for l in t if l.startswith('cpu')}
  b,a=g(b),g(a); return sum(a[k]-b[k] for k in a if k!='cpu')/100
rows=[]
for block in open(sys.argv[1]).read().split('--- stat before')[1:]:
  pre,rest=block.split('=== CASE ',1); body,_,post=rest.partition('--- stat after'); st=steal(pre.splitlines(),post.splitlines())
  name=body.split(' | round')[0]; rnd=int(re.search(r'round (\d)',body)[1]); j=re.search(r'^\{"verdict".*$',body,re.M); sizes={}
  if j:
    d=json.loads(j[0]); v,c,u,sizes=d['verdict'],set(d['causes']),set(d['unclear']),d['sizes_seconds']; may_o=bool(u&MAYBE_O); own='own_threads_competing' in u or 'own_threads_or_others' in u
    fr='probe_did_not_run' in u; part='only_part_measured' in u; may_s='steal_on_one_cpu' in u or 'work_rate_low' in u or 'work_rate_varied' in u
  else:
    m=re.search(r'VERDICT: (.*)',body); t=m[1] if m else body; v=t; full=body
    c={x for k,x in TEXT.items() if k in t and 'VERDICT' in body} if m else {x for x in TEXT.values() if re.search(x,body)}
    u=t; may_o=any(x in t for x in MIX); own=OWN in t or 'its own threads or others' in t; fr='did not run for a while' in t; part='not known if the whole' in t; may_s='steal' in t or 'same work took' in t
  if name.startswith('web mode'): c={O} if ('others_on_host' in body and 'because of others on the host' in body) else c
  need,o,allow=next(r[1:] for r in R if name.startswith(r[0]))
  has=need is None or need in c or (need=='own' and own) or (need=='frozen' and fr) or (need=='part' and part)
  oth=o in('no','any') or O in c or (o=='doubt' and may_o)
  extra=c-allow
  real=st>=0.5 and S in extra  # rule added 23:30, after the first 16 text answers were seen, before any totals
  if real: extra=extra-{S}; c=c-{S}
  quiet='no_slowdown' in v or 'no slowdown seen' in v; cannot='cannot' in v
  if extra: g='WRONG names '+','.join(extra)
  elif need is None and o=='no' and c==set(): g='right' if quiet or real or 'only' in name or 'only the probe' in name else 'vague'
  elif has and oth: g='right'
  elif quiet and need: g='WRONG says nothing seen'
  elif cannot or (need==S and may_s) or (need==O and may_o): g='vague'
  else: g='WRONG leaves out '+(str(need) if not has else 'others')
  if real: g+=' (+real steal)'
  rows.append((name[:62],rnd,g,round(st,2),v if j else v[:150],sorted(c),u if j else '',sizes))
from collections import OrderedDict,Counter
t=OrderedDict()
for r in rows: t.setdefault(r[0],[]).append(r)
for n,rs in t.items(): print(f'{n:63}',Counter(r[2] for r in rs).most_common(),'steal s',[r[3] for r in rs])
print(Counter(r[2].split()[0] for r in rows),len(rows)); print()
for r in rows:
  if not r[2].startswith('right') or '-v' in sys.argv: print(r)
