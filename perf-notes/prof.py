import subprocess,sys,os,re,collections
S=os.path.dirname(os.path.abspath(__file__)); b,c,n=sys.argv[1],sys.argv[2],int(sys.argv[3]); foc=sys.argv[4] if len(sys.argv)>4 else None
env=dict(os.environ,HOME=S+'/home',GRAPHIFY_NO_TIPS='1',GW='4',GOMAXPROCS='4',GRAPHIFY_OUT=S+'/o-p')
self_=collections.Counter(); inc=collections.Counter(); tot=0
IDLE=re.compile(r'__psynch|__ulock|semwait|mach_msg|__workq|kevent|_join|__semw')
def dem(x):
    x=re.sub(r'\s+\(in .*','',x)
    if x.startswith('Thread_'): return 'Thread'
    if not x.startswith('_R'): return x
    parts=[]; i=2
    while i<len(x):
        m=re.compile(r'C?s[0-9A-Za-z]*?_(?=[0-9])').match(x,i)
        if m and x[i-1]!='B': i=m.end(); continue
        m=re.compile(r'([0-9]+)_?').match(x,i)
        if m and 1<int(m[1])<60 and i+len(m[0])+int(m[1])<=len(x) and re.match(r'[A-Za-z_]',x[m.end():]):
            q=x[m.end():m.end()+int(m[1])]; i=m.end()+int(m[1])
            if q not in('core','alloc','std','graphify','extract'): parts.append(q)
            continue
        i+=1
    return '::'.join(parts)[:100] or x[:80]
for _ in range(n):
    subprocess.run(['rm','-rf',S+'/o-p'])
    p=subprocess.Popen([S+'/'+b,'build',S+'/c/'+c],env=env,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
    f=S+'/smp.txt'; subprocess.run(['sample',str(p.pid),'3','1','-file',f,'-mayDie'],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL); p.wait()
    st=[]; rows=[]
    for l in open(f,errors='replace'):
        if l.startswith('Total number'): break
        m=re.match(r'^(    [ +!:|]*)(\d+) (.*)$',l)
        if m: rows.append((len(m[1]),int(m[2]),dem(m[3])))
    for i,(d,k,name) in enumerate(rows):
        while st and st[-1][0]>=d: st.pop()
        ch=0;j=i+1
        while j<len(rows) and rows[j][0]>d:
            if rows[j][0]==d+2: ch+=rows[j][1]
            j+=1
        s=k-ch; st.append((d,name))
        if s>0 and not IDLE.search(name):
            names=[x[1] for x in st]
            if foc and not any(foc in x for x in names): continue
            tot+=s; self_[name]+=s
            for x in set(names): inc[x]+=s
print('cpu ms/run',tot/n)
print('SELF'); [print(f'{v*100/tot:5.1f} {k}') for k,v in self_.most_common(28)]
print('INCL'); [print(f'{v*100/tot:5.1f} {k}') for k,v in inc.most_common(75)]
