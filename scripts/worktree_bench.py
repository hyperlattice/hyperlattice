#!/usr/bin/env python3
"""Benchmark git worktree creation strategies on a deterministic fixture."""

import argparse, hashlib, json, os, platform, shutil, statistics, subprocess, time
from pathlib import Path


def run(command, cwd=None, **kwargs):
    return subprocess.run(command, cwd=cwd, capture_output=True, **kwargs)


def git(root, args, check=True):
    result = run(['git', *args], cwd=root)
    if check and result.returncode != 0:
        raise RuntimeError(f"git {' '.join(args)} failed: {result.stderr.decode(errors='replace')}")
    return result


def fixture(root, files, file_bytes):
    marker = root.parent / (root.name + '.fixture.json')
    wanted = {'files': files, 'file_bytes': file_bytes}
    if root.exists() and marker.exists() and json.loads(marker.read_text()) == wanted:
        return
    shutil.rmtree(root, ignore_errors=True)
    root.mkdir(parents=True)
    git(root, ['init', '-q'])
    names = []
    data_seed = b'hyperlattice-worktree-bench\n'
    for index in range(files):
        directory = root / f'dir{index % 64:02d}'
        directory.mkdir(exist_ok=True)
        path = directory / f'file{index:05d}.txt'
        repeated = (str(index).encode() + b'\n' + data_seed)
        data = (repeated * ((file_bytes // len(repeated)) + 1))[:file_bytes]
        path.write_bytes(data)
        names.append(str(path.relative_to(root)))
    for start in range(0, len(names), 500):
        git(root, ['add', '--'] + names[start:start + 500])
    git(root, ['-c', 'user.email=bench@example.com', '-c', 'user.name=bench', 'commit', '-qm', 'fixture'])
    marker.write_text(json.dumps(wanted))


def parse_time(stderr):
    peak = 0
    for line in stderr.splitlines():
        parts = line.split()
        if len(parts) >= 2 and parts[1] == 'real':
            elapsed = float(parts[0])
        if 'maximum resident set size' in line:
            peak = int(parts[0])
    return elapsed, peak


def measure(binary, root, mode, count):
    command = ['/usr/bin/time', '-l', str(binary), str(root), str(count), mode]
    started = time.perf_counter()
    proc = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    wall = time.perf_counter() - started
    elapsed, peak = parse_time(proc.stderr.decode(errors='replace'))
    if proc.returncode != 0:
        raise RuntimeError(f'{mode} benchmark failed: {proc.stderr.decode(errors="replace")}')
    rows = []
    for line in proc.stdout.decode().splitlines():
        row = json.loads(line)
        row['mode'] = mode
        rows.append(row)
    return rows, {'wall_s': wall, 'time_elapsed_s': elapsed, 'peak_rss_bytes': peak}


def summarize(values):
    return {'median': statistics.median(values), 'min': min(values), 'max': max(values), 'count': len(values)}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--bench-binary', required=True)
    parser.add_argument('--repo', default='/tmp/hyperlattice-worktree-bench-repo')
    parser.add_argument('--files', type=int, default=3000)
    parser.add_argument('--file-bytes', type=int, default=2400)
    parser.add_argument('--operations', type=int, default=5, help='operations per benchmark process')
    parser.add_argument('--repeats', type=int, default=3, help='process repetitions per mode')
    parser.add_argument('--json-out')
    args = parser.parse_args()

    root = Path(args.repo).resolve()
    fixture(root, args.files, args.file_bytes)
    binary = Path(args.bench_binary).resolve()
    rows = []
    processes = []
    first_cached = True
    for repeat in range(args.repeats):
        modes = ['direct', 'cached'] if repeat % 2 == 0 else ['cached', 'direct']
        for mode in modes:
            measured, process = measure(binary, root, mode, args.operations)
            process['mode'] = mode
            process['repeat'] = repeat
            processes.append(process)
            for row in measured:
                row['repeat'] = repeat
                if mode == 'cached' and first_cached and row['iteration'] == 0:
                    row['cache_state'] = 'cold'
                else:
                    row['cache_state'] = 'warm' if mode == 'cached' else 'uncached'
                rows.append(row)
            if mode == 'cached':
                first_cached = False

    direct = [row['elapsed_ms'] for row in rows if row['mode'] == 'direct' and 'elapsed_ms' in row]
    cached_cold = [row['elapsed_ms'] for row in rows if row.get('cache_state') == 'cold' and 'elapsed_ms' in row]
    cached_warm = [row['elapsed_ms'] for row in rows if row.get('cache_state') == 'warm' and 'elapsed_ms' in row]
    errors = [row for row in rows if 'error' in row]
    unclean = [row for row in rows if row.get('clean') is not True]
    result = {
        'fixture': {'repo': str(root), 'files': args.files, 'file_bytes': args.file_bytes},
        'binary': str(binary),
        'rows': rows,
        'processes': processes,
        'summary': {
            'direct_ms': summarize(direct),
            'cached_cold_ms': summarize(cached_cold) if cached_cold else None,
            'cached_warm_ms': summarize(cached_warm),
            'warm_speedup': statistics.median(direct) / statistics.median(cached_warm),
            'errors': len(errors),
            'unclean_worktrees': len(unclean),
        },
        'machine': {
            'platform': platform.platform(),
            'python': platform.python_version(),
            'cores': os.cpu_count(),
            'loadavg_end': list(os.getloadavg()) if hasattr(os, 'getloadavg') else None,
        },
        'rss_scope': 'process peak RSS is /usr/bin/time maximum resident set size for each benchmark driver process tree; per-operation peaks are not isolated',
    }
    text = json.dumps(result, indent=2)
    if args.json_out:
        Path(args.json_out).write_text(text + '\n')
    print(text)


if __name__ == '__main__':
    main()
