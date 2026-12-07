import json, sys, collections
c=collections.Counter(); b=collections.Counter()
for line in open(sys.argv[1], 'rb'):
    ev=json.loads(line); k=next(iter(ev['id'].keys()))
    c[k]+=1; b[k]+=len(line)
for k,v in b.most_common(): print(f"{k:28s} n={c[k]:8d} bytes={v:11d} avg={v//c[k]}")
