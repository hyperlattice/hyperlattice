#!/usr/bin/env python3
"""Independent check of mutation/creation overhead and non-6-char target fallback."""
import argparse, json, os, statistics, subprocess, sys, tempfile, time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
import mux_bench
import mux_target_bench


def run_once(binary, n_windows=128, n_splits=64, iters=256):
    binary = os.path.abspath(binary)
    with tempfile.TemporaryDirectory(prefix='hlmux-mut-bench-') as home:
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

                # 1. Create n_windows windows (1 pane each)
                t0 = time.perf_counter()
                first = probe.request({'NewSession': {'label': None, 'window_label': None, 'spawn': mux_target_bench.spawn('w000000')}})['CreatedSession']
                session = first['session_id']
                win_panes = list(first['pane_ids'])
                for i in range(1, n_windows):
                    created = probe.request({'CreatePane': {
                        'session': session, 'window': None, 'anchor': None,
                        'direction': None, 'ratio': 50, 'new_window': True,
                        'focus': False, 'spawn': mux_target_bench.spawn(f'w{i:06d}'),
                    }})['CreatedPane']
                    win_panes.extend(created['pane_ids'])
                create_windows_ms = (time.perf_counter() - t0) * 1000.0

                # 2. Rename with a 7-char label (non-6-char fallback path)
                label7 = f'w{n_windows - 1:06d}'
                assert len(label7) == 7
                rename7 = mux_target_bench.measure(
                    probe,
                    {'Rename': {'target': label7, 'session': None, 'kind': 'pane', 'label': label7}},
                    iters,
                )

                # 3. Split n_splits panes inside the first window (new_window=False).
                t0 = time.perf_counter()
                split_panes = []
                for i in range(n_splits):
                    created = probe.request({'CreatePane': {
                        'session': session, 'window': '1', 'anchor': None,
                        'direction': None, 'ratio': 50, 'new_window': False,
                        'focus': False, 'spawn': mux_target_bench.spawn(f's{i:05d}'),
                    }})['CreatedPane']
                    split_panes.extend(created['pane_ids'])
                create_splits_ms = (time.perf_counter() - t0) * 1000.0

                # 4. Close the n_splits panes one by one (non-root closes).
                t0 = time.perf_counter()
                for pid in split_panes:
                    probe.request({'ClosePanes': {'targets': [pid], 'session': session}})
                close_splits_ms = (time.perf_counter() - t0) * 1000.0

                # 5. Close all remaining window panes in batches
                t0 = time.perf_counter()
                mux_target_bench.close_all(probe, win_panes)
                close_windows_ms = (time.perf_counter() - t0) * 1000.0

                probe.close()
            return {
                'create_windows_ms': create_windows_ms,
                'create_splits_ms': create_splits_ms,
                'close_splits_ms': close_splits_ms,
                'close_windows_ms': close_windows_ms,
                'rename_7char_us': rename7['microseconds_per_operation'],
                'peak_rss_bytes': sampler.peak,
            }
        finally:
            server.terminate()
            try:
                server.wait(timeout=3)
            except subprocess.TimeoutExpired:
                server.kill()
                server.wait()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--baseline', required=True)
    parser.add_argument('--candidate', required=True)
    parser.add_argument('--runs', type=int, default=5)
    parser.add_argument('--windows', type=int, default=128)
    parser.add_argument('--splits', type=int, default=64)
    parser.add_argument('--iterations', type=int, default=256)
    parser.add_argument('--json-out')
    args = parser.parse_args()

    res = {'baseline': [], 'candidate': []}
    for index in range(args.runs):
        order = ('baseline', 'candidate') if index % 2 == 0 else ('candidate', 'baseline')
        for side in order:
            binary = args.baseline if side == 'baseline' else args.candidate
            res[side].append(run_once(binary, args.windows, args.splits, args.iterations))
            print(f'mut run {index + 1}/{args.runs}: {side} done', file=sys.stderr)
    summary = {}
    metrics = ['create_windows_ms', 'create_splits_ms', 'close_splits_ms', 'close_windows_ms', 'rename_7char_us', 'peak_rss_bytes']
    for side in ('baseline', 'candidate'):
        summary[side] = {
            metric: {
                'median': statistics.median(row[metric] for row in res[side]),
                'min': min(row[metric] for row in res[side]),
                'max': max(row[metric] for row in res[side]),
            }
            for metric in metrics
        }
    ratios = {metric: summary['baseline'][metric]['median'] / summary['candidate'][metric]['median'] for metric in metrics}
    paired = {}
    for metric in metrics:
        values = [
            baseline[metric] / candidate[metric]
            for baseline, candidate in zip(res['baseline'], res['candidate'])
        ]
        paired[metric] = {
            'median': statistics.median(values),
            'min': min(values),
            'max': max(values),
        }
    out = {
        'runs': res,
        'summary': summary,
        'improvement_ratio': ratios,
        'paired_improvement_ratio': paired,
    }
    text = json.dumps(out, indent=2)
    if args.json_out:
        Path(args.json_out).write_text(text + '\n')
    print(text)

if __name__ == '__main__':
    main()
