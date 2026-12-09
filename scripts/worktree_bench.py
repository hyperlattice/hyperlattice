#!/usr/bin/env python3
"""Benchmark git worktree creation strategies on a deterministic fixture.

The measured operation includes creation, first `git status --short`, and worktree
cleanup. Cold-cache samples are created by deleting the fixture's private cache
before each one-shot cached run; warm samples reuse that cache explicitly.
"""

import argparse, json, os, platform, shutil, statistics, subprocess, threading, time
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


def cache_path(root):
    return root / '.git' / 'hl-checkout-cache-v2'


def clear_cache(root):
    shutil.rmtree(cache_path(root), ignore_errors=True)


def has_cache_bucket(root):
    path = cache_path(root)
    return path.is_dir() and any(
        entry.is_dir() and not entry.name.startswith('.') for entry in path.iterdir()
    )


def parse_duration(text):
    try:
        return float(text)
    except ValueError:
        return float(text.replace(',', '.'))


def parse_time(stderr):
    peak = 0
    elapsed = 0.0
    for line in stderr.splitlines():
        parts = line.split()
        if len(parts) >= 2 and parts[1] == 'real':
            elapsed = parse_duration(parts[0])
        if 'maximum resident set size' in line:
            peak = int(parts[0])
    return elapsed, peak


def process_rows():
    if platform.system() == 'Linux':
        rows = {}
        page_size = os.sysconf('SC_PAGE_SIZE')
        for entry in Path('/proc').iterdir():
            if not entry.name.isdigit():
                continue
            try:
                stat = (entry / 'stat').read_text()
                fields = stat.rsplit(')', 1)[1].split()
                rss = int((entry / 'statm').read_text().split()[1]) * page_size
                rows[int(entry.name)] = (int(fields[1]), rss)
            except (FileNotFoundError, IndexError, PermissionError, ValueError):
                pass
        return rows
    result = run(['ps', '-axo', 'pid=,ppid=,rss='])
    if result.returncode != 0:
        return {}
    rows = {}
    for line in result.stdout.decode(errors='replace').splitlines():
        parts = line.split()
        if len(parts) >= 3:
            try:
                rows[int(parts[0])] = (int(parts[1]), int(parts[2]) * 1024)
            except ValueError:
                pass
    return rows


def process_tree_rss(root):
    rows = process_rows()
    if root not in rows:
        return None
    seen = {root}
    changed = True
    while changed:
        changed = False
        for pid, (ppid, _rss) in rows.items():
            if ppid in seen and pid not in seen:
                seen.add(pid)
                changed = True
    return sum(rows.get(pid, (0, 0))[1] for pid in seen)


class RssSampler:
    def __init__(self, pid):
        self.pid = pid
        self.peak = 0
        self.samples = 0
        self.sample_errors = 0
        self.stop = threading.Event()
        self.thread = threading.Thread(target=self.loop, daemon=True)

    def sample(self):
        rss = process_tree_rss(self.pid)
        if rss is None:
            self.sample_errors += 1
            return False
        self.peak = max(self.peak, rss)
        return True

    def loop(self):
        while not self.stop.is_set():
            if self.sample():
                self.samples += 1
            time.sleep(0.02)

    def __enter__(self):
        self.thread.start()
        return self

    def __exit__(self, *_args):
        self.stop.set()
        self.thread.join()
        if self.samples == 0:
            raise RuntimeError('process memory sampling unavailable')


def measure(binary, root, mode, count, repeat, cache_state):
    command = ['/usr/bin/time', '-l', str(binary), str(root), str(count), mode]
    started = time.perf_counter()
    proc = subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    with RssSampler(proc.pid) as sampler:
        stdout, stderr = proc.communicate()
    wall = time.perf_counter() - started
    elapsed, time_peak = parse_time(stderr.decode(errors='replace'))
    if proc.returncode != 0:
        raise RuntimeError(f'{mode} benchmark failed: {stderr.decode(errors="replace")}')
    rows = []
    for line in stdout.decode().splitlines():
        row = json.loads(line)
        row['mode'] = mode
        row['repeat'] = repeat
        row['cache_state'] = cache_state
        rows.append(row)
    if len(rows) != count:
        raise RuntimeError(f'{mode} benchmark emitted {len(rows)} rows, expected {count}')
    process = {
        'mode': mode,
        'cache_state': cache_state,
        'repeat': repeat,
        'wall_s': wall,
        'time_elapsed_s': elapsed,
        'max_tree_rss_bytes': sampler.peak,
        'time_max_rss_bytes': time_peak,
        'rss_samples': sampler.samples,
        'rss_sample_errors': sampler.sample_errors,
    }
    return rows, process


def summarize(values):
    return {'median': statistics.median(values), 'min': min(values), 'max': max(values), 'count': len(values)}


def component_summary(rows, mode, cache_state, key):
    values = [
        row[key]
        for row in rows
        if row['mode'] == mode
        and (cache_state is None or row['cache_state'] == cache_state)
        and key in row
    ]
    return summarize(values) if values else None


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--bench-binary', required=True)
    parser.add_argument('--repo', default='/tmp/hyperlattice-worktree-bench-repo')
    parser.add_argument('--files', type=int, default=3000)
    parser.add_argument('--file-bytes', type=int, default=2400)
    parser.add_argument('--operations', type=int, default=5, help='direct and warm cached operations per repeat')
    parser.add_argument('--repeats', type=int, default=3, help='repeats; also the number of cold-cache samples')
    parser.add_argument('--scenario', choices=['same-head', 'moving-head'], default='same-head')
    parser.add_argument('--moving-changes', type=int, default=1, help='files modified in each moving-head commit')
    parser.add_argument('--json-out')
    parser.add_argument('--use-existing', action='store_true', help='benchmark an existing repository instead of generating a deterministic fixture; moving-head requires a clean disposable clone')
    args = parser.parse_args()
    if args.scenario == 'moving-head' and args.moving_changes > 500:
        raise RuntimeError('moving-head cache movement supports at most 500 changed files; larger moves intentionally fall back to plain git')

    root = Path(args.repo).resolve()
    fixture_files = args.files
    if args.use_existing:
        if not root.is_dir() or git(root, ['rev-parse', '--verify', 'HEAD'], check=False).returncode != 0:
            raise RuntimeError(f'{root} is not a repository with a checked-out commit')
        if args.scenario == 'moving-head' and git(root, ['status', '--porcelain']).stdout:
            raise RuntimeError('moving-head --use-existing requires a clean disposable clone')
        fixture_files = len(git(root, ['ls-files']).stdout.decode(errors='replace').splitlines())
    else:
        fixture(root, args.files, args.file_bytes)
    binary = Path(args.bench_binary).resolve()
    rows = []
    processes = []
    clear_cache(root)

    if args.scenario == 'same-head':
        for repeat in range(args.repeats):
            phases = ['direct', 'cold', 'warm'] if repeat % 2 == 0 else ['cold', 'warm', 'direct']
            for phase in phases:
                if phase == 'direct':
                    measured, process = measure(binary, root, 'direct', args.operations, repeat, 'uncached')
                elif phase == 'cold':
                    clear_cache(root)
                    measured, process = measure(binary, root, 'cached', 1, repeat, 'cold')
                    if not cache_path(root).is_dir():
                        raise RuntimeError('cached run did not create a checkout cache; fixture is unsupported')
                else:
                    measured, process = measure(binary, root, 'cached', args.operations, repeat, 'warm')
                rows.extend(measured)
                processes.append(process)
    else:
        base_commit = git(root, ['rev-parse', 'HEAD']).stdout.decode().strip()
        moving = [root / f'moving-benchmark-file-{index}.txt' for index in range(args.moving_changes)]
        try:
            # Prime the cache at the starting commit, as one completed worktree creation
            # would in normal use. Each measured cached run then starts one commit later.
            primed, process = measure(binary, root, 'cached', 1, -1, 'prime')
            if not has_cache_bucket(root):
                raise RuntimeError('moving-head prime did not create a checkout cache; repository is unsupported')
            process['primed'] = True
            processes.append(process)
            for repeat in range(args.repeats):
                for path in moving:
                    path.write_text(f'moving benchmark commit {repeat}\n')
                git(root, ['add', '--', *[path.name for path in moving]])
                git(root, ['-c', 'user.email=bench@example.com', '-c', 'user.name=bench', 'commit', '-qm', f'moving {repeat}'])
                phases = ['direct', 'moving'] if repeat % 2 == 0 else ['moving', 'direct']
                for phase in phases:
                    if phase == 'direct':
                        measured, process = measure(binary, root, 'direct', 1, repeat, 'uncached-moving-head')
                    else:
                        measured, process = measure(binary, root, 'cached', 1, repeat, 'moving-head')
                    rows.extend(measured)
                    processes.append(process)
        finally:
            git(root, ['reset', '--hard', '-q', base_commit], check=False)

    direct = [row for row in rows if row['mode'] == 'direct']
    cold = [row for row in rows if row['cache_state'] == 'cold']
    warm = [row for row in rows if row['cache_state'] == 'warm']
    moving_head = [row for row in rows if row['cache_state'] == 'moving-head']
    errors = [row for row in rows if 'error' in row]
    unclean = [row for row in rows if row.get('clean') is not True]

    for row in rows:
        if 'create_ms' in row and 'status_ms' in row:
            row['ready_ms'] = row['create_ms'] + row['status_ms']
        if 'total_ms' in row:
            row['total_with_wait_ms'] = row['total_ms'] + row.get('cache_wait_ms', 0.0)

    def metric(rowset, key):
        values = [row[key] for row in rowset if key in row]
        return summarize(values) if values else None

    def total(rowset):
        return metric(rowset, 'total_ms')

    components = {}
    for label, mode, state in [
        ('direct', 'direct', None),
        ('cached_cold', 'cached', 'cold'),
        ('cached_warm', 'cached', 'warm'),
        ('cached_moving_head', 'cached', 'moving-head'),
    ]:
        components[label] = {
            key: component_summary(rows, mode, state, key)
            for key in ['create_ms', 'status_ms', 'ready_ms', 'cleanup_ms', 'total_ms', 'cache_wait_ms', 'total_with_wait_ms']
        }

    summary = {
        'direct_total_ms': total(direct),
        'components': components,
        'errors': len(errors),
        'unclean_worktrees': len(unclean),
    }
    direct_median = total(direct)['median']
    direct_ready_median = metric(direct, 'ready_ms')['median']
    if args.scenario == 'same-head':
        cold_median = total(cold)['median']
        warm_median = total(warm)['median']
        warm_ready_median = metric(warm, 'ready_ms')['median']
        summary.update({
            'cached_cold_total_ms': total(cold),
            'cached_warm_total_ms': total(warm),
            'cold_total_speedup': direct_median / cold_median,
            'warm_total_speedup': direct_median / warm_median,
            'warm_ready_speedup': direct_ready_median / warm_ready_median,
        })
        accounting = 'each cold sample starts after deleting the private cache; warm samples explicitly reuse it; total_ms includes creation, first git status, and cleanup; cache_wait_ms is completed before the next sample and excluded from total_ms because cache warming is asynchronous in normal use; total_with_wait_ms includes it'
    else:
        moving_median = total(moving_head)['median']
        moving_wait_median = metric(moving_head, 'total_with_wait_ms')['median']
        moving_ready_median = metric(moving_head, 'ready_ms')['median']
        summary.update({
            'cached_moving_head_total_ms': total(moving_head),
            'cached_moving_head_total_with_wait_ms': metric(moving_head, 'total_with_wait_ms'),
            'moving_head_total_speedup': direct_median / moving_median,
            'moving_head_total_with_wait_speedup': direct_median / moving_wait_median,
            'moving_head_ready_speedup': direct_ready_median / moving_ready_median,
        })
        accounting = 'the cache is primed at the prior commit, then each measured cached operation happens after one new commit; direct and cached operations at the same HEAD include creation, first git status, and cleanup; cache_wait_ms is completed before the next commit and excluded from total_ms because cache warming is asynchronous in normal use; total_with_wait_ms includes it'
    result = {
        'fixture': {'repo': str(root), 'files': fixture_files, 'file_bytes': None if args.use_existing else args.file_bytes, 'scenario': args.scenario, 'moving_changes': args.moving_changes, 'moving_change_shape': 'synthetic root files' if args.scenario == 'moving-head' else None, 'use_existing': args.use_existing},
        'binary': str(binary),
        'rows': rows,
        'processes': processes,
        'summary': summary,
        'machine': {
            'platform': platform.platform(),
            'python': platform.python_version(),
            'cores': os.cpu_count(),
            'loadavg_end': list(os.getloadavg()) if hasattr(os, 'getloadavg') else None,
        },
        'rss_scope': 'max_tree_rss_bytes is the peak sampled sum of resident memory across each benchmark process and its live descendants, including git child processes and cache-build threads; time_max_rss_bytes preserves the single largest rusage value reported by /usr/bin/time. Samples are requested every 20 ms but each one starts ps, so the effective interval is about 40 ms on macOS and shorter-lived peaks can be missed. Summing per-process RSS can count shared pages once per process.',
        'cache_accounting': accounting,
    }
    text = json.dumps(result, indent=2)
    if args.json_out:
        Path(args.json_out).write_text(text + '\n')
    print(text)


if __name__ == '__main__':
    main()
