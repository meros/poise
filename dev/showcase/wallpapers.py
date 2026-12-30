"""The wallpapers of docs/NOCTALIA.md, drawn: wallpapers.py <folder> dawn|desert|aurora (needs numpy, pillow)."""
import sys, numpy as np
from PIL import Image
W,H=3200,1800
rng=np.random.default_rng
def c(h): h=h.lstrip('#'); return np.array([int(h[i:i+2],16) for i in (0,2,4)],float)/255
X,Y=np.meshgrid(np.linspace(0,W/H,W,dtype=np.float32),np.linspace(0,1,H,dtype=np.float32))
def ramp(t,stops):
    p=[s[0] for s in stops]; cs=np.array([c(s[1]) for s in stops])
    return np.stack([np.interp(t,p,cs[:,k]) for k in range(3)],-1).astype(np.float32)
def over(img,col,a): a=a[...,None]; return img*(1-a)+np.asarray(col,np.float32)*a
def aa(d,w=1.3/H): return np.clip(.5-d/w/2,0,1)
def line(seed,octs,rough=.55,f0=1.2):
    r=rng(seed); x=np.linspace(0,W/H,W); y=np.zeros(W); a=1;f=f0
    for _ in range(octs):
        for k in range(2): y+=a*np.sin(x*f*(1+r.random()*.6)*3.1+r.random()*7)*r.uniform(.4,1)
        a*=rough; f*=2.05
    return y/np.abs(y).max()
def grain(img,s=.006,seed=9): return img+rng(seed).normal(0,s,(H,W,1)).astype(np.float32)
def save(n,img): Image.fromarray((np.clip(grain(img),0,1)*255+.5).astype(np.uint8)).save(sys.argv[1]+'/'+n+'.png')

def dawn():
    # Paper hills in morning mist, a large pale sun.
    img=ramp(Y,[(0,'#e9dfe6'),(.35,'#f6e3dc'),(.62,'#fbeade'),(1,'#faf4ed')])
    d=np.hypot(X-1.18,Y-.40)
    img=over(img,c('#ffd9b8'),.55*np.exp(-(d/.42)**2)); img=over(img,c('#ea9d87'),.92*aa(d-.150))
    cols=['#e6cdd0','#d9b8c4','#c3a3bd','#a08bb0','#7a7399','#56667f','#2f5f73']
    for i,col in enumerate(cols):
        t=i/(len(cols)-1); y=.50+.40*t**1.12+(.075-.02*t)*line(20+i*3,4,.42,.55+.25*t)
        m=aa(y[None,:]-Y); depth=np.clip((Y-y[None,:])/.22,0,1)
        colr=c(col)*(1-depth[...,None]*.55)+c('#f7e6df')*(depth[...,None]*.55)
        img=img*(1-m[...,None])+colr*m[...,None]
    return img
def desert():
    # Bauhaus sun over layered mesas, in the warm colours of the palette.
    img=ramp(Y,[(0,'#32302f'),(.30,'#5a3a2e'),(.52,'#a8512c'),(.70,'#d9822b'),(1,'#e8a53c')])
    cx,cy=.62,.50
    d=np.hypot(X-cx,Y-cy)
    for r,col,a in [(.44,'#d65d0e',.30),(.355,'#d9701c',.45),(.275,'#e78a2a',.7),(.195,'#fabd2f',1)]:
        img=over(img,c(col),a*aa(d-r))
    cols=['#b4532a','#91402a','#6b3128','#482826','#2a2220']
    for i,col in enumerate(cols):
        t=i/4; r=rng(40+i); x=X[0]; y=np.full(W,.60+.105*i)
        # Mesas: flat tops with steep sides.
        for _ in range(5-i//2):
            m0=r.uniform(-.1,1.85); w=r.uniform(.07,.24); h=r.uniform(.05,.15)*(1-.35*t); s=r.uniform(.012,.035)
            top=1/(1+np.exp((np.abs(x-m0)-w)/s)); y=np.minimum(y,.60+.105*i-h*top)
        y=y+.006*line(80+i,6,.7,3)
        m=aa(y[None,:]-Y); shade=np.clip((Y-y[None,:])/.3,0,1)*.28
        img=img*(1-m[...,None])+(c(col)*(1-shade[...,None]))*m[...,None]
    return img
def aurora():
    img=ramp(Y,[(0,'#1d2430'),(.5,'#2b3648'),(.75,'#4a617a'),(1,'#5e7f94')])
    r=rng(5); st=np.zeros((H,W),np.float32)
    for _ in range(700):
        x,y=r.integers(2,W-2),int(r.random()**1.4*H*.62)+2; b=r.random()**3
        st[y-1:y+2,x-1:x+2]+=b*np.array([[.15,.4,.15],[.4,1,.4],[.15,.4,.15]])
    img=over(img,c('#eceff4'),np.clip(st,0,1)*.8)
    # Curtains: each has a sharp lower edge, and rays that fade upwards.
    for col,base,amp,s,g,h in [('#b48ead',.30,.07,23,.50,.20),('#a3be8c',.42,.10,3,1.0,.26),('#8fbcbb',.50,.09,17,.95,.22)]:
        curve=base+amp*line(s,2,.4,.75); ray=.75+.25*line(s+50,5,.8,5)
        env=np.clip(.50+.75*line(s+90,2,.5,.55),0,1)
        up=curve[None,:]-Y
        a=np.where(up>0,np.exp(-up/(h*.62*ray[None,:])),np.exp(up/.022))*env[None,:]*(.8+.2*ray[None,:])*g
        img=over(img,c(col),np.clip(a*.8,0,1))
    # Mountains cut from paper, each with a lit and a dark side, the far ones first.
    r=rng(21); sets=[('#6f87a3','#54698a',[(.10,.70),(.50,.60),(1.02,.66),(1.52,.63)]),
                     ('#4c5d78','#3b4a62',[(.30,.80),(.79,.755),(1.27,.79),(1.76,.77)]),
                     ('#2e3646','#252c39',[(.05,.87),(.56,.90),(1.06,.865),(1.60,.89)])]
    for i,(lit,dark,peaks) in enumerate(sets):
        for j in r.permutation(len(peaks)):
            px,py=peaks[j]; k=i*7+j; sl,sr=r.uniform(.52,.72,2)
            y=py+np.where(X[0]<px,(px-X[0])*sl,(X[0]-px)*sr)+.004*line(k+70,7,.75,6)*np.clip(np.abs(X[0]-px)/.03,0,1)
            m=aa(y[None,:]-Y)
            zig=.012*np.sin((Y-py)*60+k)+.006*np.sin((Y-py)*140+k)
            side=aa(X-(px+(Y-py)*.28+zig*np.clip((Y-py)/.02,0,1)))
            body=c(dark)*(1-side[...,None])+c(lit)*side[...,None]
            if i<2:
                cap=py+.060+.022*np.abs(np.sin((X-px)*42+k))-.012*np.cos((X-px)*95)
                sn=aa(Y-cap)[...,None]*(1 if i==0 else .92)
                body=body*(1-sn)+(c('#eceff4')*side[...,None]+c('#aebdd0')*(1-side[...,None]))*sn
            fog=np.clip((Y-py-.10)/.22,0,1)*(.5 if i<2 else 0)
            body=body*(1-fog[...,None])+c('#5e7f94')*fog[...,None]
            img=img*(1-m[...,None])+body*m[...,None]
    return img

for n in sys.argv[2:]: save(n,globals()[n]())
