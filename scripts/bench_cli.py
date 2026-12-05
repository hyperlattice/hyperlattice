#!/usr/bin/env python3
import argparse, json, os, shutil, statistics, subprocess, sys, tempfile, time
from pathlib import Path

def run_once(binary, corpus, workload, expected_rows=300):
    corpus = Path(corpus)
    cfg = corpus / 'config'
    data = corpus / 'data'
    base = [str(binary), '--config-dir', str(cfg), '--data-dir', str(data)]
    outdir = Path(os.environ.get('HL_BENCH_OUTPUT', '/tmp/hl-bench/export-output'))
    if workload == 'sessions-cold':
        shutil.rmtree(data / 'history-scan', ignore_errors=True)
        args = base + ['sessions', '--json']
        expected = ('rows', expected_rows)
    elif workload == 'sessions-warm':
        args = base + ['sessions', '--json']
        expected = ('rows', expected_rows)
    elif workload == 'search-cold':
        shutil.rmtree(data / 'history-search', ignore_errors=True)
        args = base + ['sessions', '--json', '--search', 'unique needle session 00037', '--jobs', '8']
        expected = ('rows', 2)
    elif workload == 'search-selective':
        args = base + ['sessions', '--json', '--search', 'unique needle session 00037', '--jobs', '8']
        expected = ('rows', 2)
    elif workload == 'search-broad':
        args = base + ['sessions', '--json', '--search', 'retry backoff', '--jobs', '8']
        expected = ('rows_min', 1)
    elif workload == 'search-miss':
        args = base + ['sessions', '--json', '--search', 'no-such-text-in-any-transcript', '--jobs', '8']
        expected = ('rows', 0)
    elif workload == 'export-all-md-cold':
        shutil.rmtree(data / 'export-cache-v1', ignore_errors=True)
        shutil.rmtree(outdir, ignore_errors=True)
        args = base + ['export-all', str(outdir), '--format', 'markdown', '--jobs', '8']
        expected = ('rows', expected_rows)
    elif workload == 'export-all-md':
        shutil.rmtree(outdir, ignore_errors=True)
        args = base + ['export-all', str(outdir), '--format', 'markdown', '--jobs', '8']
        expected = ('rows', expected_rows)
    elif workload == 'export-all-md-warm':
        args = base + ['export-all', str(outdir), '--format', 'markdown', '--jobs', '8']
        expected = ('rows', expected_rows)
    elif workload == 'export-last-md':
        args = base + ['export', '@last', '-', '--format', 'markdown']
        expected = ('none', None)
    else:
        raise SystemExit(f'unknown workload {workload}')
    with tempfile.NamedTemporaryFile(delete=False) as timing:
        timing_path = timing.name
    stdout_path = os.environ.get('HL_BENCH_STDOUT', '/tmp/hl-bench/last-stdout')
    started = time.perf_counter()
    with open(stdout_path, 'wb') as stdout, open(os.environ.get('HL_BENCH_STDERR', '/tmp/hl-bench/last-stderr'), 'wb') as stderr:
        proc = subprocess.run(['/usr/bin/time', '-f', '%e %M', '-o', timing_path] + args,
                              stdout=stdout, stderr=stderr)
    wall = time.perf_counter() - started
    try:
        parts = Path(timing_path).read_text().strip().split()
        timed_wall, rss_kb = float(parts[0]), int(parts[1])
    except Exception:
        timed_wall, rss_kb = wall, 0
    os.unlink(timing_path)
    rows = sum(1 for _ in open(stdout_path, 'rb'))
    ok = proc.returncode == 0
    kind, want = expected
    if kind == 'rows': ok = ok and rows == want
    elif kind == 'rows_min': ok = ok and rows >= want
    files = len(list(outdir.glob('*'))) if outdir.exists() else 0
    if workload.startswith('export-all'):
        ok = ok and files == expected_rows
    return {'ok': ok, 'wall': timed_wall, 'python_wall': wall, 'rss_kb': rss_kb, 'rows': rows, 'files': files, 'code': proc.returncode}

def prepare(binary, corpus, expected_rows=300):
    # Build scan cache and export outputs outside measurement.
    run_once(binary, corpus, 'sessions-cold', expected_rows)
    run_once(binary, corpus, 'export-all-md', expected_rows)

def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('binary')
    parser.add_argument('corpus')
    parser.add_argument('workloads', nargs='+')
    parser.add_argument('--reps', type=int, default=5)
    parser.add_argument('--rows', type=int, default=300)
    parser.add_argument('--label', default='run')
    parser.add_argument('--output')
    args = parser.parse_args()
    prepare(args.binary, args.corpus, args.rows)
    results = {}
    for workload in args.workloads:
        samples = []
        for _ in range(args.reps):
            sample = run_once(args.binary, args.corpus, workload, args.rows)
            samples.append(sample)
        walls = [x['python_wall'] for x in samples]
        process_walls = [x['wall'] for x in samples]
        rss = [x['rss_kb'] for x in samples]
        results[workload] = {
            'ok': all(x['ok'] for x in samples),
            'median_wall_s': statistics.median(walls),
            'min_wall_s': min(walls),
            'median_process_wall_s': statistics.median(process_walls),
            'min_process_wall_s': min(process_walls),
            'median_peak_rss_kb': statistics.median(rss),
            'max_peak_rss_kb': max(rss),
            'samples': samples,
        }
    report = {'label': args.label, 'binary': str(args.binary), 'corpus': str(args.corpus), 'results': results}
    text = json.dumps(report, indent=2, sort_keys=True)
    if args.output:
        Path(args.output).write_text(text + '\n')
    print(text)
if __name__ == '__main__':
    main()
