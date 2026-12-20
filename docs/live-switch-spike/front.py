#!/usr/bin/env python3
"""Throwaway spike: a Wayland front that owns client sockets, keeps a ledger of live protocol
objects, and replays it into a fresh compositor when the old one goes away."""
import glob,os,re,select,socket,struct,sys,time,xml.etree.ElementTree as ET
R='/home/meros/.local/share/cargo/registry/src/index.crates.io-1949cf8c6b5b557f'
I={}
for f in [R+'/wayland-server-0.31.14/wayland.xml']+sorted(glob.glob(R+'/wayland-protocols*-0.3*/**/*.xml',recursive=True))+['/home/meros/git/personal/poise/crates/poise-backend/protocols/wlrfx-background-effect-shape-v1.xml']:
    for i in ET.parse(f).getroot().iter('interface'):
        if i.get('name') in I and len(I[i.get('name')]['req'])>=len(i.findall('request')): continue
        d={'req':[],'ev':[]}
        for tag,k in(('request','req'),('event','ev')):
            for m in i.findall(tag):
                a=[]
                for x in m.findall('arg'):
                    t=x.get('type')
                    if t=='new_id' and not x.get('interface'): a+=[('string','',None),('uint','',None),('new_id','',None)]
                    else: a.append((t,x.get('name'),x.get('interface')))
                d[k].append((m.get('name'),a,m.get('type')=='destructor'))
        I[i.get('name')]=d
def dec(b,args,fds):
    o=0;r=[]
    for t,_,_ in args:
        if t=='fd': r.append(fds.pop(0)); continue
        v,=struct.unpack_from('<I',b,o);o+=4
        if t in('string','array'):
            raw=b[o:o+v];o+=(v+3)&~3
            r.append(raw if t=='array' else (None if v==0 else raw[:-1]))
        else:r.append(v)
    return r
def enc(i,op,args,vals):
    b=b'';fds=[]
    for(t,_,_),v in zip(args,vals):
        if t=='fd':fds.append(v)
        elif t=='string':
            if v is None:b+=b'\0'*4
            else:v=v+b'\0';b+=struct.pack('<I',len(v))+v+b'\0'*(-len(v)%4)
        elif t=='array':b+=struct.pack('<I',len(v))+v+b'\0'*(-len(v)%4)
        else:b+=struct.pack('<I',v&0xffffffff)
    return struct.pack('<II',i,(len(b)+8)<<16|op)+b,fds
class Conn:
    def __init__(s,k):s.k=k;s.b=b'';s.fds=[]
    def read(s):
        try:d,f,_,_=socket.recv_fds(s.k,1<<16,253,socket.MSG_CMSG_CLOEXEC)
        except OSError:return False
        s.fds+=f
        if not d:return False
        s.b+=d;return True
    def msgs(s):
        while len(s.b)>=8:
            i,w=struct.unpack_from('<II',s.b);n=w>>16
            if len(s.b)<n:return
            m=s.b[8:n];s.b=s.b[n:];yield i,w&0xffff,m
    def send(s,d,f):
        if f:n=socket.send_fds(s.k,[d],f);d=d[n:]
        if d:s.k.sendall(d)
class Obj:
    def __init__(s,cid,iface,ver):
        s.cid,s.iface,s.ver=cid,iface,ver;s.sid=None;s.made=None;s.set={};s.alive=True;s.seq=0;s.server=False
        s.cur=None;s.pend=None;s.frames=[];s.mapped=False
SERIALCFG={'xdg_surface','zwlr_layer_surface_v1','ext_session_lock_surface_v1'}
CFGOP={'xdg_surface':0,'zwlr_layer_surface_v1':0,'ext_session_lock_surface_v1':0}
TRANSIENT=re.compile('commit|damage|frame|feedback|sync|ack_configure|move|resize|show_window_menu|set_cursor|set_shape|activate|receive|finish|accept|get_registry|start_drag|grab|set_selection|set_acquire|set_release')
DEBUG=os.environ.get('FRONT_DEBUG')
class Client:
    def __init__(s,k,front):
        s.c=Conn(k);s.front=front;s.seq=0
        s.o={1:Obj(1,'wl_display',1)};s.o[1].sid=1
        s.ledger=[];s.globals={};s.reg=None;s.offered=[]
        s.kbfocus=None;s.ptfocus=None;s.acked=set();s.valid=set()
        s.attach()
    def attach(s):
        k=socket.socket(socket.AF_UNIX)
        k.connect(s.front.up);s.u=Conn(k);s.bysid={1:s.o[1]};s.next=2;s.free=[];s.gmap={};s.seen={};s.replaying=False
    def newsid(s):
        if s.free:return s.free.pop(0)
        s.next+=1;return s.next-1
    # client -> server
    def up(s,ob,op,vals,record=True):
        name,args,dt=I[ob.iface]['req'][op];v=list(vals);made=None
        objs=[]
        for n,(t,an,ai) in enumerate(args):
            if t=='object' and v[n]:
                x=s.o.get(v[n]) if not isinstance(v[n],Obj) else v[n]
                if x is None or x.sid is None:
                    if DEBUG:print('drop',ob.iface,name,'stale arg',flush=True)
                    v[n]=0;s.stale=True
                else:objs.append(x);v[n]=x.sid;vals[n]=x
            elif t=='new_id':
                if isinstance(v[n],Obj):made=v[n]
                else:
                    if ai is None:ii=v[n-2].decode();ver=v[n-1]
                    else:ii,ver=ai,ob.ver
                    made=Obj(v[n],ii,ver);s.o[v[n]]=made;vals[n]=made
                made.sid=s.newsid();s.bysid[made.sid]=made;v[n]=made.sid
        if ob.iface=='wl_registry':
            v[0]=s.gmap.get(s.globals.get(v[0]),v[0])
        if record:
            s.seq+=1
            if made:
                made.made=(ob,op,vals);made.seq=s.seq;s.ledger.append(made)
            elif not dt and not TRANSIENT.search(name):
                key=(op,)
                if ob.iface=='wl_region' or name in('add',):key=(op,s.seq)
                if ob.iface=='wl_surface' and name=='attach':ob.pend=vals
                else:ob.set[key]=(s.seq,vals)
            if ob.iface=='wl_surface':
                if name=='commit':
                    if ob.pend:
                        ob.cur=ob.pend;ob.pend=None;ob.mapped=bool(ob.cur[0])
                if name=='frame':ob.frames.append(made)
            if dt:ob.alive=False
        s.u.send(*enc(ob.sid,op,args,v))
        return made
    def from_client(s):
        if not s.c.read():return False
        for i,op,b in s.c.msgs():
            ob=s.o.get(i)
            if ob is None:print('unknown client obj',i);return False
            name,args,dt=I[ob.iface]['req'][op]
            vals=dec(b,args,s.c.fds);s.stale=False
            if name=='ack_configure' and(vals[0] in s.acked or vals[0] not in s.valid):continue
            if ob.sid is None: # object the new server does not know: swallow
                for (t,_,ai),v in zip(args,vals):
                    if t=='new_id':s.o[v]=Obj(v,ai,ob.ver)
                if dt:
                    s.o.pop(i,None)
                    if i<0xff000000:s.ev_raw(1,1,[i])
                continue
            s.up(ob,op,vals)
        return True
    def ev_raw(s,i,op,vals,iface='wl_display'):
        s.c.send(*enc(i,op,I[iface]['ev'][op][1],vals))
    # server -> client
    def from_server(s):
        if not s.u.read():return False
        for i,op,b in s.u.msgs():s.down(i,op,b)
        return True
    def down(s,i,op,b):
        ob=s.bysid.get(i)
        if ob is None:print('unknown server obj',i,op);return
        name,args,dt=I[ob.iface]['ev'][op];v=dec(b,args,s.u.fds)
        if ob.iface=='wl_display' and name=='delete_id':
            x=s.bysid.pop(v[0],None)
            if v[0]<0xff000000:s.free.append(v[0])
            if x and not x.server:
                x.sid=None;x.alive=False
                if s.o.get(x.cid) is x:
                    del s.o[x.cid];s.ev_raw(1,1,[x.cid])
            return
        if ob.iface=='wl_display' and name=='error':print('PROTOCOL ERROR',s.bysid.get(v[0]) and s.bysid[v[0]].iface,v[1],v[2],'replaying' if s.replaying else '',flush=True)
        if ob.iface=='wl_registry':
            if name=='global':
                n=s.seen.get(v[1],0);s.seen[v[1]]=n+1;k=(v[1],n);s.gmap[k]=v[0]
                if k in s.globals.values():return  # client already knows it
                v[0]=max(s.globals,default=0)+1;s.globals[v[0]]=k
            else:
                k=next((k for k,n in s.gmap.items() if n==v[0]),None);v[0]=next((c for c,kk in s.globals.items() if kk==k),0);s.globals.pop(v[0],None)
        if CFGOP.get(ob.iface)==op:
            s.valid.add(v[0])
            if s.replaying or not ob.mapped and getattr(ob,'need_ack',False):
                ob.lastcfg=v[0]
        for n,(t,an,ai) in enumerate(args):
            if t=='object' and v[n]:
                x=s.bysid.get(v[n]);v[n]=x.cid if x and s.o.get(x.cid) is x else 0
            elif t=='new_id':
                c=0xff000000
                while c in s.o:c+=1
                x=Obj(c,ai,ob.ver);x.sid=v[n];x.server=True;s.o[c]=x;s.bysid[v[n]]=x;v[n]=c
        if ob.iface in('wl_keyboard','wl_pointer') and name in('enter','leave'):
            ob.focus=v[1] if name=='enter' else None
        if s.replaying and ob.iface in('wl_callback','wl_buffer'):
            pass
        if s.o.get(ob.cid) is not ob:return
        s.c.send(*enc(ob.cid,op,args,v))
        if ob.iface=='wl_callback':
            for x in s.ledger:
                if ob in x.frames:x.frames.remove(ob)
    def pump(s,until,t=3):
        end=time.time()+t
        while not until():
            r,_,_=select.select([s.u.k],[],[],max(0,end-time.time()))
            if not r or not s.from_server():print('replay timeout/closed');return False
        return True
    def sync(s):
        cb=Obj(0,'wl_callback',1);cb.sid=s.newsid();s.bysid[cb.sid]=cb
        s.u.send(*enc(1,0,I['wl_display']['req'][0][1],[cb.sid]));sid=cb.sid
        return s.pump(lambda:s.bysid.get(sid) is not cb)
    def replay(s):
        t0=time.time();s.u.k.close()
        live=[x for x in s.ledger if x.alive and s.o.get(x.cid) is x]
        keep=set()
        def need(x):
            if not isinstance(x,Obj) or x in keep or x.made is None:return
            p,op,vals=x.made;need(p)
            for a in vals:
                if a is not x:need(a)
            keep.add(x)
        for x in live:
            if x.iface in('wl_callback','zwp_linux_buffer_params_v1','wp_presentation_feedback'):continue
            need(x)
            for _,vals in x.set.values():
                for a in vals:need(a)
            if x.cur:need(x.cur[0])
        order=[x for x in s.ledger if x in keep];s.ledger=order
        frames=[(x,f) for x in live for f in x.frames]
        for x in list(s.o.values()):x.sid=None
        for x in order:x.sid=None
        s.o[1].sid=1;s.acked=set();s.valid=set();s.attach();s.replaying=True
        # leave old focus, retire server-made objects and one-shot callbacks
        for x in live:
            if x.iface in('wl_keyboard','wl_pointer') and getattr(x,'focus',None) in s.o:
                s.c.send(*enc(x.cid,2,I[x.iface]['ev'][2][1],[0,x.focus]));x.focus=None
                if x.iface=='wl_pointer' and x.ver>=5:s.c.send(*enc(x.cid,5,[],[]))
        ops=[];surf=[x for x in order if x.iface=='wl_surface' and x.alive]
        for x in order:ops.append((x.seq,0,x,None))
        for x in order:
            for(op,*_),(q,vals) in x.set.items():ops.append((q,1,x,(op,vals)))
        for _,kind,x,p in sorted(ops,key=lambda z:(z[0],z[1])):
            if kind==0:
                ob,op,vals=x.made;s.up(ob,op,list(vals),False)
                if ob.iface=='wl_display':s.sync()
            elif x.sid:s.up(x,p[0],list(p[1]),False)
        shells=[x for x in order if x.iface in SERIALCFG and x.alive]
        C={m[0]:n for n,m in enumerate(I['wl_surface']['req'])}
        for x in shells:x.lastcfg=None;s.surf_of(x).role=x;s.up(s.surf_of(x),C['commit'],[],False)
        s.sync()
        for x in shells:
            if x.lastcfg is not None:
                op=[m[0] for m in I[x.iface]['req']].index('ack_configure')
                s.up(x,op,[x.lastcfg],False)
        s.acked|=s.valid
        # children first so synchronized subsurfaces are cached before the parent commits
        for x in reversed(surf):
            if x.cur and x.cur[0]:
                s.up(x,C['attach'],list(x.cur),False);s.up(x,C['damage'],[0,0,1<<30,1<<30],False);s.up(x,C['commit'],[],False)
        for x in order:
            if not x.alive:
                for n,(nm,a,dt) in enumerate(I[x.iface]['req']):
                    if dt and not a:s.u.send(*enc(x.sid,n,[],[]));break
        held={x.cur[0] for x in surf if x.cur}
        for x in live:
            if x.iface=='wl_buffer' and x not in held:s.c.send(*enc(x.cid,0,[],[]))
        for x,f in frames:
            if s.o.get(f.cid) is f:s.ev_raw(f.cid,0,[int(time.time()*1000)&0xffffffff],'wl_callback');del s.o[f.cid];s.ev_raw(1,1,[f.cid])
            x.frames=[]
        ok=s.sync();s.replaying=False
        print(f'replayed {len(order)} objects, {len(ops)} requests, {len(surf)} surfaces in {(time.time()-t0)*1e3:.1f} ms ok={ok}',flush=True)
        return ok
    def surf_of(s,x):
        for a in x.made[2]:
            if isinstance(a,Obj) and a.iface=='wl_surface':return a
class Front:
    def __init__(s,listen,up):
        s.up=up;s.l=socket.socket(socket.AF_UNIX)
        if os.path.exists(listen):os.unlink(listen)
        s.l.bind(listen);s.l.listen(32);s.cl=[]
    def wait(s):
        t=time.time()
        while time.time()-t<30:
            try:
                k=socket.socket(socket.AF_UNIX);k.connect(s.up);pid=struct.unpack('3i',k.getsockopt(socket.SOL_SOCKET,socket.SO_PEERCRED,12))[0];k.close()
                if pid!=getattr(s,'pid',None):s.pid=pid;return True
                time.sleep(.005)
            except OSError:time.sleep(.005)
    def run(s):
        s.wait()
        while 1:
            m={}
            for c in s.cl:m[c.c.k]=(c,0);m[c.u.k]=(c,1)
            r,_,_=select.select([s.l]+list(m),[],[])
            lost=[]
            for k in r:
                if k is s.l:s.cl.append(Client(k.accept()[0],s));continue
                c,side=m[k]
                if c not in s.cl:continue
                try:ok=c.from_server() if side else c.from_client()
                except (BrokenPipeError,ConnectionResetError):ok=False;side=1
                if ok:continue
                if side:lost.append(c)
                else:print('client left',flush=True);s.cl.remove(c);c.u.k.close();c.c.k.close()
            if lost:
                t=time.time();print('compositor gone, waiting',flush=True);s.wait();print(f'new compositor after {(time.time()-t)*1e3:.0f} ms',flush=True)
                for c in list(s.cl):
                    try:c.replay()
                    except (BrokenPipeError,ConnectionResetError) as e:print('replay failed',e,flush=True)
Front(sys.argv[1],sys.argv[2]).run()
