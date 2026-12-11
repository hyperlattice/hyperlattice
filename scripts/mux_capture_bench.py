#!/usr/bin/env python3
"""Measure mux capture latency and response bytes through a rate-limited TCP proxy."""
import argparse, hashlib, json, os, statistics, subprocess, tempfile, time
from pathlib import Path
import mux_network_bench as base

def capture_once(binary, home, session, pane, endpoint, token):
    env=os.environ.copy()
    env['HYPERLATTICE_MUX_ENDPOINT']=endpoint
    env['HYPERLATTICE_MUX_TOKEN']=token
    command=[
        '/usr/bin/time','-f','elapsed=%e maxrss_kb=%M',binary,'--home',home,
        'mux','capture','--session',session,'--block',pane,'--format','text'
    ]
    started=time.perf_counter()
    result=subprocess.run(command,stdout=subprocess.PIPE,stderr=subprocess.PIPE,env=env,timeout=15)
    wall=(time.perf_counter()-started)*1000
    if result.returncode:
        raise RuntimeError(result.stderr.decode(errors='replace'))
    values=dict(token.split('=',1) for token in result.stderr.decode(errors='replace').split() if '=' in token)
    return result.stdout,wall,float(values.get('elapsed','nan'))*1000,int(values.get('maxrss_kb','0'))*1024

def one_iteration(binary, rows, cols, output_bytes, rate_bytes):
    binary=os.path.abspath(binary)
    with tempfile.TemporaryDirectory(prefix='hlmux-capturebench-') as home:
        root=os.path.join(home,'mux'); os.makedirs(root)
        companion=os.path.join(os.path.dirname(binary),'hyperlattice-mux-server')
        server_cmd=[companion,'--root',root,'--scrollback','2000'] if os.path.exists(companion) else [binary,'--home',home,'mux','server','run','--root',root,'--scrollback','2000']
        server=subprocess.Popen(server_cmd,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        proxy=None
        try:
            base.wait_file(Path(root)/'server.json')
            meta=json.loads((Path(root)/'server.json').read_text())
            host,port=meta['endpoint'].removeprefix('tcp://').rsplit(':',1)
            writer=base.ensure_writer(); release=os.path.join(home,'start-writers')
            session=base.cli(binary,home,'new','bench','--shell-none=none','--',writer,'0',release,'0').strip().splitlines()[-1]
            base.attach_latency(binary,home,session,meta['endpoint'],meta['token'],rows,cols)[:2]
            pane=base.cli(binary,home,'run','--session',session,'--shell-none=none','--',writer,str(output_bytes),release,'3').strip().splitlines()[-1]
            Path(release).touch()
            deadline=time.time()+10
            while time.time()<deadline:
                info=json.loads(base.cli(binary,home,'pane','inspect',pane,'--json'))
                if info.get('output_bytes',0)>=output_bytes: break
                time.sleep(.01)
            else: raise TimeoutError('writer did not complete')
            time.sleep(.05)
            proxy=base.Proxy(host,int(port),rate_bytes); proxy.start()
            with base.RssSampler(server.pid) as rss:
                stdout,wall_ms,elapsed_ms,client_peak=capture_once(
                    binary,home,session,pane,f'tcp://127.0.0.1:{proxy.port}',meta['token']
                )
            time.sleep(.02)
            responses=[frame for frame in proxy.frames if frame['kind']==4]
            return {
                'capture_wall_ms':wall_ms,
                'capture_elapsed_ms':elapsed_ms,
                'capture_output_bytes':len(stdout),
                'capture_output_sha256':hashlib.sha256(stdout).hexdigest(),
                'server_to_client_bytes':proxy.server_to_client_bytes,
                'client_to_server_bytes':proxy.client_to_server_bytes,
                'response_frame_bytes':sum(frame['bytes'] for frame in responses),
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
    keys=['capture_wall_ms','capture_elapsed_ms','capture_output_bytes','server_to_client_bytes','response_frame_bytes','peak_rss_bytes','server_tree_peak_rss_bytes','client_peak_rss_bytes']
    return {key:{'median':statistics.median([row[key] for row in rows]),'min':min(row[key] for row in rows),'max':max(row[key] for row in rows)} for key in keys}

def main():
    parser=argparse.ArgumentParser()
    parser.add_argument('--baseline',required=True)
    parser.add_argument('--candidate',required=True)
    parser.add_argument('--runs',type=int,default=5)
    parser.add_argument('--rows',type=int,default=30)
    parser.add_argument('--cols',type=int,default=100)
    parser.add_argument('--output-bytes',type=int,default=32768)
    parser.add_argument('--rate-bytes',type=int,default=65536)
    parser.add_argument('--json-out')
    args=parser.parse_args()
    results={'baseline':[],'candidate':[]}
    for index in range(args.runs):
        first,second=('baseline','candidate') if index%2==0 else ('candidate','baseline')
        for side in (first,second):
            binary=args.baseline if side=='baseline' else args.candidate
            results[side].append(one_iteration(binary,args.rows,args.cols,args.output_bytes,args.rate_bytes))
    result={
        'baseline':{'binary':os.path.abspath(args.baseline),'rows':results['baseline'],'summary':summarize(results['baseline'])},
        'candidate':{'binary':os.path.abspath(args.candidate),'rows':results['candidate'],'summary':summarize(results['candidate'])},
    }
    result['improvement_ratio']={
        key:result['baseline']['summary'][key]['median']/result['candidate']['summary'][key]['median']
        for key in ('capture_wall_ms','capture_elapsed_ms','server_to_client_bytes','response_frame_bytes','peak_rss_bytes')
    }
    result['equivalent_outputs']=len({row['capture_output_sha256'] for row in results['baseline']+results['candidate']})==1
    result['config']={'runs':args.runs,'rows':args.rows,'cols':args.cols,'output_bytes':args.output_bytes,'rate_bytes':args.rate_bytes,'workload':'log-shaped-scrollback-capture'}
    text=json.dumps(result,indent=2)
    if args.json_out: Path(args.json_out).write_text(text+'\n')
    print(text)
if __name__=='__main__': main()
