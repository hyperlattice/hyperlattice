#!/usr/bin/env python3
import argparse, json, os, shutil, statistics, subprocess, tempfile, time
from pathlib import Path

NEEDLE = 'append incremental needle phase8'

def q(value):
    return json.dumps(value, separators=(',', ':'), ensure_ascii=False)

def append_records(corpus):
    needle = NEEDLE
    codex_line = '{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":' + q(needle) + '}]}}\n'
    claude_line = q({'type':'user','isSidechain':False,'isMeta':False,'message':{'role':'user','content':needle}}) + '\n'
    for path in (corpus / 'codex' / 'sessions' / '2026' / '01' / '01').glob('rollout-*.jsonl'):
        with path.open('a') as out:
            out.write(codex_line)
    for path in (corpus / 'claude' / 'projects' / 'project').glob('session-*.jsonl'):
        with path.open('a') as out:
            out.write(claude_line)

def measure(binary, corpus, expected_rows):
    args = [str(binary), '--config-dir', str(corpus / 'config'), '--data-dir', str(corpus / 'data'),
            'sessions', '--json', '--search', NEEDLE, '--jobs', '8']
    with tempfile.NamedTemporaryFile(delete=False) as timing:
        timing_path = timing.name
    started = time.perf_counter()
    proc = subprocess.run(['/usr/bin/time', '-f', '%e %M', '-o', timing_path] + args,
                          stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    python_wall = time.perf_counter() - started
    parts = Path(timing_path).read_text().strip().split()
    os.unlink(timing_path)
    return {
        'ok': proc.returncode == 0 and len(proc.stdout.splitlines()) == expected_rows,
        'wall_s': float(parts[0]),
        'python_wall_s': python_wall,
        'peak_rss_kb': int(parts[1]),
        'rows': len(proc.stdout.splitlines()),
        'code': proc.returncode,
    }

def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('binary')
    parser.add_argument('corpus')
    parser.add_argument('--reps', type=int, default=5)
    parser.add_argument('--label', default='append-search')
    parser.add_argument('--output')
    parser.add_argument('--keep', action='store_true')
    args = parser.parse_args()
    source = Path(args.corpus).resolve()
    work = Path(tempfile.mkdtemp(prefix='hl-append-bench-'))
    corpus = work / 'corpus'
    backup = work / 'cache-backup'
    try:
        shutil.copytree(source, corpus, ignore=shutil.ignore_patterns('history-search', 'history-scan', 'export-cache-v1'))
        (corpus / 'data' / 'accounts.toml').write_text(
            f'codex-main = "{corpus}/codex"\nclaude-main = "{corpus}/claude"\n')
        base = [args.binary, '--config-dir', str(corpus / 'config'), '--data-dir', str(corpus / 'data')]
        subprocess.run(base + ['sessions', '--json', '--search', 'retry backoff', '--jobs', '8'],
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)
        cache = corpus / 'data' / 'history-search'
        if cache.exists():
            shutil.copytree(cache, backup)
        append_records(corpus)
        expected_rows = len(list((corpus / 'codex' / 'sessions' / '2026' / '01' / '01').glob('rollout-*.jsonl'))) + len(list((corpus / 'claude' / 'projects' / 'project').glob('session-*.jsonl')))
        samples = []
        for _ in range(args.reps):
            if backup.exists():
                shutil.rmtree(cache, ignore_errors=True)
                shutil.copytree(backup, cache)
            samples.append(measure(args.binary, corpus, expected_rows))
        report = {
            'label': args.label,
            'binary': str(Path(args.binary).resolve()),
            'source_corpus': str(source),
            'needle': NEEDLE,
            'expected_rows': expected_rows,
            'ok': all(sample['ok'] for sample in samples),
            'median_wall_s': statistics.median(sample['python_wall_s'] for sample in samples),
            'median_process_wall_s': statistics.median(sample['wall_s'] for sample in samples),
            'min_wall_s': min(sample['python_wall_s'] for sample in samples),
            'min_process_wall_s': min(sample['wall_s'] for sample in samples),
            'median_peak_rss_kb': statistics.median(sample['peak_rss_kb'] for sample in samples),
            'max_peak_rss_kb': max(sample['peak_rss_kb'] for sample in samples),
            'samples': samples,
        }
        text = json.dumps(report, indent=2, sort_keys=True)
        if args.output:
            Path(args.output).write_text(text + '\n')
        print(text)
    finally:
        if not args.keep:
            shutil.rmtree(work, ignore_errors=True)
        else:
            print(f'kept {work}')
if __name__ == '__main__':
    main()
