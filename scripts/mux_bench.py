#!/usr/bin/env python3
"""Benchmark the Hyperlattice multiplexor without changing the work performed.

The throughput workload writes an exact number of bytes into panes and waits until
the server reports those bytes parsed. Peak RSS samples the server process tree.
"""
import argparse, ctypes, fcntl, json, os, pty, select, socket, statistics, struct, subprocess, tempfile, termios, threading, time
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


def sys_platform_is_darwin():
    return os.uname().sysname == 'Darwin'


class ProcBsdInfo(ctypes.Structure):
    _fields_ = [
        ('flags', ctypes.c_uint32), ('status', ctypes.c_uint32), ('xstatus', ctypes.c_uint32),
        ('pid', ctypes.c_uint32), ('ppid', ctypes.c_uint32), ('uid', ctypes.c_uint32),
        ('gid', ctypes.c_uint32), ('ruid', ctypes.c_uint32), ('rgid', ctypes.c_uint32),
        ('svuid', ctypes.c_uint32), ('svgid', ctypes.c_uint32), ('rfu', ctypes.c_uint32),
        ('comm', ctypes.c_char * 16), ('name', ctypes.c_char * 32),
        ('nfiles', ctypes.c_uint32), ('pgid', ctypes.c_uint32), ('pjobc', ctypes.c_uint32),
        ('tdev', ctypes.c_uint32), ('tpgid', ctypes.c_uint32), ('nice', ctypes.c_int32),
        ('start_sec', ctypes.c_uint64), ('start_usec', ctypes.c_uint64),
    ]


class ProcTaskInfo(ctypes.Structure):
    _fields_ = [
        ('virtual_size', ctypes.c_uint64), ('resident_size', ctypes.c_uint64),
        ('total_user', ctypes.c_uint64), ('total_system', ctypes.c_uint64),
        ('threads_user', ctypes.c_uint64), ('threads_system', ctypes.c_uint64),
        ('policy', ctypes.c_int32), ('faults', ctypes.c_int32), ('pageins', ctypes.c_int32),
        ('cow_faults', ctypes.c_int32), ('messages_sent', ctypes.c_int32),
        ('messages_received', ctypes.c_int32), ('syscalls_mach', ctypes.c_int32),
        ('syscalls_unix', ctypes.c_int32), ('csw', ctypes.c_int32),
        ('threadnum', ctypes.c_int32), ('numrunning', ctypes.c_int32), ('priority', ctypes.c_int32),
    ]


def darwin_process_stats():
    try:
        libproc = ctypes.CDLL('libproc.dylib')
        pids = (ctypes.c_int * 8192)()
        count = libproc.proc_listallpids(pids, ctypes.sizeof(pids))
        stats = {}
        for pid in pids[:count]:
            bsd = ProcBsdInfo()
            if libproc.proc_pidinfo(pid, 3, 0, ctypes.byref(bsd), ctypes.sizeof(bsd)) != ctypes.sizeof(bsd):
                continue
            task = ProcTaskInfo()
            if libproc.proc_pidinfo(pid, 4, 0, ctypes.byref(task), ctypes.sizeof(task)) != ctypes.sizeof(task):
                continue
            stats[bsd.pid] = (bsd.ppid, task.resident_size)
        return stats
    except (AttributeError, OSError, ValueError):
        return {}


def process_stats():
    """Return pid -> (parent pid, resident bytes) for one process-table snapshot."""
    if os.name != 'posix':
        return {}
    if Path('/proc').exists():
        stats = {}
        for entry in Path('/proc').iterdir():
            if not entry.name.isdigit():
                continue
            try:
                stat = (entry / 'stat').read_text()
                ppid = int(stat[stat.rfind(')') + 2:].split()[1])
                rss = int((entry / 'statm').read_text().split()[1]) * os.sysconf('SC_PAGE_SIZE')
                stats[int(entry.name)] = (ppid, rss)
            except (FileNotFoundError, ProcessLookupError, IndexError, ValueError, PermissionError):
                pass
        return stats
    if sys_platform_is_darwin():
        stats = darwin_process_stats()
        if stats:
            return stats
        result = run(['/bin/ps', '-axo', 'pid=,ppid=,rss='])
        if result.returncode != 0:
            return {}
        stats = {}
        for line in result.stdout.splitlines():
            parts = line.split()
            if len(parts) != 3:
                continue
            try:
                pid, ppid, rss_kb = (int(part) for part in parts)
            except ValueError:
                continue
            stats[pid] = (ppid, rss_kb * 1024)
        return stats
    return {}

def statm_rss(pid, stats=None):
    return (stats or process_stats()).get(pid, (0, 0))[1]

def process_tree(root, stats=None):
    parents = {pid: ppid for pid, (ppid, _rss) in (stats or process_stats()).items()}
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
        interval = .02
        while not self.stop.is_set():
            stats = process_stats()
            tree = process_tree(self.pid, stats)
            total = sum(statm_rss(pid, stats) for pid in tree)
            server = statm_rss(self.pid, stats)
            self.peak = max(self.peak, total)
            self.server_peak = max(self.server_peak, server)
            self.children_peak = max(self.children_peak, total - server)
            self.samples += 1
            time.sleep(interval)
    def __enter__(self):
        self.thread.start()
        return self
    def __exit__(self, *args):
        self.stop.set()
        self.thread.join()
        # Sample once more after the workload completes.
        stats = process_stats()
        tree = process_tree(self.pid, stats)
        total = sum(statm_rss(pid, stats) for pid in tree)
        server = statm_rss(self.pid, stats)
        self.peak = max(self.peak, total)
        self.server_peak = max(self.server_peak, server)
        self.children_peak = max(self.children_peak, total - server)

def inspect_pane(binary, home, pane):
    return json.loads(cli(binary, home, 'pane', 'inspect', pane, '--json'))


def writer_mode(workload):
    return {'uniform': '0', 'mixed': '1', 'styled': '2'}[workload]


def ensure_writer():
    path = Path(f'/tmp/hlmux-bench-writer-v3-{os.getuid()}')
    source_path = Path(str(path) + '.c')
    source = r"""
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
int main(int argc, char **argv) {
    if (argc != 4) return 2;
    long long total = atoll(argv[1]);
    const char *release = argv[2];
    int mode = atoi(argv[3]);
    const char alphabet[] = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    while (access(release, F_OK) != 0) usleep(1000);
    char chunk[8192];
    long long written = 0;
    while (written < total) {
        size_t amount = sizeof(chunk);
        if (total - written < (long long)amount) amount = (size_t)(total - written);
        if (mode == 2) {
            size_t pos = 0;
            if (written == 0) {
                const char escape[] = "\033[32m";
                for (size_t i = 0; i < 5 && pos < amount; i++) chunk[pos++] = escape[i];
            }
            long long visible = written > 0 ? written - 5 : 0;
            for (; pos < amount; pos++) chunk[pos] = alphabet[(visible + (long long)pos - (written == 0 ? 5 : 0)) % 62];
        } else if (mode == 1) {
            for (size_t i = 0; i < amount; i++) chunk[i] = alphabet[(written + (long long)i) % 62];
        } else {
            memset(chunk, 'x', amount);
        }
        size_t offset = 0;
        while (offset < amount) {
            ssize_t rc = write(1, chunk + offset, amount - offset);
            if (rc <= 0) return 1;
            offset += (size_t)rc;
            written += rc;
        }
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


class PaneProbe:
    def __init__(self, root):
        meta = json.loads((Path(root) / 'server.json').read_text())
        endpoint = meta['endpoint'].removeprefix('tcp://')
        host, port = endpoint.rsplit(':', 1)
        self.sock = socket.create_connection((host, int(port)), timeout=5)
        self.sock.settimeout(5)
        self.next_id = 0
        self._send(1, {'token': meta['token'], 'protocol': 1, 'client': 'mux-bench-probe'})
        kind, _ = self._recv()
        if kind != 2:
            raise RuntimeError('mux server rejected benchmark probe hello')

    def _send(self, kind, value):
        payload = json.dumps(value, separators=(',', ':')).encode()
        self.sock.sendall(struct.pack('<I', len(payload) + 1) + bytes([kind]) + payload)

    def _recv(self):
        def exact(count):
            data = b''
            while len(data) < count:
                part = self.sock.recv(count - len(data))
                if not part:
                    raise EOFError('mux server closed benchmark probe')
                data += part
            return data
        length = struct.unpack('<I', exact(4))[0]
        data = exact(length)
        return data[0], data[1:]

    def request(self, op):
        self.next_id += 1
        request_id = self.next_id
        self._send(3, {'request_id': request_id, 'op': op})
        while True:
            kind, payload = self._recv()
            if kind != 4:
                continue
            envelope = json.loads(payload)
            if envelope.get('request_id') != request_id:
                continue
            if envelope.get('error'):
                raise RuntimeError(envelope['error'])
            return envelope.get('response')

    def panes(self, session):
        return self.request({'ListPanes': {'session': session}}).get('Panes', [])

    def close(self):
        self.sock.close()

def validate_output_shape(binary, home, session, pane, bytes_per_pane, cols, workload):
    text = cli(binary, home, 'capture', '--session', session, '--block', pane, '--format', 'text', '--trim', '--unwrap')
    if not text.endswith('\n'):
        return 'capture did not end with a newline'
    visible = text[:-1]
    visible_bytes = bytes_per_pane - (5 if workload == 'styled' else 0)
    if len(visible) > visible_bytes:
        return f'capture kept {len(visible)} visible bytes, more than the {visible_bytes} bytes written'
    if workload in ('mixed', 'styled'):
        alphabet = 'abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789'
        start = visible_bytes - len(visible)
        expected = ''.join(alphabet[(start + index) % len(alphabet)] for index in range(len(visible)))
        if visible != expected:
            mismatch = next((i for i, (a, b) in enumerate(zip(visible, expected)) if a != b), min(len(visible), len(expected)))
            return f'capture did not contain the exact mixed byte-stream suffix in terminal order len={len(visible)} mismatch={mismatch} tail={visible[-120:]!r} got={visible[mismatch:mismatch+30]!r} want={expected[mismatch:mismatch+30]!r}'
    elif visible != 'x' * len(visible):
        return 'capture contained bytes other than the x-only terminal output suffix'
    return None

def throughput(binary, home, session, panes, bytes_per_pane, sampler, workload):
    chunk = 8192
    writes = bytes_per_pane // chunk
    if writes * chunk != bytes_per_pane:
        raise ValueError('bytes per pane must be a multiple of 8192')
    release = os.path.join(home, 'start-writers')
    writer = ensure_writer()
    targets = []
    for _ in range(panes):
        out = cli(binary, home, 'run', '--session', session, '--shell-none=none', '--', writer, str(bytes_per_pane), release, writer_mode(workload))
        targets.append(out.strip().splitlines()[-1])
    # All writers are blocked before this point, so the measurement starts with
    # byte production rather than CLI/process startup.
    probe = PaneProbe(os.path.join(home, 'mux'))
    started = time.perf_counter()
    Path(release).touch()
    expected = bytes_per_pane
    deadline = time.time() + 60
    remaining = set(targets)
    while remaining and time.time() < deadline:
        # Poll all panes in one CLI request. Spawning one inspect command per
        # pane would make the measurement itself a significant server load.
        rows = probe.panes(session)
        by_id = {row['id']: row for row in rows}
        for pane in list(remaining):
            info = by_id.get(pane) or next((row for row in rows if row['id'].startswith(pane) or pane.startswith(row['id'])), {})
            if info.get('output_bytes', 0) >= expected:
                remaining.remove(pane)
        if remaining:
            time.sleep(.002)
    elapsed = time.perf_counter() - started
    probe.close()
    if remaining:
        raise RuntimeError(f'throughput timed out waiting for {len(remaining)} panes')
    errors = 0
    exact = 0
    completed = 0
    for pane in targets:
        info = inspect_pane(binary, home, pane)
        completed += info.get('output_bytes', 0)
        exact += info.get('output_bytes') == expected
        shape_error = validate_output_shape(binary, home, session, pane, bytes_per_pane, int(info.get("cols", 80)), workload)
        if shape_error:
            errors += 1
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

def one_iteration(binary, panes, bytes_per_pane, scrollback, workload):
    binary = os.path.abspath(binary)
    with tempfile.TemporaryDirectory(prefix='hlmux-bench-') as home:
        root = os.path.join(home, 'mux')
        os.makedirs(root, exist_ok=True)
        companion = os.path.join(os.path.dirname(binary), 'hyperlattice-mux-server')
        if os.path.exists(companion) and os.access(companion, os.X_OK):
            server_cmd = [companion, '--root', root, '--scrollback', str(scrollback)]
        else:
            server_cmd = [binary, '--home', home, 'mux', 'server', 'run', '--root', root, '--scrollback', str(scrollback)]
        server = subprocess.Popen(
            server_cmd,
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        try:
            wait_file(Path(root) / 'server.json')
            writer = ensure_writer()
            release = os.path.join(home, 'start-writers')
            session = cli(binary, home, 'new', 'bench', '--shell-none=none', '--', writer, '0', release, writer_mode(workload)).strip()
            # Pane creation latency measures the normal CLI entry point end to end.
            create_start = time.perf_counter()
            pane = cli(binary, home, 'run', '--session', session, '--shell-none=none', '--', writer, '0', release, writer_mode(workload)).strip().splitlines()[-1]
            create_latency = time.perf_counter() - create_start
            run([binary, '--home', home, 'mux', 'pane', 'close', pane, '--session', session], timeout=5)
            attach = attach_latency(binary, home, session)
            with RssSampler(server.pid) as sampler:
                output = throughput(binary, home, session, panes, bytes_per_pane, sampler, workload)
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
    parser.add_argument('--workload', choices=['uniform', 'mixed', 'styled'], default='uniform')
    parser.add_argument('--json-out')
    args = parser.parse_args()
    if args.binary:
        rows = [one_iteration(args.binary, args.panes, args.bytes_per_pane, args.scrollback, args.workload) for _ in range(args.runs)]
        result = {'binary': os.path.abspath(args.binary), 'workload': args.workload, 'rows': rows, 'summary': summarize(rows)}
    else:
        results = {'baseline': [], 'candidate': []}
        for index in range(args.runs):
            first, second = ('baseline', 'candidate') if index % 2 == 0 else ('candidate', 'baseline')
            for side in (first, second):
                binary = args.baseline if side == 'baseline' else args.candidate
                results[side].append(one_iteration(binary, args.panes, args.bytes_per_pane, args.scrollback, args.workload))
        result = {
            'workload': args.workload,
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
