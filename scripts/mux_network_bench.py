#!/usr/bin/env python3
"""Measure mux attach latency and server-to-client frame bytes through a rate-limited TCP proxy."""
import argparse, fcntl, json, os, pty, select, socket, statistics, struct, subprocess, tempfile, termios, threading, time
from pathlib import Path


def statm_rss(pid):
    try:
        return int(Path(f'/proc/{pid}/statm').read_text().split()[1]) * os.sysconf('SC_PAGE_SIZE')
    except (FileNotFoundError, IndexError, ValueError):
        return 0

def process_tree(root):
    parents = {}
    for entry in Path('/proc').iterdir():
        if not entry.name.isdigit():
            continue
        try:
            stat = (entry / 'stat').read_text()
            parents[int(entry.name)] = int(stat[stat.rfind(')') + 2:].split()[1])
        except (FileNotFoundError, ProcessLookupError, IndexError, ValueError, PermissionError):
            pass
    seen = {root}
    changed = True
    while changed:
        changed = False
        for pid, ppid in parents.items():
            if ppid in seen and pid not in seen:
                seen.add(pid)
                changed = True
    return seen

class RssSampler:
    def __init__(self, pid):
        self.pid = pid
        self.peak = 0
        self.server_peak = 0
        self.children_peak = 0
        self.samples = 0
        self.stop = threading.Event()
        self.thread = threading.Thread(target=self.loop, daemon=True)
    def loop(self):
        while not self.stop.is_set():
            tree = process_tree(self.pid)
            total = sum(statm_rss(pid) for pid in tree)
            server = statm_rss(self.pid)
            self.peak = max(self.peak, total)
            self.server_peak = max(self.server_peak, server)
            self.children_peak = max(self.children_peak, total - server)
            self.samples += 1
            time.sleep(.01)
    def __enter__(self):
        self.thread.start()
        return self
    def __exit__(self, *args):
        self.stop.set()
        self.thread.join()
        tree = process_tree(self.pid)
        total = sum(statm_rss(pid) for pid in tree)
        server = statm_rss(self.pid)
        self.peak = max(self.peak, total)
        self.server_peak = max(self.server_peak, server)
        self.children_peak = max(self.children_peak, total - server)

def wait_file(path, timeout=5):
    end=time.time()+timeout
    while time.time()<end:
        if path.exists(): return
        time.sleep(.01)
    raise TimeoutError(path)

def cli(binary, home, *args, env=None, timeout=10):
    result=subprocess.run([binary,'--home',home,'mux',*args],text=True,capture_output=True,env=env,timeout=timeout)
    if result.returncode:
        raise RuntimeError(f"{args}: {result.stdout}\n{result.stderr}")
    return result.stdout

def ensure_writer():
    path=Path(f'/tmp/hlmux-bench-writer-v9-{os.getuid()}')
    if path.exists(): return str(path)
    source_path=Path(str(path)+'.c')
    source=r'''
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <sys/ioctl.h>

static int write_all(const char *data, size_t len) {
    size_t offset = 0;
    while (offset < len) {
        ssize_t rc = write(1, data + offset, len - offset);
        if (rc <= 0) return 1;
        offset += (size_t)rc;
    }
    return 0;
}

static int log_line(char *line, size_t size, unsigned long long sequence) {
    unsigned long long id = sequence * 1103515245ULL + 12345ULL;
    return snprintf(
        line,
        size,
        "2026-12-09T07:%02llu:%02lluZ INFO worker-%02llu request completed id=%08llx duration=%llums status=%s path=/api/v1/jobs/%05llu\n",
        (sequence / 60) % 60,
        sequence % 60,
        sequence % 32,
        id & 0xffffffffULL,
        8 + (sequence % 97),
        sequence % 11 == 0 ? "retry" : "ok",
        sequence % 100000
    );
}

int main(int argc, char **argv) {
    if (argc != 4) return 2;
    long long total = atoll(argv[1]);
    const char *release = argv[2];
    int mode = atoi(argv[3]);
    const char alphabet[] = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    while (access(release, F_OK) != 0) usleep(1000);
    char chunk[8192];
    long long written = 0;
    if (mode == 4 || mode == 5 || mode == 6 || mode == 7) {
        unsigned long long sequence = 0;
        while (written < total) {
            if (mode == 7) {
                if (write_all("\x1b[H", 3)) return 1;
                written += 3;
                int repaint_rows = 50;
                size_t repaint_width = 119;
                struct winsize ws;
                if (ioctl(1, TIOCGWINSZ, &ws) == 0) {
                    if (ws.ws_row > 2) repaint_rows = ws.ws_row - 2;
                    if (ws.ws_col > 1 && ws.ws_col < 120) repaint_width = ws.ws_col - 1;
                }
                for (int row = 0; row < repaint_rows && written < total; row++) {
                    char line[128];
                    int len = snprintf(line, sizeof(line), "FRAME%06llu ROW%02d ", sequence, row);
                    if (len <= 0) return 1;
                    size_t pos = (size_t)len;
                    while (pos < repaint_width) line[pos] = alphabet[(sequence + (unsigned long long)row + pos) % 62], pos++;
                    line[pos++] = '\n';
                    size_t amount = pos;
                    if (total - written < (long long)amount) amount = (size_t)(total - written);
                    if (write_all(line, amount)) return 1;
                    written += (long long)amount;
                }
                sequence++;
                usleep(10000);
                continue;
            }
            char line[256];
            int len = log_line(line, sizeof(line), sequence++);
            if (len <= 0) return 1;
            size_t amount = (size_t)len;
            if (total - written < (long long)amount) amount = (size_t)(total - written);
            if (write_all(line, amount)) return 1;
            written += (long long)amount;
            if (mode != 6) usleep(mode == 5 ? 1000 : 10000);
        }
        if (write_all("\nMUXDELTAEND\n", 13)) return 1;
        for (;;) {
            if (write_all(" \b", 2)) return 1;
            usleep(100000);
        }
    }
    while (written < total) {
        size_t amount = sizeof(chunk);
        if (total - written < (long long)amount) amount = (size_t)(total - written);
        if (mode == 2) {
            size_t pos = 0;
            if (written == 0) {
                const char escape[] = "\033[32m";
                for (size_t i = 0; i < 5 && pos < amount; i++) chunk[pos++] = escape[i];
            }
            long long visible = written > 0 ? written - 5 : 0;
            for (; pos < amount; pos++) chunk[pos] = alphabet[(visible + (long long)pos - (written == 0 ? 5 : 0)) % 62];
        } else if (mode == 1) {
            for (size_t i = 0; i < amount; i++) chunk[i] = alphabet[(written + (long long)i) % 62];
        } else if (mode == 3) {
            size_t pos = 0;
            while (pos < amount) {
                char line[256];
                unsigned long long sequence = (unsigned long long)(written + (long long)pos) / 97;
                int len = log_line(line, sizeof(line), sequence);
                if (len <= 0) return 1;
                for (size_t i = 0; i < (size_t)len && pos < amount; i++) chunk[pos++] = line[i];
            }
        } else {
            memset(chunk, 'x', amount);
        }
        if (write_all(chunk, amount)) return 1;
        written += (long long)amount;
    }
    sleep(120);
    return 0;
}
'''

    source_path.write_text(source)
    result=subprocess.run(['cc','-O2','-o',str(path),str(source_path)],capture_output=True)
    if result.returncode: raise RuntimeError('writer compile failed')
    return str(path)

def writer_mode(workload): return {'uniform':'0','mixed':'1','styled':'2','logs':'3','paced-logs':'4','fast-logs':'5','burst-logs':'6','repaint':'7'}[workload]

class Proxy:
    def __init__(self, upstream_host, upstream_port, rate_bytes):
        self.upstream=(upstream_host,upstream_port)
        self.rate=rate_bytes
        self.listener=socket.socket()
        self.listener.setsockopt(socket.SOL_SOCKET,socket.SO_REUSEADDR,1)
        self.listener.bind(('127.0.0.1',0))
        self.listener.listen(1)
        self.port=self.listener.getsockname()[1]
        self.server_to_client_bytes=0
        self.client_to_server_bytes=0
        self.frames=[]
        self.stop=threading.Event()
        self.thread=threading.Thread(target=self.serve,daemon=True)
    def start(self): self.thread.start()
    def close(self):
        self.stop.set()
        try: self.listener.close()
        except OSError: pass
    def tap_frame(self, byte):
        # Frame parser state is kept in a small closure-free list:
        # [needed, buffer, saw_header]
        state=self.frame_state
        state[1].extend(byte)
        while True:
            if state[0] is None:
                if len(state[1])<4: return
                state[0]=struct.unpack('<I',state[1][:4])[0]
                del state[1][:4]
            if len(state[1])<state[0]: return
            frame=bytes(state[1][:state[0]])
            del state[1][:state[0]]
            if frame:
                self.frames.append({'kind':frame[0],'bytes':len(frame)+4})
            state[0]=None
    def forward_limited(self, source, dest):
        while not self.stop.is_set():
            try: data=source.recv(1024)
            except OSError: break
            if not data: break
            self.server_to_client_bytes += len(data)
            for byte in data: self.tap_frame(bytes([byte]))
            # Account for the whole chunk before sending it. Small chunks keep
            # the shaped rate close to steady TCP packet delivery.
            time.sleep(len(data)/self.rate)
            try: dest.sendall(data)
            except OSError: break
    def forward_plain(self, source, dest):
        while not self.stop.is_set():
            try: data=source.recv(65536)
            except OSError: break
            if not data: break
            self.client_to_server_bytes += len(data)
            try: dest.sendall(data)
            except OSError: break
    def serve(self):
        try:
            client,_=self.listener.accept()
            upstream=socket.create_connection(self.upstream,timeout=5)
            self.frame_state=[None,bytearray()]
            threads=[
                threading.Thread(target=self.forward_plain,args=(client,upstream),daemon=True),
                threading.Thread(target=self.forward_limited,args=(upstream,client),daemon=True),
            ]
            for thread in threads: thread.start()
            for thread in threads: thread.join()
            client.close(); upstream.close()
        except OSError:
            pass

def attach_latency(binary, home, session, endpoint, token, rows, cols):
    master,slave=pty.openpty()
    fcntl.ioctl(slave,termios.TIOCSWINSZ,struct.pack('HHHH',rows+1,cols,0,0))
    env=os.environ.copy()
    env['HYPERLATTICE_MUX_ENDPOINT']=endpoint
    env['HYPERLATTICE_MUX_TOKEN']=token
    started=time.perf_counter()
    proc=subprocess.Popen([binary,'--home',home,'mux','attach',session],stdin=slave,stdout=slave,stderr=slave,close_fds=True,env=env)
    os.close(slave)
    latency=None; output=b''; end=time.time()+8
    client_peak_rss = statm_rss(proc.pid)
    while time.time()<end and proc.poll() is None:
        ready,_,_=select.select([master],[],[],.05)
        if ready:
            try: output += os.read(master,65536)
            except OSError: break
            client_peak_rss = max(client_peak_rss, statm_rss(proc.pid))
            if b'Ctrl-B d detach' in output:
                latency=time.perf_counter()-started
                break
    if latency is None:
        proc.kill(); os.close(master)
        raise TimeoutError('attach did not render first frame')
    os.write(master,b'\x02d')
    try: proc.wait(timeout=3)
    except subprocess.TimeoutExpired: proc.kill(); proc.wait()
    os.close(master)
    client_peak_rss = max(client_peak_rss, statm_rss(proc.pid))
    return latency,output,client_peak_rss

def one_iteration(binary, workload, rows, cols, bytes_per_pane, rate_bytes):
    binary=os.path.abspath(binary)
    with tempfile.TemporaryDirectory(prefix='hlmux-netbench-') as home:
        root=os.path.join(home,'mux'); os.makedirs(root)
        companion=os.path.join(os.path.dirname(binary),'hyperlattice-mux-server')
        server_cmd=[companion,'--root',root,'--scrollback','2000'] if os.path.exists(companion) else [binary,'--home',home,'mux','server','run','--root',root,'--scrollback','2000']
        server=subprocess.Popen(server_cmd,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        proxy=None
        try:
            wait_file(Path(root)/'server.json')
            meta=json.loads((Path(root)/'server.json').read_text())
            hostport=meta['endpoint'].removeprefix('tcp://')
            host,port=hostport.rsplit(':',1)
            proxy=Proxy(host,int(port),rate_bytes); proxy.start()
            writer=ensure_writer(); release=os.path.join(home,'start-writers')
            session=cli(binary,home,'new','bench','--shell-none=none','--',writer,'0',release,writer_mode(workload)).strip().splitlines()[-1]
            # Resize through an initial attach, then fill the resized screen deterministically.
            attach_latency(binary,home,session,meta['endpoint'],meta['token'],rows,cols)[:2]
            pane=cli(binary,home,'run','--session',session,'--shell-none=none','--',writer,str(bytes_per_pane),release,writer_mode(workload)).strip().splitlines()[-1]
            Path(release).touch()
            deadline=time.time()+10
            while time.time()<deadline:
                info=json.loads(cli(binary,home,'pane','inspect',pane,'--json'))
                if info.get('output_bytes',0)>=bytes_per_pane: break
                time.sleep(.01)
            else: raise TimeoutError('writer did not complete')
            proxy.server_to_client_bytes=0; proxy.client_to_server_bytes=0; proxy.frames=[]
            started=time.perf_counter()
            with RssSampler(server.pid) as rss:
                latency,output,client_peak_rss=attach_latency(binary,home,session,f"tcp://127.0.0.1:{proxy.port}",meta['token'],rows,cols)
            # Let the proxy finish accounting for the bytes already read upstream.
            time.sleep(.02)
            first_snapshots=[frame for frame in proxy.frames if frame['kind'] in (7,10)]
            return {
                'attach_ms':latency*1000,
                'server_to_client_bytes':proxy.server_to_client_bytes,
                'client_to_server_bytes':proxy.client_to_server_bytes,
                'snapshot_frames':first_snapshots[:4],
                'snapshot_frame_bytes':sum(frame['bytes'] for frame in first_snapshots[:1]),
                'snapshot_frame_kind':first_snapshots[0]['kind'] if first_snapshots else None,
                'pty_output_bytes':len(output),
                'server_tree_peak_rss_bytes':rss.peak,
                'server_peak_rss_bytes':rss.server_peak,
                'children_peak_rss_bytes':rss.children_peak,
                'client_peak_rss_bytes':client_peak_rss,
                'peak_rss_bytes':rss.peak+client_peak_rss,
                'rss_samples':rss.samples,
                'marker':b'Ctrl-B d detach' in output,
                'elapsed_since_reset_ms':(time.perf_counter()-started)*1000,
            }
        finally:
            if proxy: proxy.close()
            server.terminate()
            try: server.wait(timeout=3)
            except subprocess.TimeoutExpired: server.kill(); server.wait()

def summarize(rows):
    keys=['attach_ms','server_to_client_bytes','snapshot_frame_bytes','pty_output_bytes','peak_rss_bytes','server_tree_peak_rss_bytes','client_peak_rss_bytes']
    return {key:{'median':statistics.median([row[key] for row in rows]),'min':min(row[key] for row in rows),'max':max(row[key] for row in rows)} for key in keys}

def main():
    parser=argparse.ArgumentParser()
    parser.add_argument('--baseline'); parser.add_argument('--candidate'); parser.add_argument('--binary')
    parser.add_argument('--runs',type=int,default=5)
    parser.add_argument('--rows',type=int,default=30)
    parser.add_argument('--cols',type=int,default=100)
    parser.add_argument('--bytes-per-pane',type=int,default=32768)
    parser.add_argument('--rate-bytes',type=int,default=65536)
    parser.add_argument('--workload',choices=['uniform','mixed','styled','logs','paced-logs','fast-logs','burst-logs'],default='mixed')
    parser.add_argument('--json-out')
    args=parser.parse_args()
    def one(binary): return one_iteration(binary,args.workload,args.rows,args.cols,args.bytes_per_pane,args.rate_bytes)
    if args.binary:
        rows=[one(args.binary) for _ in range(args.runs)]
        result={'binary':os.path.abspath(args.binary),'rows':rows,'summary':summarize(rows)}
    else:
        results={'baseline':[],'candidate':[]}
        for index in range(args.runs):
            first,second=('baseline','candidate') if index%2==0 else ('candidate','baseline')
            for side in (first,second): results[side].append(one(args.baseline if side=='baseline' else args.candidate))
        result={
            'baseline':{'binary':os.path.abspath(args.baseline),'rows':results['baseline'],'summary':summarize(results['baseline'])},
            'candidate':{'binary':os.path.abspath(args.candidate),'rows':results['candidate'],'summary':summarize(results['candidate'])},
        }
        result['improvement_ratio']={
            key:result['baseline']['summary'][key]['median']/result['candidate']['summary'][key]['median']
            for key in ('attach_ms','server_to_client_bytes','snapshot_frame_bytes','peak_rss_bytes')
        }
    result['config']={'runs':args.runs,'rows':args.rows,'cols':args.cols,'bytes_per_pane':args.bytes_per_pane,'rate_bytes':args.rate_bytes,'workload':args.workload}
    text=json.dumps(result,indent=2)
    if args.json_out: Path(args.json_out).write_text(text+'\n')
    print(text)
if __name__=='__main__': main()
