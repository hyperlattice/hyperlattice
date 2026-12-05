#!/usr/bin/env python3
"""Benchmark the Hyperlattice multiplexor without changing the work performed.

The throughput workload writes an exact number of bytes into panes and waits until
the server reports those bytes parsed. Peak RSS samples the server process tree.
"""
import argparse, fcntl, json, os, pty, select, statistics, struct, subprocess, tempfile, termios, threading, time
from pathlib import Path

def run(cmd, **kw):
    return subprocess.run(cmd, text=True, capture_output=True, **kw)

def cli(binary, home, *args, timeout=10):
    result = run([binary, '--home', home, 'mux', *args], timeout=timeout)
    if result.returncode != 0:
        raise RuntimeError(f"command failed {args}: rc={result.returncode}\n{result.stdout}\n{result.stderr}")
    return result.stdout

def wait_file(path, timeout=5):
    end = time.time() + timeout
    while time.time() < end:
        if path.exists():
            return
        time.sleep(.01)
    raise TimeoutError(f"waiting for {path}")

def statm_rss(pid):
    try:
        return int(Path(f'/proc/{pid}/statm').read_text().split()[1]) * os.sysconf('SC_PAGE_SIZE')
    except (FileNotFoundError, IndexError, ValueError):
        return 0

def process_tree(root):
    parents = {}
    for entry in Path('/proc').iterdir():
        if not entry.name.isdigit():
            continue
        try:
            stat = (entry / 'stat').read_text()
            parents[int(entry.name)] = int(stat[stat.rfind(')') + 2:].split()[1])
        except (FileNotFoundError, ProcessLookupError, IndexError, ValueError, PermissionError):
            pass
    seen = {root}
    changed = True
    while changed:
        changed = False
        for pid, ppid in parents.items():
            if ppid in seen and pid not in seen:
                seen.add(pid)
                changed = True
    return seen

class RssSampler:
    def __init__(self, pid):
        self.pid = pid
        self.peak = 0
        self.server_peak = 0
        self.children_peak = 0
        self.samples = 0
        self.stop = threading.Event()
        self.thread = threading.Thread(target=self.loop, daemon=True)
    def loop(self):
        while not self.stop.is_set():
            tree = process_tree(self.pid)
            total = sum(statm_rss(pid) for pid in tree)
            server = statm_rss(self.pid)
            self.peak = max(self.peak, total)
            self.server_peak = max(self.server_peak, server)
            self.children_peak = max(self.children_peak, total - server)
            self.samples += 1
            time.sleep(.02)
    def __enter__(self):
        self.thread.start()
        return self
    def __exit__(self, *args):
        self.stop.set()
        self.thread.join()
        # Sample once more after the workload completes.
        tree = process_tree(self.pid)
        total = sum(statm_rss(pid) for pid in tree)
        server = statm_rss(self.pid)
        self.peak = max(self.peak, total)
        self.server_peak = max(self.server_peak, server)
        self.children_peak = max(self.children_peak, total - server)

def inspect_pane(binary, home, pane):
    return json.loads(cli(binary, home, 'pane', 'inspect', pane, '--json'))


def ensure_writer():
    path = Path(f'/tmp/hlmux-bench-writer-{os.getuid()}')
    source_path = Path(str(path) + '.c')
    source = r"""
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
int main(int argc, char **argv) {
    if (argc != 3) return 2;
    long long total = atoll(argv[1]);
    const char *release = argv[2];
    while (access(release, F_OK) != 0) usleep(1000);
    char chunk[8192];
    memset(chunk, 'x', sizeof(chunk));
    long long written = 0;
    while (written < total) {
        size_t amount = sizeof(chunk);
        if (total - written < (long long)amount) amount = (size_t)(total - written);
        ssize_t rc = write(1, chunk, amount);
        if (rc <= 0) return 1;
        written += rc;
    }
    sleep(120);
    return 0;
}
"""
    if not path.exists():
        source_path.write_text(source)
        result = subprocess.run(['cc', '-O2', '-o', str(path), str(source_path)], capture_output=True)
        if result.returncode != 0:
            raise RuntimeError('could not compile benchmark writer')
    return str(path)

def throughput(binary, home, session, panes, bytes_per_pane, sampler):
    chunk = 8192
    writes = bytes_per_pane // chunk
    if writes * chunk != bytes_per_pane:
        raise ValueError('bytes per pane must be a multiple of 8192')
    release = os.path.join(home, 'start-writers')
    writer = ensure_writer()
    targets = []
    for _ in range(panes):
        out = cli(binary, home, 'run', '--session', session, '--shell-none=none', '--', writer, str(bytes_per_pane), release)
        targets.append(out.strip().splitlines()[-1])
    # All writers are blocked before this point, so the measurement starts with
    # byte production rather than CLI/process startup.
    started = time.perf_counter()
    Path(release).touch()
    expected = bytes_per_pane
    deadline = time.time() + 60
    remaining = set(targets)
    while remaining and time.time() < deadline:
        # Poll all panes in one CLI request. Spawning one inspect command per
        # pane would make the measurement itself a significant server load.
        rows = json.loads(cli(binary, home, 'pane', 'ls', '--session', session, '--json'))
        by_id = {row['id']: row for row in rows}
        for pane in list(remaining):
            info = by_id.get(pane) or next((row for row in rows if row['id'].startswith(pane) or pane.startswith(row['id'])), {})
            if info.get('output_bytes', 0) >= expected:
                remaining.remove(pane)
        if remaining:
            time.sleep(.02)
    elapsed = time.perf_counter() - started
    if remaining:
        raise RuntimeError(f'throughput timed out waiting for {len(remaining)} panes')
    errors = 0
    exact = 0
    completed = 0
    for pane in targets:
        info = inspect_pane(binary, home, pane)
        completed += info.get('output_bytes', 0)
        exact += info.get('output_bytes') == expected
    for pane in targets:
        run([binary, '--home', home, 'mux', 'pane', 'close', pane, '--session', session], timeout=5)
    return {
        'elapsed_seconds': elapsed,
        'bytes_per_second': bytes_per_pane * panes / elapsed,
        'mib_per_second': bytes_per_pane * panes / elapsed / 1024 / 1024,
        'completed_bytes': completed,
        'expected_bytes': bytes_per_pane * panes,
        'exact_panes': exact,
        'pane_count': panes,
        'errors': errors,
    }

def attach_latency(binary, home, session):
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 30, 100, 0, 0))
    started = time.perf_counter()
    proc = subprocess.Popen(
        [binary, '--home', home, 'mux', 'attach', session],
        stdin=slave, stdout=slave, stderr=slave, close_fds=True,
    )
    os.close(slave)
    latency = None
    output = b''
    end = time.time() + 5
    while time.time() < end and proc.poll() is None:
        ready, _, _ = select.select([master], [], [], .05)
        if ready:
            try:
                output += os.read(master, 65536)
            except OSError:
                break
            if b'Ctrl-B d detach' in output:
                latency = time.perf_counter() - started
                break
    if latency is None:
        proc.kill()
        os.close(master)
        raise TimeoutError('attach did not render a first frame')
    os.write(master, b'\x02d')
    try:
        proc.wait(timeout=3)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait()
    os.close(master)
    return latency

def one_iteration(binary, panes, bytes_per_pane, scrollback):
    binary = os.path.abspath(binary)
    with tempfile.TemporaryDirectory(prefix='hlmux-bench-') as home:
        root = os.path.join(home, 'mux')
        os.makedirs(root, exist_ok=True)
        server = subprocess.Popen(
            [binary, '--home', home, 'mux', 'server', 'run', '--root', root, '--scrollback', str(scrollback)],
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        try:
            wait_file(Path(root) / 'server.json')
            writer = ensure_writer()
            release = os.path.join(home, 'start-writers')
            session = cli(binary, home, 'new', 'bench', '--shell-none=none', '--', writer, '0', release).strip()
            # Pane creation latency measures the normal CLI entry point end to end.
            create_start = time.perf_counter()
            pane = cli(binary, home, 'run', '--session', session, '--shell-none=none', '--', writer, '0', release).strip().splitlines()[-1]
            create_latency = time.perf_counter() - create_start
            run([binary, '--home', home, 'mux', 'pane', 'close', pane, '--session', session], timeout=5)
            attach = attach_latency(binary, home, session)
            with RssSampler(server.pid) as sampler:
                output = throughput(binary, home, session, panes, bytes_per_pane, sampler)
            run([binary, '--home', home, 'mux', 'kill', session], timeout=5)
            return {
                'pane_create_ms': create_latency * 1000,
                'attach_ms': attach * 1000,
                'peak_rss_bytes': sampler.peak,
                'server_peak_rss_bytes': sampler.server_peak,
                'children_peak_rss_bytes': sampler.children_peak,
                'rss_samples': sampler.samples,
                **output,
            }
        finally:
            server.terminate()
            try:
                server.wait(timeout=3)
            except subprocess.TimeoutExpired:
                server.kill()
                server.wait()

def summarize(rows):
    keys = ['pane_create_ms', 'attach_ms', 'mib_per_second', 'peak_rss_bytes', 'server_peak_rss_bytes', 'children_peak_rss_bytes']
    out = {}
    for key in keys:
        values = [row[key] for row in rows]
        out[key] = {'median': statistics.median(values), 'min': min(values), 'max': max(values)}
    out['runs'] = len(rows)
    out['completed_bytes'] = sum(row['completed_bytes'] for row in rows)
    out['expected_bytes'] = sum(row['expected_bytes'] for row in rows)
    out['exact_panes'] = sum(row['exact_panes'] for row in rows)
    out['errors'] = sum(row['errors'] for row in rows)
    return out

def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--binary')
    parser.add_argument('--baseline')
    parser.add_argument('--candidate')
    parser.add_argument('--runs', type=int, default=5)
    parser.add_argument('--panes', type=int, default=4)
    parser.add_argument('--bytes-per-pane', type=int, default=8 * 1024 * 1024)
    parser.add_argument('--scrollback', type=int, default=2000)
    parser.add_argument('--json-out')
    args = parser.parse_args()
    if args.binary:
        rows = [one_iteration(args.binary, args.panes, args.bytes_per_pane, args.scrollback) for _ in range(args.runs)]
        result = {'binary': os.path.abspath(args.binary), 'rows': rows, 'summary': summarize(rows)}
    else:
        results = {'baseline': [], 'candidate': []}
        for index in range(args.runs):
            first, second = ('baseline', 'candidate') if index % 2 == 0 else ('candidate', 'baseline')
            for side in (first, second):
                binary = args.baseline if side == 'baseline' else args.candidate
                results[side].append(one_iteration(binary, args.panes, args.bytes_per_pane, args.scrollback))
        result = {
            'baseline': {'binary': os.path.abspath(args.baseline), 'rows': results['baseline'], 'summary': summarize(results['baseline'])},
            'candidate': {'binary': os.path.abspath(args.candidate), 'rows': results['candidate'], 'summary': summarize(results['candidate'])},
        }
        ratios = {}
        for key, higher_better in [('pane_create_ms', False), ('attach_ms', False), ('mib_per_second', True), ('peak_rss_bytes', False)]:
            base = result['baseline']['summary'][key]['median']
            cand = result['candidate']['summary'][key]['median']
            ratios[key] = (cand / base) if higher_better else (base / cand)
        result['improvement_ratio'] = ratios
    result['machine'] = {
        'cores': os.cpu_count(),
        'loadavg': list(os.getloadavg()),
    }
    text = json.dumps(result, indent=2)
    if args.json_out:
        Path(args.json_out).write_text(text + '\n')
    print(text)

if __name__ == '__main__':
    main()
