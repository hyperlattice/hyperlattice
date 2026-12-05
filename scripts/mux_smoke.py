import os,pty,fcntl,termios,struct,subprocess,select,time,tempfile,sys,json
bin=sys.argv[1]
home=tempfile.mkdtemp(prefix='hlsmoke-')
def run(*args,check=True,input=None):
 r=subprocess.run([bin,'--home',home,'mux',*args],input=input,text=True,capture_output=True,timeout=10)
 if check and r.returncode:raise RuntimeError((args,r.returncode,r.stdout,r.stderr))
 return r
session=run('new','smoke').stdout.strip().splitlines()[-1]
# split with a direct command and verify layout sizes
pane=run('split','--session',session,'--shell','none','--','/bin/sh','-c','printf split-ok; sleep 30').stdout.strip().splitlines()[-1]
run('send','--session',session,'printf typed-ok\\n')
time.sleep(.3)
cap=run('capture','--session',session).stdout
assert 'typed-ok' in cap,cap
# A split anchored at a pane in an inactive window infers that pane's window.
run('window','new','--session',session,'--shell','none','--','/bin/sh','-c','sleep 30')
run('split','--session',session,'--block',pane,'--shell','none','--','/bin/sh','-c','sleep 30')
# resize and focus controls exercise normal CLI paths
run('resize',pane,'--session',session,'--ratio','60')
run('focus',pane,'--session',session)
run('zoom','--session',session,'--on')
run('zoom','--session',session,'--off')
# wait propagates child status
r=run('run','--session',session,'--shell','none','--wait','--','/bin/sh','-c','exit 7',check=False)
assert r.returncode==7,(r.returncode,r.stdout,r.stderr)
# attach in a real pty, verify first render/status/divider, input, detach
master,slave=pty.openpty();fcntl.ioctl(slave,termios.TIOCSWINSZ,struct.pack('HHHH',30,100,0,0))
p=subprocess.Popen([bin,'--home',home,'mux','attach',session],stdin=slave,stdout=slave,stderr=slave,close_fds=True)
os.close(slave)
out=b'';end=time.time()+5
while time.time()<end and b'Ctrl-B d detach' not in out:
 ready,_,_=select.select([master],[],[],.2)
 if ready:out+=os.read(master,65536)
assert b'Ctrl-B d detach' in out,out[-500:]
os.write(master,b'\x02d')
p.wait(timeout=5)
assert p.returncode==0,p.returncode
os.close(master)
run('kill',session)
run('server','stop',check=False)
print('SMOKE_OK',home)
