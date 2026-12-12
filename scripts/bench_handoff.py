#!/usr/bin/env python3
"""Benchmark portable handoff creation and restoration on macOS.

The fixtures are deterministic repositories with shared upstream history, realistic
source/text files, binary assets, ignored build output, dirty tracked files,
untracked files, and a JSONL transcript. Every measured restore verifies payload
content so a smaller/faster run cannot pass by omitting workspace state.
"""

import argparse
import hashlib
import json
import os
import platform
import random
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from datetime import datetime, timezone
from pathlib import Path


def run(command, cwd=None, **kwargs):
    return subprocess.run(command, cwd=cwd, capture_output=True, **kwargs)


def git(root, args, check=True):
    result = run(['git', *args], cwd=root)
    if check and result.returncode != 0:
        raise RuntimeError(f"git {' '.join(args)} failed: {result.stderr.decode(errors='replace')}")
    return result


def commit(root, message):
    git(root, [
        '-c', 'user.email=bench@example.com',
        '-c', 'user.name=bench',
        'commit', '-qm', message,
    ])


def write_text_files(root, files, file_bytes):
    names = []
    seed = b'hyperlattice handoff benchmark\n'
    for index in range(files):
        directory = root / f'src/area{index % 48:02d}'
        directory.mkdir(parents=True, exist_ok=True)
        path = directory / f'file{index:05d}.txt'
        repeated = str(index).encode() + b'\n' + seed
        path.write_bytes((repeated * (file_bytes // len(repeated) + 1))[:file_bytes])
        names.append(str(path.relative_to(root)))
    return names


def write_binary_assets(root, assets, asset_bytes, directories):
    rng = random.Random(903)
    names = []
    for index in range(assets):
        directory = root / directories[index % len(directories)]
        directory.mkdir(exist_ok=True)
        path = directory / f'asset{index:03d}.bin'
        path.write_bytes(rng.randbytes(asset_bytes))
        names.append(str(path.relative_to(root)))
    return names


def add_batches(root, names):
    for start in range(0, len(names), 400):
        git(root, ['add', '--'] + names[start:start + 400])


def fixture(root, spec):
    marker = root.parent / f'{root.name}.fixture.json'
    wanted = dict(spec)
    if root.exists() and marker.exists() and json.loads(marker.read_text()) == wanted:
        return
    shutil.rmtree(root, ignore_errors=True)
    origin = root.parent / f'{root.name}-origin.git'
    shutil.rmtree(origin, ignore_errors=True)
    root.mkdir(parents=True)
    git(root, ['init', '-q', '-b', 'main'])
    names = write_text_files(root, spec['files'], spec['file_bytes'])
    names += write_binary_assets(root, spec['assets'], spec['asset_bytes'], spec['binary_dirs'])
    (root / '.gitignore').write_text('build/\n*.tmp\n')
    names.append('.gitignore')
    add_batches(root, names)
    commit(root, 'initial')
    rng = random.Random(1000 + spec['files'])
    tracked = names[:-1]
    for generation in range(spec['history_commits']):
        changed = []
        for index in rng.sample(range(len(tracked)), min(24, len(tracked))):
            path = root / tracked[index]
            if path.suffix == '.txt':
                with path.open('ab') as output:
                    output.write(f'history {generation} {index}\n'.encode() * 16)
                changed.append(tracked[index])
        git(root, ['add', '--'] + changed)
        commit(root, f'history {generation}')
    git(root.parent, ['clone', '--bare', '-q', root.name, origin.name])
    git(root, ['remote', 'add', 'origin', str(origin.resolve())])
    git(root, ['push', '-q', '-u', 'origin', 'main'])
    git(root, ['checkout', '-qb', 'feature/handoff-bench'])
    git(root, ['branch', '--set-upstream-to=origin/main', 'feature/handoff-bench'])
    feature = root / 'src/feature_handoff.rs'
    feature.parent.mkdir(exist_ok=True)
    feature.write_text('pub fn handoff_benchmark_feature() -> bool { true }\n' * 64)
    git(root, ['add', 'src/feature_handoff.rs'])
    commit(root, 'feature work')
    apply_dirty_state(root, spec)
    transcript = root.parent / f'{root.name}-transcript.jsonl'
    write_transcript(transcript, spec['transcript_bytes'])
    marker.write_text(json.dumps(wanted))


def dirty_binary(path, payload, mode):
    if mode == 0:
        with path.open('ab') as output:
            output.write(payload)
    elif mode == 1:
        with path.open('r+b') as output:
            output.seek(max(0, path.stat().st_size // 2 - len(payload) // 2))
            output.write(payload)
    else:
        original = path.read_bytes()
        midpoint = len(original) // 2
        path.write_bytes(original[:midpoint] + payload + original[midpoint:])


def apply_dirty_state(root, spec):
    tracked = git(root, ['ls-files']).stdout.decode().splitlines()
    rng = random.Random(2000 + spec['files'])
    for dirty_index, relative in enumerate(rng.sample(tracked, min(spec['dirty_files'], len(tracked)))):
        path = root / relative
        if path.suffix == '.txt':
            with path.open('ab') as output:
                output.write(b'uncommitted handoff state\n' * 32)
        else:
            dirty_binary(
                path,
                rng.randbytes(spec['binary_dirty_bytes']),
                (dirty_index + spec['files']) % 3,
            )
    first_binary = next((root / name for name in tracked if name.endswith('.bin')), None)
    if first_binary is not None:
        dirty_binary(
            first_binary,
            rng.randbytes(spec['binary_dirty_bytes']),
            (spec['files'] + 2) % 3,
        )
    for index in range(spec['untracked_files']):
        path = root / f'notes/untracked{index:02d}.txt'
        path.parent.mkdir(exist_ok=True)
        path.write_text(f'untracked note {index}\n' * 128)
    binary = root / 'notes/untracked-binary.bin'
    binary.parent.mkdir(exist_ok=True)
    binary.write_bytes(rng.randbytes(spec['untracked_binary_bytes']))
    build = root / 'build/intermediate.tmp'
    build.parent.mkdir(exist_ok=True)
    build.write_bytes(b'ignored build bytes\n' * 4096)


def reset_dirty_state(root, spec):
    git(root, ['restore', '--worktree', '--staged', ':/'])
    for path in (root / 'notes').glob('*') if (root / 'notes').exists() else []:
        path.unlink()
    apply_dirty_state(root, spec)


def write_transcript(path, wanted):
    rng = random.Random(7200)
    words = 'compiler trace patch artifact mutex render lattice transcript memory latency'.split()
    written = 0
    with path.open('w') as output:
        header = json.dumps({'type': 'session', 'title': 'benchmark', 'cwd': str(path.parent)}) + '\n'
        output.write(header)
        written += len(header)
        index = 0
        while written < wanted:
            text = ' '.join(rng.choice(words) + str(rng.randrange(1000)) for _ in range(90))
            row = json.dumps({'role': 'assistant' if index % 2 else 'user', 'text': text}) + '\n'
            output.write(row)
            written += len(row)
            index += 1


def measure(command):
    with tempfile.TemporaryFile() as stdout, tempfile.TemporaryFile() as stderr:
        started = time.perf_counter()
        proc = subprocess.Popen(command, stdout=stdout, stderr=stderr)
        _, status, usage = os.wait4(proc.pid, 0)
        wall = time.perf_counter() - started
        proc.returncode = os.waitstatus_to_exitcode(status)
        stdout.seek(0)
        stderr.seek(0)
        stdout_bytes = stdout.read()
        stderr_bytes = stderr.read()
    peak_rss_bytes = usage.ru_maxrss
    if sys.platform != 'darwin':
        peak_rss_bytes *= 1024
    if proc.returncode != 0:
        raise RuntimeError(
            f"{' '.join(map(str, command))} failed: {stderr_bytes.decode(errors='replace')}"
        )
    return {
        'wall_s': wall,
        'peak_rss_bytes': peak_rss_bytes,
        'stdout': stdout_bytes,
    }


def included_file_hashes(root):
    tracked = git(root, ['ls-files', '-z']).stdout.split(b'\0')
    untracked = git(root, ['ls-files', '-z', '--others', '--exclude-standard']).stdout.split(b'\0')
    paths = sorted({path.decode() for path in tracked + untracked if path})
    hashes = {}
    for relative in paths:
        path = root / relative
        if path.is_symlink():
            hashes[relative] = 'symlink:' + str(path.readlink())
        elif path.is_file():
            hashes[relative] = 'sha256:' + hashlib.sha256(path.read_bytes()).hexdigest()
    return hashes


def uses_direct_handoff_commands(binary):
    probe = subprocess.run(
        [str(binary), '--home', '/tmp', 'handoff', '--help'],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    return probe.returncode != 0


def verify_restore(target, expected_hashes):
    feature = target / 'src/feature_handoff.rs'
    if 'handoff_benchmark_feature' not in feature.read_text():
        raise RuntimeError('restored worktree is missing the committed feature payload')
    dirty = list((target / 'src').rglob('file*.txt'))
    if not dirty or not any('uncommitted handoff state' in path.read_text(errors='ignore') for path in dirty):
        raise RuntimeError('restored worktree is missing dirty tracked state')
    if not any((target / 'notes').glob('untracked*.txt')):
        raise RuntimeError('restored worktree is missing untracked state')
    if not (target / 'notes/untracked-binary.bin').is_file():
        raise RuntimeError('restored worktree is missing untracked binary state')
    changed = git(target, ['diff', '--name-only', 'HEAD', '--']).stdout.decode()
    if '.bin' not in changed:
        raise RuntimeError('restored worktree is missing dirty binary state')
    if (target / 'build/intermediate.tmp').exists():
        raise RuntimeError('restore included ignored build output despite the default filter')
    actual_hashes = included_file_hashes(target)
    if actual_hashes != expected_hashes:
        missing = sorted(set(expected_hashes) - set(actual_hashes))[:5]
        extra = sorted(set(actual_hashes) - set(expected_hashes))[:5]
        changed = sorted(
            path for path in set(expected_hashes) & set(actual_hashes)
            if expected_hashes[path] != actual_hashes[path]
        )[:5]
        raise RuntimeError(
            'restored workspace content differs from the source: '
            f'missing={missing} extra={extra} changed={changed}'
        )


def repo_bytes(root):
    total = 0
    for path in root.rglob('*'):
        if '.git' in path.relative_to(root).parts:
            continue
        if path.is_file() and not path.is_symlink():
            total += path.stat().st_size
    return total


def summarize(rows):
    grouped = {}
    for row in rows:
        grouped.setdefault((row['scenario'], row['mode']), []).append(row)
    out = {}
    for (scenario, mode), values in grouped.items():
        item = {
            'repeats': len(values),
            'package_bytes': statistics.median(row['package_bytes'] for row in values),
            'workspace_bytes': values[0]['workspace_bytes'],
            'create_wall_s': statistics.median(row['create']['wall_s'] for row in values),
            'create_peak_rss_bytes': max(row['create']['peak_rss_bytes'] for row in values),
            'cold_restore_wall_s': statistics.median(row['cold_restore']['wall_s'] for row in values),
            'cold_restore_peak_rss_bytes': max(row['cold_restore']['peak_rss_bytes'] for row in values),
            'warm_restore_wall_s': statistics.median(row['warm_restore']['wall_s'] for row in values),
            'warm_restore_peak_rss_bytes': max(row['warm_restore']['peak_rss_bytes'] for row in values),
        }
        item['package_reduction_vs_workspace'] = item['workspace_bytes'] / max(1, item['package_bytes'])
        out[f'{scenario}/{mode}'] = item
    for scenario in {key.split('/')[0] for key in out}:
        full = out.get(f'{scenario}/full')
        incremental = out.get(f'{scenario}/incremental')
        if full and incremental:
            incremental['speedup_vs_full_create'] = full['create_wall_s'] / max(0.000001, incremental['create_wall_s'])
            incremental['package_reduction_vs_full'] = full['package_bytes'] / max(1, incremental['package_bytes'])
            incremental['cold_restore_speedup_vs_full'] = full['cold_restore_wall_s'] / max(0.000001, incremental['cold_restore_wall_s'])
    return out


def markdown(summary):
    lines = [
        '| workload | mode | package | create s | create max RSS | cold restore s | cold max RSS | warm restore s | warm max RSS | package reduction vs full |',
        '|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|',
    ]
    for key in sorted(summary):
        row = summary[key]
        scenario, mode = key.split('/')
        reduction = row.get('package_reduction_vs_full')
        lines.append(
            f"| {scenario} | {mode} | {row['package_bytes'] / 1e6:.3f} MB | "
            f"{row['create_wall_s']:.3f} | {row['create_peak_rss_bytes'] / 1e6:.1f} MB | "
            f"{row['cold_restore_wall_s']:.3f} | {row['cold_restore_peak_rss_bytes'] / 1e6:.1f} MB | "
            f"{row['warm_restore_wall_s']:.3f} | {row['warm_restore_peak_rss_bytes'] / 1e6:.1f} MB | "
            f"{reduction:.1f}x |" if reduction else
            f"| {scenario} | {mode} | {row['package_bytes'] / 1e6:.3f} MB | "
            f"{row['create_wall_s']:.3f} | {row['create_peak_rss_bytes'] / 1e6:.1f} MB | "
            f"{row['cold_restore_wall_s']:.3f} | {row['cold_restore_peak_rss_bytes'] / 1e6:.1f} MB | "
            f"{row['warm_restore_wall_s']:.3f} | {row['warm_restore_peak_rss_bytes'] / 1e6:.1f} MB | — |"
        )
    return '\n'.join(lines) + '\n'


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--binary', required=True)
    parser.add_argument('--work', default='/tmp/hyperlattice-handoff-bench')
    parser.add_argument('--repeats', type=int, default=5)
    parser.add_argument('--json-out', required=True)
    parser.add_argument('--markdown-out')
    parser.add_argument('--large', action='store_true', help='include a larger, slower workload')
    parser.add_argument('--keep-work', action='store_true', help='keep per-repeat packages and restored worktrees')
    args = parser.parse_args()

    specs = {
        'small': {
            'files': 240, 'file_bytes': 1600, 'assets': 4, 'asset_bytes': 128 * 1024,
            'history_commits': 10, 'dirty_files': 5, 'untracked_files': 6,
            'transcript_bytes': 128 * 1024,
            'binary_dirty_bytes': 4 * 1024, 'untracked_binary_bytes': 16 * 1024,
            # Split assets across the first and last lexical paths in git diff order.
            'binary_dirs': ['assets', 'zz-assets'],
        },
        'medium': {
            'files': 1400, 'file_bytes': 2800, 'assets': 18, 'asset_bytes': 512 * 1024,
            'history_commits': 34, 'dirty_files': 18, 'untracked_files': 18,
            'transcript_bytes': 512 * 1024,
            'binary_dirty_bytes': 16 * 1024, 'untracked_binary_bytes': 64 * 1024,
            # Binary-first ordering measures the most favorable handoff scan shape.
            'binary_dirs': ['assets'],
        },
    }
    if args.large:
        specs['large'] = {
            'files': 3200, 'file_bytes': 3600, 'assets': 36, 'asset_bytes': 1024 * 1024,
            'history_commits': 56, 'dirty_files': 28, 'untracked_files': 28,
            'transcript_bytes': 4 * 1024 * 1024,
            'binary_dirty_bytes': 32 * 1024, 'untracked_binary_bytes': 128 * 1024,
            # Binary-last ordering avoids overfitting binary-delta latency to path order.
            'binary_dirs': ['zz-assets'],
        }

    binary = Path(args.binary).resolve()
    direct_cli = uses_direct_handoff_commands(binary)
    command_prefix = [] if direct_cli else ['handoff']
    work = Path(args.work).resolve()
    work.mkdir(parents=True, exist_ok=True)
    rows = []
    for scenario, spec in specs.items():
        repo = work / f'{scenario}-repo'
        fixture(repo, spec)
        transcript = work / f'{scenario}-repo-transcript.jsonl'
        workspace_bytes = repo_bytes(repo)
        for repeat in range(args.repeats):
            modes = ['full', 'incremental'] if repeat % 2 == 0 else ['incremental', 'full']
            for mode in modes:
                reset_dirty_state(repo, spec)
                home = work / f'home-{scenario}-{mode}-{repeat}'
                shutil.rmtree(home, ignore_errors=True)
                home.mkdir(parents=True)
                package = work / f'{scenario}-{mode}-{repeat}.hlhandoff'
                package.unlink(missing_ok=True)
                create_command = [
                    str(binary), '--home', str(home), *command_prefix, 'create', str(repo), str(package),
                    '--transcript', str(transcript), '--title', f'{scenario} benchmark', '--json', '--force',
                ]
                if mode == 'full':
                    create_command.append('--full-history')
                expected_hashes = included_file_hashes(repo)
                create = measure(create_command)
                create_payload = json.loads(create.pop('stdout').decode())
                restore_home = work / f'restore-{scenario}-{mode}-{repeat}'
                shutil.rmtree(restore_home, ignore_errors=True)
                restore_home.mkdir(parents=True)
                cold_target = work / f'cold-{scenario}-{mode}-{repeat}'
                shutil.rmtree(cold_target, ignore_errors=True)
                cold = measure([
                    str(binary), '--home', str(restore_home), *command_prefix, 'restore', str(package), str(cold_target), '--json',
                ])
                cold.pop('stdout')
                verify_restore(cold_target, expected_hashes)
                warm_target = work / f'warm-{scenario}-{mode}-{repeat}'
                shutil.rmtree(warm_target, ignore_errors=True)
                warm = measure([
                    str(binary), '--home', str(restore_home), *command_prefix, 'restore', str(package), str(warm_target), '--json',
                ])
                warm.pop('stdout')
                verify_restore(warm_target, expected_hashes)
                rows.append({
                    'scenario': scenario,
                    'mode': mode,
                    'repeat': repeat,
                    'workspace_bytes': workspace_bytes,
                    'package_bytes': create_payload['package_bytes'],
                    'sections': create_payload['sections'],
                    'create': create,
                    'cold_restore': cold,
                    'warm_restore': warm,
                })
                print(f'{scenario}/{mode} repeat {repeat + 1}: create {create["wall_s"]:.3f}s, package {create_payload["package_bytes"]} bytes')
                if not args.keep_work:
                    shutil.rmtree(home, ignore_errors=True)
                    shutil.rmtree(restore_home, ignore_errors=True)
                    shutil.rmtree(cold_target, ignore_errors=True)
                    shutil.rmtree(warm_target, ignore_errors=True)
                    package.unlink(missing_ok=True)

    baseline_rss = measure([str(binary), '--version'])['peak_rss_bytes']
    result = {
        'generated_at': datetime.now(timezone.utc).isoformat(),
        'platform': platform.platform(),
        'machine': platform.machine(),
        'binary': str(binary),
        'handoff_cli': 'direct' if direct_cli else 'hyperlattice handoff',
        'baseline_version_max_rss_bytes': baseline_rss,
        'method': 'median direct wall time; macOS maximum resident set size from wait4; content verified after every restore; full and incremental ordering alternates; binary path ordering and mutation shapes vary by workload',
        'rows': rows,
        'summary': summarize(rows),
    }
    Path(args.json_out).write_text(json.dumps(result, indent=2))
    if args.markdown_out:
        Path(args.markdown_out).write_text(markdown(result['summary']))
    print(json.dumps(result['summary'], indent=2))


if __name__ == '__main__':
    main()
