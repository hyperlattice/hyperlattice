#!/usr/bin/env python3
"""Measure sustained mux attach streaming through a rate-limited TCP proxy."""
import argparse, fcntl, hashlib, json, os, pty, select, statistics, struct, subprocess, tempfile, termios, time
from pathlib import Path
import mux_network_bench as base

def attach_stream(binary, home, session, endpoint, token, rows, cols, release):
    master,slave=pty.openpty()
    fcntl.ioctl(slave,termios.TIOCSWINSZ,struct.pack('HHHH',rows+1,cols,0,0))
    env=os.environ.copy()
    env['HYPERLATTICE_MUX_ENDPOINT']=endpoint
    env['HYPERLATTICE_MUX_TOKEN']=token
    attach_started=time.perf_counter()
    proc=subprocess.Popen([binary,'--home',home,'mux','attach',session],stdin=slave,stdout=slave,stderr=slave,close_fds=True,env=env)
    os.close(slave)
    output=b''
    first_frame_ms=None
    stream_started=None
    marker_ms=None
    client_peak_rss=base.statm_rss(proc.pid)
    end=time.time()+30
    while time.time()<end and proc.poll() is None:
        ready,_,_=select.select([master],[],[],.05)
        if not ready:
            continue
        try: output += os.read(master,65536)
        except OSError: break
        client_peak_rss=max(client_peak_rss,base.statm_rss(proc.pid))
        if first_frame_ms is None and b'Ctrl-B d detach' in output:
            first_frame_ms=(time.perf_counter()-attach_started)*1000
            Path(release).touch()
            stream_started=time.perf_counter()
        if stream_started is not None and b'MUXDELTAEND' in output:
            marker_ms=(time.perf_counter()-stream_started)*1000
            break
    if marker_ms is None:
        proc.kill(); os.close(master)
        raise TimeoutError('stream marker did not render')
    os.write(master,b'\x02d')
    try: proc.wait(timeout=3)
    except subprocess.TimeoutExpired: proc.kill(); proc.wait()
    client_peak_rss=max(client_peak_rss,base.statm_rss(proc.pid))
    os.close(master)
    return first_frame_ms,marker_ms,output,client_peak_rss

def frame_summary(frames):
    out={}
    for frame in frames:
        item=out.setdefault(str(frame['kind']),{'count':0,'bytes':0})
        item['count']+=1
        item['bytes']+=frame['bytes']
    return out

def one_iteration(binary, rows, cols, bytes_per_pane, rate_bytes, writer_mode):
    binary=os.path.abspath(binary)
    with tempfile.TemporaryDirectory(prefix='hlmux-streambench-') as home:
        root=os.path.join(home,'mux'); os.makedirs(root)
        companion=os.path.join(os.path.dirname(binary),'hyperlattice-mux-server')
        server_cmd=[companion,'--root',root,'--scrollback','2000'] if os.path.exists(companion) else [binary,'--home',home,'mux','server','run','--root',root,'--scrollback','2000']
        server=subprocess.Popen(server_cmd,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        proxy=None
        try:
            base.wait_file(Path(root)/'server.json')
            meta=json.loads((Path(root)/'server.json').read_text())
            host,port=meta['endpoint'].removeprefix('tcp://').rsplit(':',1)
            proxy=base.Proxy(host,int(port),rate_bytes); proxy.start()
            writer=base.ensure_writer(); release=os.path.join(home,'start-writers')
            session=base.cli(binary,home,'new','bench','--shell-none=none','--',writer,'0',release,'0').strip().splitlines()[-1]
            base.attach_latency(binary,home,session,meta['endpoint'],meta['token'],rows,cols)[:2]
            pane=base.cli(binary,home,'run','--session',session,'--shell-none=none','--',writer,str(bytes_per_pane),release,writer_mode).strip().splitlines()[-1]
            with base.RssSampler(server.pid) as rss:
                first_ms,marker_ms,pty_output,client_peak=attach_stream(
                    binary,home,session,f'tcp://127.0.0.1:{proxy.port}',meta['token'],rows,cols,release
                )
            time.sleep(.02)
            capture=base.cli(binary,home,'capture','--session',session,'--block',pane,'--format','text')
            return {
                'first_frame_ms':first_ms,
                'stream_marker_ms':marker_ms,
                'server_to_client_bytes':proxy.server_to_client_bytes,
                'client_to_server_bytes':proxy.client_to_server_bytes,
                'frames':frame_summary(proxy.frames),
                'pty_output_bytes':len(pty_output),
                'capture_sha256':hashlib.sha256(capture.encode()).hexdigest(),
                'capture_has_marker':'MUXDELTAEND' in capture,
                'server_tree_peak_rss_bytes':rss.peak,
                'server_peak_rss_bytes':rss.server_peak,
                'children_peak_rss_bytes':rss.children_peak,
                'client_peak_rss_bytes':client_peak,
                'peak_rss_bytes':rss.peak+client_peak,
                'rss_samples':rss.samples,
            }
        finally:
            if proxy: proxy.close()
            server.terminate()
            try: server.wait(timeout=3)
            except subprocess.TimeoutExpired: server.kill(); server.wait()

def summarize(rows):
    keys=['first_frame_ms','stream_marker_ms','server_to_client_bytes','pty_output_bytes','peak_rss_bytes','server_tree_peak_rss_bytes','client_peak_rss_bytes']
    return {key:{'median':statistics.median([row[key] for row in rows]),'min':min(row[key] for row in rows),'max':max(row[key] for row in rows)} for key in keys}

def main():
    parser=argparse.ArgumentParser()
    parser.add_argument('--baseline',required=True)
    parser.add_argument('--candidate',required=True)
    parser.add_argument('--runs',type=int,default=5)
    parser.add_argument('--rows',type=int,default=30)
    parser.add_argument('--cols',type=int,default=100)
    parser.add_argument('--bytes-per-pane',type=int,default=4096)
    parser.add_argument('--rate-bytes',type=int,default=65536)
    parser.add_argument('--writer-mode',choices=['4','5','6'],default='4')
    parser.add_argument('--json-out')
    args=parser.parse_args()
    results={'baseline':[],'candidate':[]}
    for index in range(args.runs):
        first,second=('baseline','candidate') if index%2==0 else ('candidate','baseline')
        for side in (first,second):
            binary=args.baseline if side=='baseline' else args.candidate
            results[side].append(one_iteration(binary,args.rows,args.cols,args.bytes_per_pane,args.rate_bytes,args.writer_mode))
    result={
        'baseline':{'binary':os.path.abspath(args.baseline),'rows':results['baseline'],'summary':summarize(results['baseline'])},
        'candidate':{'binary':os.path.abspath(args.candidate),'rows':results['candidate'],'summary':summarize(results['candidate'])},
    }
    result['improvement_ratio']={
        key:result['baseline']['summary'][key]['median']/result['candidate']['summary'][key]['median']
        for key in ('first_frame_ms','stream_marker_ms','server_to_client_bytes','peak_rss_bytes')
    }
    result['equivalent_outputs']=all(row['capture_has_marker'] for row in results['baseline']+results['candidate']) and len({row['capture_sha256'] for row in results['baseline']+results['candidate']})==1
    result['config']={'runs':args.runs,'rows':args.rows,'cols':args.cols,'bytes_per_pane':args.bytes_per_pane,'rate_bytes':args.rate_bytes,'workload':'paced-logs' if args.writer_mode == '4' else ('fast-logs' if args.writer_mode == '5' else 'burst-logs')}
    text=json.dumps(result,indent=2)
    if args.json_out: Path(args.json_out).write_text(text+'\n')
    print(text)
if __name__=='__main__': main()
