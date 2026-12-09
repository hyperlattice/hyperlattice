#!/usr/bin/env python3
"""Paired live-shell mux pane creation benchmark.

Creates the same number of persistent /bin/sh panes in fresh servers, alternating
baseline and candidate order. Peak RSS is sampled across the whole server process
tree, including shell children.
"""
import argparse, json, os, statistics, subprocess, sys, tempfile, time
from pathlib import Path

import mux_bench
import mux_target_bench


def spawn_shell(label):
    spawn = mux_target_bench.spawn(label)
    spawn['argv'] = ['/bin/sh']
    return spawn


def proc_status(pid):
    try:
        rows = Path(f'/proc/{pid}/status').read_text().splitlines()
    except FileNotFoundError:
        return {}
    result = {}
    for row in rows:
        if row.startswith(('Threads:', 'VmRSS:', 'VmSize:')):
            key, value = row.split(':', 1)
            result[key] = int(value.strip().split()[0])
    return result


def live_shell_children(server_pid):
    count = 0
    for entry in Path('/proc').iterdir():
        if not entry.name.isdigit():
            continue
        try:
            stat = (entry / 'stat').read_text()
            ppid = int(stat[stat.rfind(')') + 2:].split()[1])
            cmdline = (entry / 'cmdline').read_bytes().replace(b'\0', b' ').strip()
            if ppid == server_pid and cmdline == b'/bin/sh':
                count += 1
        except (FileNotFoundError, ProcessLookupError, PermissionError, IndexError, ValueError):
            pass
    return count


def run_once(binary, panes):
    binary = os.path.abspath(binary)
    with tempfile.TemporaryDirectory(prefix='hlmux-live-shell-bench-') as home:
        root = os.path.join(home, 'mux')
        os.makedirs(root, exist_ok=True)
        server = subprocess.Popen(
            [binary, '--home', home, 'mux', 'server', 'run', '--root', root, '--scrollback', '0'],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        try:
            mux_bench.wait_file(Path(root) / 'server.json')
            with mux_bench.RssSampler(server.pid) as sampler:
                probe = mux_bench.PaneProbe(root)
                started = time.perf_counter()
                first = probe.request({'NewSession': {
                    'label': None,
                    'window_label': None,
                    'spawn': spawn_shell('w000000'),
                }})['CreatedSession']
                session = first['session_id']
                created_count = len(first['pane_ids'])
                for index in range(1, panes):
                    created = probe.request({'CreatePane': {
                        'session': session,
                        'window': None,
                        'anchor': None,
                        'direction': None,
                        'ratio': 50,
                        'new_window': True,
                        'focus': False,
                        'spawn': spawn_shell(f'w{index:06d}'),
                    }})['CreatedPane']
                    created_count += len(created['pane_ids'])
                create_ms = (time.perf_counter() - started) * 1000.0
                time.sleep(0.2)
                status = proc_status(server.pid)
                result = {
                    'create_ms': create_ms,
                    'created_panes': created_count,
                    'live_shell_children': live_shell_children(server.pid),
                    'threads': status.get('Threads'),
                    'server_vmrss_kb': status.get('VmRSS'),
                    'server_vmsize_kb': status.get('VmSize'),
                    'server_fds': len(list(Path(f'/proc/{server.pid}/fd').iterdir())),
                }
                probe.close()
            result['peak_rss_bytes'] = sampler.peak
            result['server_peak_rss_bytes'] = sampler.server_peak
            result['children_peak_rss_bytes'] = sampler.children_peak
            if result['created_panes'] != panes or result['live_shell_children'] != panes:
                raise RuntimeError(f'equivalence mismatch: {result}')
            return result
        finally:
            server.terminate()
            try:
                server.wait(timeout=2)
            except subprocess.TimeoutExpired:
                server.kill()
                server.wait()


def summarize(rows, key):
    values = [row[key] for row in rows]
    return {'median': statistics.median(values), 'min': min(values), 'max': max(values), 'spread': max(values) - min(values), 'values': values}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--baseline', required=True)
    parser.add_argument('--candidate', required=True)
    parser.add_argument('--runs', type=int, default=5)
    parser.add_argument('--panes', type=int, default=256)
    parser.add_argument('--json-out', required=True)
    args = parser.parse_args()
    measurements = {'baseline': [], 'candidate': []}
    for run in range(args.runs):
        order = ('baseline', 'candidate') if run % 2 == 0 else ('candidate', 'baseline')
        for side in order:
            binary = args.baseline if side == 'baseline' else args.candidate
            row = run_once(binary, args.panes)
            row['run'] = run
            measurements[side].append(row)
            print(f'run {run + 1}/{args.runs}: {side} done', file=sys.stderr)
    keys = ('create_ms', 'peak_rss_bytes', 'server_peak_rss_bytes', 'threads', 'server_fds', 'server_vmsize_kb')
    summary = {}
    paired = {}
    for key in keys:
        summary[key] = {side: summarize(rows, key) for side, rows in measurements.items()}
        ratios = [b[key] / c[key] for b, c in zip(measurements['baseline'], measurements['candidate'])]
        paired[key] = {'median': statistics.median(ratios), 'min': min(ratios), 'max': max(ratios), 'values': ratios}
    result = {
        'benchmark': 'live shell pane creation',
        'panes': args.panes,
        'runs': args.runs,
        'binaries': {'baseline': os.path.abspath(args.baseline), 'candidate': os.path.abspath(args.candidate)},
        'measurements': measurements,
        'summary': summary,
        'paired_baseline_over_candidate': paired,
    }
    Path(args.json_out).write_text(json.dumps(result, indent=2) + '\n')
    print(json.dumps({key: paired[key]['median'] for key in keys}, indent=2))


if __name__ == '__main__':
    main()
