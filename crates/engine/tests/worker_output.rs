use hl_engine::orchestrator::{OutputCursor, scan_stderr};
use std::io::Write;

#[test]
fn stderr_reports_only_the_new_suffix_and_handles_truncation() {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    let mut cursor = OutputCursor::default();
    file.write_all(b"old error\n").unwrap();
    assert_eq!(scan_stderr(file.path(), &mut cursor).unwrap(), 10);
    assert_eq!(cursor.last_error.take().as_deref(), Some("old error"));
    file.write_all(b" \n").unwrap();
    assert_eq!(scan_stderr(file.path(), &mut cursor).unwrap(), 2);
    assert_eq!(cursor.last_error, None);
    file.write_all(&vec![b'x'; 65536]).unwrap();
    file.write_all(b"\nnew error\n\n").unwrap();
    assert_eq!(scan_stderr(file.path(), &mut cursor).unwrap(), 65536 + 12);
    assert_eq!(cursor.last_error.as_deref(), Some("new error"));
    file.write_all(b"later\n").unwrap();
    assert_eq!(scan_stderr(file.path(), &mut cursor).unwrap(), 6);
    assert_eq!(cursor.last_error.take().as_deref(), Some("new error"));
    assert_eq!(scan_stderr(file.path(), &mut cursor).unwrap(), 0);
    std::fs::write(file.path(), "rotated\n").unwrap();
    assert_eq!(scan_stderr(file.path(), &mut cursor).unwrap(), 8);
    assert_eq!(cursor.last_error.as_deref(), Some("rotated"));
    assert_eq!(cursor.stderr_offset, 8);
}
