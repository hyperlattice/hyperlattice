use crate::model::{Layout, PaneId, SessionId, WindowId};
use crate::wire::SpawnRequest;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const MAGIC: &[u8; 8] = b"HLMUXP\x00\x01";
const MAX_OP_BYTES: u32 = 64 * 1024 * 1024;
const COMPACT_MIN_BYTES: u64 = 1024 * 1024;
const COMPACT_FACTOR: u64 = 4;
const COMPACT_OPS: usize = 4096;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredWindow {
    pub id: WindowId,
    pub label: Option<String>,
    pub layout: Layout,
    pub focused: PaneId,
    pub previous_focused: Option<PaneId>,
    pub zoomed: Option<PaneId>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredPane {
    pub id: PaneId,
    pub spawn: SpawnRequest,
    pub input_locked: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredSession {
    pub id: SessionId,
    pub label: Option<String>,
    pub windows: Vec<StoredWindow>,
    pub active_window: usize,
    pub rows: u16,
    pub cols: u16,
    pub panes: Vec<StoredPane>,
}

const OP_SNAPSHOT: u8 = 1;
const OP_UPSERT_SESSION: u8 = 2;
const OP_REMOVE_SESSION: u8 = 3;
const OP_BATCH: u8 = 4;

fn state_file(root: &Path) -> PathBuf {
    root.join("sessions.bin")
}

fn write_frame(file: &mut File, tag: u8, payload: &[u8]) -> io::Result<u64> {
    let payload_len = u32::try_from(payload.len() + 1)
        .ok()
        .filter(|len| *len <= MAX_OP_BYTES)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "mux state entry too large"))?;
    file.write_all(&payload_len.to_le_bytes())?;
    file.write_all(&[tag])?;
    file.write_all(payload)?;
    Ok(u64::from(payload_len) + 4)
}

fn write_op<T: serde::Serialize + ?Sized>(file: &mut File, tag: u8, value: &T) -> io::Result<u64> {
    let payload = bincode::serialize(value)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    write_frame(file, tag, &payload)
}

fn write_header(file: &mut File) -> io::Result<()> {
    file.write_all(MAGIC)
}

fn replay_file(path: &Path) -> Vec<StoredSession> {
    let Ok(file) = File::open(path) else {
        return Vec::new();
    };
    replay_reader(file)
}

fn scan_reader(file: File) -> io::Result<(Vec<StoredSession>, u64)> {
    let mut reader = BufReader::new(file);
    let mut magic = [0_u8; 8];
    if reader.read_exact(&mut magic).is_err() || magic != *MAGIC {
        return Ok((Vec::new(), 0));
    }
    let mut valid_end = MAGIC.len() as u64;
    let mut sessions: HashMap<SessionId, StoredSession> = HashMap::new();
    loop {
        let mut len_bytes = [0_u8; 4];
        match reader.read_exact(&mut len_bytes) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(error) => return Err(error),
        }
        let len = u32::from_le_bytes(len_bytes);
        if !(2..=MAX_OP_BYTES).contains(&len) {
            break;
        }
        let mut tag = [0_u8; 1];
        match reader.read_exact(&mut tag) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(error) => return Err(error),
        }
        let mut payload = vec![0_u8; len as usize - 1];
        match reader.read_exact(&mut payload) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(error) => return Err(error),
        }
        match tag[0] {
            OP_SNAPSHOT => {
                let Ok(snapshot) = bincode::deserialize::<Vec<StoredSession>>(&payload) else {
                    break;
                };
                sessions.clear();
                for session in snapshot {
                    sessions.insert(session.id.clone(), session);
                }
            }
            OP_UPSERT_SESSION => {
                let Ok(session) = bincode::deserialize::<StoredSession>(&payload) else {
                    break;
                };
                sessions.insert(session.id.clone(), session);
            }
            OP_REMOVE_SESSION => {
                let Ok(id) = bincode::deserialize::<SessionId>(&payload) else {
                    break;
                };
                sessions.remove(&id);
            }
            OP_BATCH => {
                let Ok((upserts, removes)) =
                    bincode::deserialize::<(Vec<StoredSession>, Vec<SessionId>)>(&payload)
                else {
                    break;
                };
                for id in removes {
                    sessions.remove(&id);
                }
                for session in upserts {
                    sessions.insert(session.id.clone(), session);
                }
            }
            _ => break,
        }
        valid_end += 4 + u64::from(len);
    }
    let mut sessions: Vec<_> = sessions.into_values().collect();
    sessions.sort_by(|left, right| left.id.as_str().cmp(right.id.as_str()));
    Ok((sessions, valid_end))
}

fn replay_reader(file: File) -> Vec<StoredSession> {
    scan_reader(file)
        .map(|(sessions, _)| sessions)
        .unwrap_or_default()
}

pub fn load_persisted_sessions(root: &Path) -> Vec<StoredSession> {
    replay_file(&state_file(root))
}

struct PersistenceInner {
    file: File,
    path: PathBuf,
    tmp: PathBuf,
    offset: u64,
    scratch: Vec<u8>,
    snapshot_bytes: u64,
    ops_since_snapshot: usize,
}

pub struct MetadataPersistence {
    inner: Mutex<PersistenceInner>,
}

impl MetadataPersistence {
    pub fn open(root: &Path) -> io::Result<Self> {
        let path = state_file(root);
        let mut options = OpenOptions::new();
        options.create(true).read(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&path)?;
        let mut offset = file.metadata()?.len();
        if offset == 0 {
            write_header(&mut file)?;
            file.flush()?;
            offset = MAGIC.len() as u64;
        } else {
            let (_, valid_end) = scan_reader(File::open(&path)?)?;
            if valid_end < offset {
                file.set_len(valid_end)?;
                offset = valid_end;
                if offset == 0 {
                    write_header(&mut file)?;
                    file.flush()?;
                    offset = MAGIC.len() as u64;
                }
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(Self {
            inner: Mutex::new(PersistenceInner {
                file,
                tmp: root.join("sessions.bin.tmp"),
                path,
                offset,
                scratch: Vec::new(),
                snapshot_bytes: MAGIC.len() as u64,
                ops_since_snapshot: 0,
            }),
        })
    }

    fn append<T: serde::Serialize + ?Sized>(&self, tag: u8, value: &T) -> io::Result<()> {
        let mut inner = self.inner.lock().unwrap();
        let written = {
            let inner = &mut *inner;
            inner.scratch.clear();
            inner.scratch.extend_from_slice(&[0; 5]);
            bincode::serialize_into(&mut inner.scratch, value)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            let payload_len = u32::try_from(inner.scratch.len() - 4)
                .ok()
                .filter(|len| *len <= MAX_OP_BYTES)
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "mux state entry too large")
                })?;
            inner.scratch[..4].copy_from_slice(&payload_len.to_le_bytes());
            inner.scratch[4] = tag;
            inner.file.write_all(&inner.scratch)?;
            inner.file.flush()?;
            inner.scratch.len() as u64
        };
        inner.offset += written;
        inner.ops_since_snapshot += 1;
        let large_enough =
            inner.offset >= COMPACT_MIN_BYTES.max(inner.snapshot_bytes * COMPACT_FACTOR);
        if inner.ops_since_snapshot >= COMPACT_OPS || large_enough {
            compact_locked(&mut inner)?;
        }
        Ok(())
    }

    pub fn upsert_session(&self, session: &StoredSession) -> io::Result<()> {
        self.append(OP_UPSERT_SESSION, session)
    }

    pub fn remove_session(&self, session: &SessionId) -> io::Result<()> {
        self.append(OP_REMOVE_SESSION, session)
    }

    pub fn write_session_batch(
        &self,
        upserts: &[StoredSession],
        removes: &[SessionId],
    ) -> io::Result<()> {
        self.append(OP_BATCH, &(upserts, removes))
    }

    pub fn write_snapshot(&self, sessions: &[StoredSession]) -> io::Result<()> {
        let mut inner = self.inner.lock().unwrap();
        write_snapshot_file(&inner.tmp, sessions)?;
        std::fs::rename(&inner.tmp, &inner.path)?;
        inner.file = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(&inner.path)?;
        inner.offset = inner.file.metadata()?.len();
        inner.snapshot_bytes = inner.offset;
        inner.ops_since_snapshot = 0;
        Ok(())
    }
}

fn write_snapshot_file(path: &Path, sessions: &[StoredSession]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    write_header(&mut file)?;
    write_op(&mut file, OP_SNAPSHOT, sessions)?;
    file.flush()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

fn compact_locked(inner: &mut PersistenceInner) -> io::Result<()> {
    inner.file.flush()?;
    let sessions = replay_file(&inner.path);
    write_snapshot_file(&inner.tmp, &sessions)?;
    std::fs::rename(&inner.tmp, &inner.path)?;
    inner.file = OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(&inner.path)?;
    inner.offset = inner.file.metadata()?.len();
    inner.snapshot_bytes = inner.offset;
    inner.ops_since_snapshot = 0;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{CommandSpec, DEFAULT_COLS, DEFAULT_ROWS};

    fn stored_session(id: &str) -> StoredSession {
        let pane = PaneId::new();
        StoredSession {
            id: id.parse().unwrap(),
            label: Some(id.into()),
            windows: vec![StoredWindow {
                id: WindowId::new(),
                label: None,
                layout: Layout::Pane(pane.clone()),
                focused: pane.clone(),
                previous_focused: None,
                zoomed: None,
            }],
            active_window: 0,
            rows: DEFAULT_ROWS,
            cols: DEFAULT_COLS,
            panes: vec![StoredPane {
                id: pane,
                spawn: SpawnRequest {
                    argv: vec!["sleep".into(), "60".into()],
                    cwd: None,
                    keep_open: false,
                    shell: None,
                    shell_none: true,
                    interactive: false,
                    env: Vec::new(),
                    label: None,
                    scrollback: None,
                    restore: false,
                    resume_command: None,
                },
                input_locked: false,
            }],
        }
    }

    #[test]
    fn journal_replays_latest_session_records() {
        let temp = tempfile::tempdir().unwrap();
        let persistence = MetadataPersistence::open(temp.path()).unwrap();
        let mut session = stored_session("session:test");
        persistence.upsert_session(&session).unwrap();
        session.label = Some("renamed".into());
        persistence.upsert_session(&session).unwrap();
        let sessions = load_persisted_sessions(temp.path());
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].label.as_deref(), Some("renamed"));
        persistence.remove_session(&session.id).unwrap();
        assert!(load_persisted_sessions(temp.path()).is_empty());
    }

    #[test]
    fn snapshot_round_trips_layout_and_spawn_metadata() {
        let temp = tempfile::tempdir().unwrap();
        let persistence = MetadataPersistence::open(temp.path()).unwrap();
        let session = stored_session("session:snapshot");
        persistence
            .write_snapshot(std::slice::from_ref(&session))
            .unwrap();
        let sessions = load_persisted_sessions(temp.path());
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].panes[0].spawn.argv, session.panes[0].spawn.argv);
        assert_eq!(sessions[0].windows[0].layout, session.windows[0].layout);
    }

    #[test]
    fn batch_replays_removes_and_upserts_together() {
        let temp = tempfile::tempdir().unwrap();
        let persistence = MetadataPersistence::open(temp.path()).unwrap();
        let moved = stored_session("session:target");
        let removed = stored_session("session:source");
        persistence.upsert_session(&removed).unwrap();
        persistence
            .write_session_batch(
                std::slice::from_ref(&moved),
                std::slice::from_ref(&removed.id),
            )
            .unwrap();
        let sessions = load_persisted_sessions(temp.path());
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, moved.id);
    }

    #[test]
    fn opening_truncates_a_partial_tail_before_appending() {
        let temp = tempfile::tempdir().unwrap();
        let persistence = MetadataPersistence::open(temp.path()).unwrap();
        let mut session = stored_session("session:recover");
        persistence.upsert_session(&session).unwrap();
        drop(persistence);
        std::fs::OpenOptions::new()
            .append(true)
            .open(temp.path().join("sessions.bin"))
            .unwrap()
            .write_all(&[64, 0, 0, 0, OP_UPSERT_SESSION, 1, 2])
            .unwrap();

        let persistence = MetadataPersistence::open(temp.path()).unwrap();
        session.label = Some("after-recovery".into());
        persistence.upsert_session(&session).unwrap();
        let sessions = load_persisted_sessions(temp.path());
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].label.as_deref(), Some("after-recovery"));
    }

    #[test]
    fn command_spec_round_trip() {
        let spec = CommandSpec::default();
        let bytes = bincode::serialize(&spec).unwrap();
        let decoded: CommandSpec = bincode::deserialize(&bytes).unwrap();
        assert_eq!(decoded.argv, spec.argv);
    }
}
