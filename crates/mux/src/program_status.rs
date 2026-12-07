use crate::model::{ProgramStatus, ProgramStatusKind, ProgramStatusState};
use base64::Engine as _;

const MAX_REPORT_BYTES: usize = 4087;
const MAX_RECORDS: usize = 256;
const MAX_ID_BYTES: usize = 128;
const MAX_ID_DEPTH: usize = 8;
const MAX_SEGMENT_BYTES: usize = 32;
const MAX_APP_BYTES: usize = 32;
const MAX_TITLE_BYTES: usize = 192;
const MAX_TITLE_ENCODED_BYTES: usize = 256;
const MAX_MESSAGE_ENCODED_BYTES: usize = 2732;
const MAX_KEY_BYTES: usize = 16;
const MAX_MESSAGE_BYTES: usize = 2048;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgramStatusReport {
    pub id: Option<String>,
    pub state: ProgramStatusState,
    pub kind: Option<ProgramStatusKind>,
    pub progress: Option<u8>,
    pub app: Option<String>,
    pub title: Option<String>,
    pub message: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProgramStatusUpdate {
    Report(ProgramStatusReport),
    Clear { id: Option<String> },
    ShellPrompt,
    ProcessExit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProgramStatusOsc {
    FeatureQuery,
    Update(ProgramStatusUpdate),
}

#[inline(always)]
pub fn parse_terminal_status_osc(params: &[&[u8]]) -> Option<ProgramStatusOsc> {
    match params {
        [b"7501", b"?"] => Some(ProgramStatusOsc::FeatureQuery),
        [b"7501", body] => parse_report(body).map(ProgramStatusOsc::Update),
        [b"133", b"A", ..] => Some(ProgramStatusOsc::Update(ProgramStatusUpdate::ShellPrompt)),
        _ => None,
    }
}

#[inline(always)]
fn trim_ascii(mut bytes: &[u8]) -> &[u8] {
    while bytes.first().is_some_and(u8::is_ascii_whitespace) {
        bytes = &bytes[1..];
    }
    while bytes.last().is_some_and(u8::is_ascii_whitespace) {
        bytes = &bytes[..bytes.len() - 1];
    }
    bytes
}

#[inline(always)]
fn valid_id(id: &[u8]) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID_BYTES
        && id.split(|byte| *byte == b'/').count() <= MAX_ID_DEPTH
        && id.split(|byte| *byte == b'/').all(|segment| {
            (1..=MAX_SEGMENT_BYTES).contains(&segment.len())
                && segment.iter().all(|byte| {
                    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'+' | b'-')
                })
        })
}

#[inline(always)]
fn decode_text(value: &[u8], max_bytes: usize) -> Option<String> {
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(value)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(value))
        .ok()?;
    if decoded.len() > max_bytes {
        return None;
    }
    let text = String::from_utf8(decoded).ok()?;
    if text.chars().any(char::is_control) {
        return None;
    }
    Some(
        text.chars()
            .filter(|ch| !matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
            .collect(),
    )
}

#[inline(always)]
fn parse_progress(value: &[u8]) -> Option<u8> {
    if value.is_empty() || value.len() > 3 {
        return None;
    }
    let mut progress = 0_u8;
    for byte in value {
        if !byte.is_ascii_digit() {
            return None;
        }
        progress = progress.checked_mul(10)?.checked_add(byte - b'0')?;
    }
    (progress <= 100).then_some(progress)
}

#[inline(always)]
fn parse_report(body: &[u8]) -> Option<ProgramStatusUpdate> {
    if body.len() > MAX_REPORT_BYTES {
        return None;
    }
    let mut state_field = None;
    let mut id_field = None;
    let mut kind_field = None;
    let mut progress_field = None;
    let mut app_field = None;
    let mut title_field = None;
    let mut message_field = None;
    let mut invalid_report = false;
    for pair in body.split(|byte| *byte == b':') {
        let pair = trim_ascii(pair);
        let Some(equal) = pair.iter().position(|byte| *byte == b'=') else {
            continue;
        };
        let key = trim_ascii(&pair[..equal]);
        if key.len() > MAX_KEY_BYTES {
            return None;
        }
        let value = trim_ascii(&pair[equal + 1..]);
        let security_sensitive_key = matches!(key, b"id" | b"title" | b"msg");
        if !value.iter().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'_' | b'.' | b',' | b'+' | b'/' | b'=' | b'-')
        }) {
            invalid_report |= security_sensitive_key;
            continue;
        }
        match key {
            b"state" => state_field = Some(value),
            b"id" => {
                invalid_report |= !valid_id(value);
                id_field = Some(value);
            }
            b"kind" => kind_field = Some(value),
            b"progress" => progress_field = Some(value),
            b"app" => {
                if value.len() > MAX_APP_BYTES {
                    return None;
                }
                app_field = Some(value);
            }
            b"title" => {
                invalid_report |= value.len() > MAX_TITLE_ENCODED_BYTES
                    || decode_text(value, MAX_TITLE_BYTES).is_none();
                title_field = Some(value);
            }
            b"msg" => {
                invalid_report |= value.len() > MAX_MESSAGE_ENCODED_BYTES
                    || decode_text(value, MAX_MESSAGE_BYTES).is_none();
                message_field = Some(value);
            }
            _ => {}
        }
    }
    if invalid_report {
        return None;
    }
    let state = match state_field? {
        b"idle" => ProgramStatusState::Idle,
        b"working" => ProgramStatusState::Working,
        b"done" => ProgramStatusState::Done,
        b"blocked" => ProgramStatusState::Blocked,
        b"error" => ProgramStatusState::Error,
        b"clear" => {
            let id =
                id_field.map(|id| String::from_utf8(id.to_vec()).expect("validated IDs are ASCII"));
            return Some(ProgramStatusUpdate::Clear { id });
        }
        _ => return None,
    };
    let id = id_field.map(|id| String::from_utf8(id.to_vec()).expect("validated IDs are ASCII"));
    let kind = if state == ProgramStatusState::Blocked {
        kind_field.and_then(|kind| match kind {
            b"permission" => Some(ProgramStatusKind::Permission),
            b"question" => Some(ProgramStatusKind::Question),
            b"auth" => Some(ProgramStatusKind::Auth),
            _ => None,
        })
    } else {
        None
    };
    let progress = if matches!(
        state,
        ProgramStatusState::Working | ProgramStatusState::Blocked
    ) {
        progress_field.and_then(parse_progress)
    } else {
        None
    };
    let app = app_field.and_then(|app| {
        (!app.is_empty()
            && app.iter().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'+' | b'-')
            }))
        .then(|| String::from_utf8(app.to_vec()).expect("valid applications are ASCII"))
    });
    let title = title_field
        .map(|title| decode_text(title, MAX_TITLE_BYTES).expect("validated titles decode"));
    let message = message_field
        .map(|message| decode_text(message, MAX_MESSAGE_BYTES).expect("validated messages decode"));
    Some(ProgramStatusUpdate::Report(ProgramStatusReport {
        id,
        state,
        kind,
        progress,
        app,
        title,
        message,
    }))
}

#[derive(Clone, Debug)]
struct StoredProgramStatus {
    report: ProgramStatusReport,
    sequence: u64,
}

#[derive(Clone, Debug, Default)]
pub struct ProgramStatusBook {
    records: Vec<(String, StoredProgramStatus)>,
    next_sequence: u64,
    active_cache: Option<ProgramStatus>,
}

impl ProgramStatusBook {
    #[inline(always)]
    pub fn apply(&mut self, update: ProgramStatusUpdate) -> (bool, Option<ProgramStatus>) {
        let before = self.active_cache.take();
        match update {
            ProgramStatusUpdate::Report(report) => self.insert_report(report),
            ProgramStatusUpdate::Clear { id } => self.clear(id.as_deref()),
            ProgramStatusUpdate::ShellPrompt | ProgramStatusUpdate::ProcessExit => {
                self.records.retain(|(_, record)| {
                    !matches!(
                        record.report.state,
                        ProgramStatusState::Working | ProgramStatusState::Blocked
                    )
                });
            }
        }

        let (unchanged, after) = if let Some((id, record)) = self.active_record() {
            if before
                .as_ref()
                .is_some_and(|before| self.record_matches_status(id, record, before))
            {
                (true, before)
            } else {
                (false, Some(self.public_status(id, record)))
            }
        } else {
            (before.is_none(), None)
        };
        self.active_cache = after;
        (!unchanged, self.active_cache.clone())
    }

    #[inline(always)]
    pub fn active(&self) -> Option<ProgramStatus> {
        self.active_cache.clone()
    }

    #[inline(always)]
    fn active_record(&self) -> Option<(&str, &StoredProgramStatus)> {
        self.records
            .iter()
            .max_by_key(|(_, record)| (status_priority(record.report.state), record.sequence))
            .map(|(id, record)| (id.as_str(), record))
    }

    #[inline(always)]
    fn record_matches_status(
        &self,
        id: &str,
        record: &StoredProgramStatus,
        status: &ProgramStatus,
    ) -> bool {
        let report = &record.report;
        let public_id = (!id.is_empty()).then_some(id);
        status.id.as_deref() == public_id
            && status.state == report.state
            && status.kind == report.kind
            && status.progress == report.progress
            && status.app.as_deref() == report.app.as_deref().or_else(|| self.inherited_app(id))
            && status.title == report.title
            && status.message == report.message
    }

    #[inline(always)]
    fn insert_report(&mut self, report: ProgramStatusReport) {
        let key = report.id.clone().unwrap_or_default();
        self.next_sequence = self.next_sequence.wrapping_add(1);
        if let Some((_, record)) = self.records.iter_mut().find(|(id, _)| id == &key) {
            record.report = report;
            record.sequence = self.next_sequence;
            return;
        }
        if self.records.len() >= MAX_RECORDS
            && let Some(oldest) = self
                .records
                .iter()
                .enumerate()
                .min_by_key(|(_, (_, record))| record.sequence)
                .map(|(index, _)| index)
        {
            self.records.remove(oldest);
        }
        self.records.push((
            key,
            StoredProgramStatus {
                report,
                sequence: self.next_sequence,
            },
        ));
    }

    fn clear(&mut self, id: Option<&str>) {
        let Some(id) = id else {
            self.records.clear();
            return;
        };
        let child_prefix = format!("{id}/");
        self.records
            .retain(|(key, _)| key != id && !key.starts_with(&child_prefix));
    }

    fn inherited_app(&self, id: &str) -> Option<&str> {
        if id.is_empty() {
            return None;
        }
        let mut current = id;
        loop {
            if let Some(app) = self
                .records
                .iter()
                .find(|(key, _)| key.as_str() == current)
                .and_then(|(_, record)| record.report.app.as_deref())
            {
                return Some(app);
            }
            if current.is_empty() {
                return None;
            }
            current = current.rsplit_once('/').map_or("", |(parent, _)| parent);
        }
    }

    fn public_status(&self, id: &str, record: &StoredProgramStatus) -> ProgramStatus {
        let report = &record.report;
        ProgramStatus {
            id: if id.is_empty() {
                None
            } else {
                Some(id.to_owned())
            },
            state: report.state,
            kind: report.kind,
            progress: report.progress,
            app: report
                .app
                .clone()
                .or_else(|| self.inherited_app(id).map(str::to_owned)),
            title: report.title.clone(),
            message: report.message.clone(),
        }
    }
}

fn status_priority(state: ProgramStatusState) -> u8 {
    match state {
        ProgramStatusState::Blocked => 5,
        ProgramStatusState::Error => 4,
        ProgramStatusState::Working => 3,
        ProgramStatusState::Done => 2,
        ProgramStatusState::Idle => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(body: &str) -> Option<ProgramStatusUpdate> {
        parse_terminal_status_osc(&[b"7501", body.as_bytes()]).and_then(|osc| match osc {
            ProgramStatusOsc::Update(update) => Some(update),
            ProgramStatusOsc::FeatureQuery => None,
        })
    }

    #[test]
    fn parses_blocked_status_reports() {
        let update =
            parse("state=blocked:kind=permission:app=terraform:progress=40:msg=QXBwbHk=").unwrap();
        let ProgramStatusUpdate::Report(report) = update else {
            panic!("unexpected update");
        };
        assert_eq!(report.state, ProgramStatusState::Blocked);
        assert_eq!(report.kind, Some(ProgramStatusKind::Permission));
        assert_eq!(report.progress, Some(40));
        assert_eq!(report.app.as_deref(), Some("terraform"));
        assert_eq!(report.message.as_deref(), Some("Apply"));
    }

    #[test]
    fn repeated_keys_use_the_last_value_and_unknown_keys_are_ignored() {
        let update = parse("state=idle:state=working:progress=7:unknown=value").unwrap();
        let ProgramStatusUpdate::Report(report) = update else {
            panic!("unexpected update");
        };
        assert_eq!(report.state, ProgramStatusState::Working);
        assert_eq!(report.progress, Some(7));
    }

    #[test]
    fn trims_ascii_whitespace_and_enforces_key_lengths() {
        assert!(matches!(
            parse(" state = working : progress = 7"),
            Some(ProgramStatusUpdate::Report(_))
        ));
        assert!(parse("abcdefghijklmnopq=value:state=working").is_none());
    }

    #[test]
    fn rejects_bad_state_id_base64_and_control_text() {
        assert!(parse("state=missing").is_none());
        assert!(parse("state=idle:id=bad//id").is_none());
        assert!(parse("state=idle:msg=a").is_none());
        assert!(parse("state=idle:msg=aGVsbG8K").is_none());
    }

    #[test]
    fn rejects_invalid_security_sensitive_pairs_instead_of_skipping_them() {
        assert!(parse("state=clear:id=build@east").is_none());
        assert!(parse("state=clear:msg=a").is_none());
        assert!(parse("state=working:msg=a:msg=QXBwbHk=").is_none());
        assert!(parse("state=working:app=abcdefghijklmnopqrstuvwxyzabcdefg").is_none());
    }

    #[test]
    fn malformed_optional_pairs_are_skipped() {
        for body in [
            "state=working:progress=50%",
            "state=blocked:kind=question%",
            "state=working:app=bad%",
            "state=missing:state=working",
        ] {
            assert!(
                matches!(parse(body), Some(ProgramStatusUpdate::Report(_))),
                "{body} should still update status"
            );
        }
    }

    #[test]
    fn active_status_prefers_blocked_then_recent() {
        let mut book = ProgramStatusBook::default();
        for (id, state) in [
            ("one", ProgramStatusState::Working),
            ("two", ProgramStatusState::Done),
            ("three", ProgramStatusState::Blocked),
        ] {
            book.apply(ProgramStatusUpdate::Report(ProgramStatusReport {
                id: Some(id.into()),
                state,
                kind: None,
                progress: None,
                app: None,
                title: None,
                message: None,
            }));
        }
        assert_eq!(book.active().unwrap().id.as_deref(), Some("three"));
    }

    #[test]
    fn shell_prompt_drops_transient_states_and_clear_removes_children() {
        let mut book = ProgramStatusBook::default();
        for (id, state) in [
            (None, ProgramStatusState::Working),
            (Some("build".into()), ProgramStatusState::Blocked),
            (Some("build/test".into()), ProgramStatusState::Done),
        ] {
            book.apply(ProgramStatusUpdate::Report(ProgramStatusReport {
                id,
                state,
                kind: None,
                progress: None,
                app: None,
                title: None,
                message: None,
            }));
        }
        book.apply(ProgramStatusUpdate::ShellPrompt);
        assert_eq!(book.active().unwrap().id.as_deref(), Some("build/test"));
        book.apply(ProgramStatusUpdate::Clear {
            id: Some("build".into()),
        });
        assert_eq!(book.active(), None);
    }

    #[test]
    fn repeated_identical_reports_do_not_count_as_active_status_changes() {
        let mut book = ProgramStatusBook::default();
        let report = || {
            ProgramStatusUpdate::Report(ProgramStatusReport {
                id: None,
                state: ProgramStatusState::Working,
                kind: None,
                progress: Some(40),
                app: None,
                title: None,
                message: None,
            })
        };
        assert!(book.apply(report()).0);
        assert!(!book.apply(report()).0);
    }

    #[test]
    fn child_records_inherit_the_nearest_application() {
        let mut book = ProgramStatusBook::default();
        for (id, app) in [
            (Some("build".into()), Some("cargo")),
            (Some("build/test".into()), None),
        ] {
            book.apply(ProgramStatusUpdate::Report(ProgramStatusReport {
                id,
                state: ProgramStatusState::Working,
                kind: None,
                progress: None,
                app: app.map(str::to_owned),
                title: None,
                message: None,
            }));
        }
        assert_eq!(book.active().unwrap().app.as_deref(), Some("cargo"));
    }
}
