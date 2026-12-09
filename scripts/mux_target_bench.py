#!/usr/bin/env python3
"""Stress benchmark for indexed mux target resolution.

Measures direct mux request throughput for repeated focus, rename, and completed
wait operations in a server containing many windows, panes, and tombstones.
"""
import argparse, json, os, statistics, subprocess, sys, tempfile, time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
import mux_bench


def spawn(label):
    return {
        'argv': ['/bin/true'],
        'cwd': None,
        'keep_open': True,
        'shell': None,
        'shell_none': True,
        'interactive': False,
        'env': [],
        'label': label,
        'scrollback': 0,
    }


def prefix_key(identifier):
    suffix = identifier.split(':', 1)[1] if ':' in identifier else identifier
    return ''.join(ch for ch in suffix if ch != '-')[:6]


def short_key(identifier):
    return identifier[-6:]


def unique_target(ids, preferred):
    for ident in preferred:
        for key in (prefix_key(ident), short_key(ident)):
            if len(key) != 6:
                continue
            if sum(other.endswith(key) or prefix_key(other) == key for other in ids) == 1:
                return ident, key
    raise RuntimeError('no unique six-character pane target found in this random batch')


def create_batch(probe, panes):
    first = probe.request({'NewSession': {'label': None, 'window_label': None, 'spawn': spawn('p00000')}})['CreatedSession']
    session = first['session_id']
    ids = list(first['pane_ids'])
    for index in range(1, panes):
        created = probe.request({'CreatePane': {
            'session': session,
            'window': None,
            'anchor': None,
            'direction': None,
            'ratio': 50,
            'new_window': True,
            'focus': False,
            'spawn': spawn(f'p{index:05d}'),
        }})['CreatedPane']
        ids.extend(created['pane_ids'])
    return session, ids


def close_all(probe, ids):
    # Batched closes keep setup time bounded while preserving the same final state.
    for chunk_start in range(0, len(ids), 64):
        probe.request({'ClosePanes': {'targets': ids[chunk_start:chunk_start + 64], 'session': None}})


def measure(probe, op, iterations):
    for _ in range(16):
        probe.request(op)
    latencies = []
    first_response = None
    for _ in range(iterations):
        started = time.perf_counter_ns()
        response = probe.request(op)
        latencies.append((time.perf_counter_ns() - started) / 1000)
        if first_response is None:
            first_response = response
    median = statistics.median(latencies)
    return {
        'iterations': iterations,
        'microseconds_per_operation': median,
        'min_microseconds_per_operation': min(latencies),
        'max_microseconds_per_operation': max(latencies),
        'operations_per_second': 1_000_000 / median,
        'responses': {0: first_response},
    }


def summarize_response(response):
    if not response:
        return {'empty': True}
    if not isinstance(response, dict):
        return {'kind': response}
    kind = next(iter(response))
    value = response[kind]
    out = {'kind': kind}
    if isinstance(value, dict):
        for key in ('kind', 'exit_status', 'timed_out', 'label'):
            if key in value:
                out[key] = value[key]
    return out


def run_binary(binary, panes, close_rounds, iterations):
    binary = os.path.abspath(binary)
    with tempfile.TemporaryDirectory(prefix='hlmux-target-bench-') as home:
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
                session, ids = create_batch(probe, panes)
                focus_id, focus_target = unique_target(ids, list(reversed(ids)))
                rename_label = f'p{panes - 1:05d}'

                focus_result = measure(probe, {'Focus': {'session': session, 'target': focus_target}}, iterations)
                rename_result = measure(probe, {'Rename': {'target': rename_label, 'session': None, 'kind': 'pane', 'label': rename_label}}, iterations)
                active_checksum = {
                    'focus': summarize_response(focus_result['responses'][0]),
                    'rename': summarize_response(rename_result['responses'][0]),
                }

                tombstone_target = None
                all_closed = []
                for round_index in range(close_rounds):
                    if round_index:
                        session, ids = create_batch(probe, panes)
                    close_all(probe, ids)
                    all_closed.extend(ids)
                for candidate in reversed(all_closed):
                    try:
                        tombstone_id, tombstone_target = unique_target(all_closed, [candidate])
                        break
                    except RuntimeError:
                        continue
                if tombstone_target is None:
                    raise RuntimeError('no unique tombstone target found')
                wait_result = measure(probe, {'Wait': {'target': tombstone_target, 'session': None, 'timeout_ms': 0}}, iterations)
                checksums = {
                    **active_checksum,
                    'wait': summarize_response(wait_result['responses'][0]),
                }
                probe.close()
            return {
                'binary': binary,
                'settings': {'panes_per_round': panes, 'close_rounds': close_rounds, 'iterations': iterations},
                'focus': {k: v for k, v in focus_result.items() if k != 'responses'},
                'rename': {k: v for k, v in rename_result.items() if k != 'responses'},
                'wait': {k: v for k, v in wait_result.items() if k != 'responses'},
                'response_shapes': checksums,
                'peak_rss_bytes': sampler.peak,
                'server_peak_rss_bytes': sampler.server_peak,
                'children_peak_rss_bytes': sampler.children_peak,
                'rss_samples': sampler.samples,
            }
        finally:
            server.terminate()
            try:
                server.wait(timeout=3)
            except subprocess.TimeoutExpired:
                server.kill()
                server.wait()


def median_rows(rows, key):
    return statistics.median(row[key] for row in rows)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--baseline')
    parser.add_argument('--candidate')
    parser.add_argument('--runs', type=int, default=3)
    parser.add_argument('--panes', type=int, default=256)
    parser.add_argument('--close-rounds', type=int, default=4)
    parser.add_argument('--iterations', type=int, default=256)
    parser.add_argument('--json-out')
    args = parser.parse_args()

    results = {'baseline': [], 'candidate': []}
    for index in range(args.runs):
        order = ('baseline', 'candidate') if index % 2 == 0 else ('candidate', 'baseline')
        for side in order:
            binary = args.baseline if side == 'baseline' else args.candidate
            results[side].append(run_binary(binary, args.panes, args.close_rounds, args.iterations))
            print(f'run {index + 1}/{args.runs}: {side} complete', file=sys.stderr)

    output = {'runs': results, 'summary': {}, 'machine': {'cores': os.cpu_count(), 'loadavg': list(os.getloadavg())}}
    for side, rows in results.items():
        side_summary = {}
        for op in ('focus', 'rename', 'wait'):
            side_summary[op] = {
                'median_us_per_operation': statistics.median(row[op]['microseconds_per_operation'] for row in rows),
                'min_us_per_operation': min(row[op]['microseconds_per_operation'] for row in rows),
                'max_us_per_operation': max(row[op]['microseconds_per_operation'] for row in rows),
                'median_operations_per_second': statistics.median(row[op]['operations_per_second'] for row in rows),
            }
        side_summary['peak_rss_bytes'] = {
            'median': statistics.median(row['peak_rss_bytes'] for row in rows),
            'min': min(row['peak_rss_bytes'] for row in rows),
            'max': max(row['peak_rss_bytes'] for row in rows),
        }
        side_summary['response_shapes'] = rows[0]['response_shapes']
        output['summary'][side] = side_summary
    output['improvement_ratio'] = {}
    for op in ('focus', 'rename', 'wait'):
        output['improvement_ratio'][op] = (
            output['summary']['baseline'][op]['median_us_per_operation']
            / output['summary']['candidate'][op]['median_us_per_operation']
        )
    output['improvement_ratio']['peak_rss_bytes'] = (
        output['summary']['baseline']['peak_rss_bytes']['median']
        / output['summary']['candidate']['peak_rss_bytes']['median']
    )
    output['paired_improvement_ratio'] = {}
    for op in ('focus', 'rename', 'wait', 'peak_rss_bytes'):
        values = []
        for baseline, candidate in zip(results['baseline'], results['candidate']):
            if op == 'peak_rss_bytes':
                baseline_value = baseline[op]
                candidate_value = candidate[op]
            else:
                baseline_value = baseline[op]['microseconds_per_operation']
                candidate_value = candidate[op]['microseconds_per_operation']
            values.append(baseline_value / candidate_value)
        output['paired_improvement_ratio'][op] = {
            'median': statistics.median(values),
            'min': min(values),
            'max': max(values),
        }
    output['response_shapes_match'] = output['summary']['baseline']['response_shapes'] == output['summary']['candidate']['response_shapes']
    text = json.dumps(output, indent=2)
    if args.json_out:
        Path(args.json_out).write_text(text + '\n')
    print(text)


if __name__ == '__main__':
    main()
