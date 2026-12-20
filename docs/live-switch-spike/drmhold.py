import os,sys,struct,fcntl,array,signal,time,ctypes
# refuses anything but the vkms test card
import glob
card=[c for c in glob.glob('/sys/class/drm/card?') if '/faux/' in os.path.realpath(c)][0].split('/')[-1]
def io(n,size):return 3<<30|size<<16|0x64<<8|n
def call(fd,n,fmt,*v):
    b=bytearray(struct.pack(fmt,*v));fcntl.ioctl(fd,io(n,len(b)),b,True);return struct.unpack(fmt,b)
def res(fd):
    f='<4Q8I';r=call(fd,0xA0,f,0,0,0,0,*[0]*8)
    a=[array.array('I',[0]*max(1,n)) for n in r[4:8]]
    call(fd,0xA0,f,*[x.buffer_info()[0] for x in a],*r[4:8],0,0,0,0)
    return a[1],a[2] # crtcs, connectors
MODE='<4I5H5H2I32s'.replace('4I5H5H','I10H').replace('2I','3I')
def mode(fd,conn):
    f='<4Q12I';r=call(fd,0xA7,f,0,0,0,0,0,0,0,0,conn,0,0,0,0,0,0,0);n=r[4]
    m=ctypes.create_string_buffer(68*n)
    call(fd,0xA7,f,0,ctypes.addressof(m),0,0,n,0,0,0,conn,0,0,0,0,0,0,0);return m.raw[:68]
CR='<Q7I68s'
def getcrtc(fd,c):
    r=call(fd,0xA1,CR+'',0,0,c,0,0,0,0,0,b'\0'*68);return r[3],r[7]
def show(fd,c,conn,m):
    w,=struct.unpack_from('<H',m,4);h,=struct.unpack_from('<H',m,14)
    d=call(fd,0xB2,'<6IQ',h,w,32,0,0,0,0)
    fb=call(fd,0xAE,'<7I',0,w,h,d[5],32,24,d[4])[0]
    a=array.array('I',[conn]);call(fd,0xA2,CR,a.buffer_info()[0],1,c,fb,0,0,0,1,m);return fb
def child(fd,c,conn,m,tag):
    p=os.fork()
    if p==0:
        fb=show(fd,c,conn,m);print(f'  {tag}: shows fb {fb}',flush=True);time.sleep(99)
    time.sleep(.5);os.kill(p,signal.SIGKILL);os.waitpid(p,0)
path='/dev/dri/'+card;print('card',path)
for held in(True,False):
    fd=os.open(path,os.O_RDWR|os.O_CLOEXEC);crtcs,conns=res(fd);c=crtcs[0];conn=conns[0];m=mode(fd,conn)
    print('device also held by another process' if held else 'only the compositor holds the device')
    child(fd,c,conn,m,'compositor A, then kill -9')
    if held:
        print('  after kill: (fb, mode_valid) =',getcrtc(fd,c))
        child(fd,c,conn,m,'compositor B on the same device handle')
        print('  after kill: (fb, mode_valid) =',getcrtc(fd,c))
    os.close(fd)
    fd=os.open(path,os.O_RDWR);print('  after every handle is closed: (fb, mode_valid) =',getcrtc(fd,c));os.close(fd)
    if held:continue
