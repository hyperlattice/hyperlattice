// direct pty read + vt100 parse throughput (in-process)
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use std::io::Read as _;
use std::time::Instant;

fn main() {
    let bytes_wanted: usize = std::env::args()
        .nth(1)
        .and_then(|v| v.parse().ok())
        .unwrap_or(8 * 1024 * 1024);
    let pty = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let mut cmd = CommandBuilder::new("/bin/bash");
    cmd.arg("-c");
    cmd.arg(format!(
        "yes x | tr -d '\\n' | head -c {}; echo; echo DONE",
        bytes_wanted
    ));
    let mut child = pty.slave.spawn_command(cmd).unwrap();
    drop(pty.slave);
    let mut reader = pty.master.try_clone_reader().unwrap();
    let mut parser = vt100::Parser::new(24, 80, 0);
    let t0 = Instant::now();
    let mut total = 0usize;
    let mut buf = vec![0u8; 32 * 1024];
    loop {
        let n = reader.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        total += n;
        parser.process(&buf[..n]);
        if total >= bytes_wanted {
            break;
        }
    }
    let dt = t0.elapsed();
    let _ = child.kill();
    println!(
        "DIRECT_PARSE: {} bytes in {:?} = {:.1} MB/s",
        total,
        dt,
        total as f64 / dt.as_secs_f64() / 1e6
    );
}
