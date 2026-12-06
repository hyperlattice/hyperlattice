use crate::model::ProgramStatusRecord;
use base64::Engine as _;
use std::collections::HashMap;

const MAX_REPORT_BYTES: usize = 4096;
const MAX_TEXT_BYTES: usize = 512;
const MAX_ID_BYTES: usize = 128;
pub(crate) const MAX_STATUS_RECORDS: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProgramStatusSignal {
    Query,
    Upsert(ProgramStatusRecord),
    Clear { id: String },
    ShellPrompt,
    Reset,
}

pub fn feature_reply() -> &'static [u8] {
    b"\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\"
}

pub fn parse_osc(params: &[&[u8]]) -> Option<ProgramStatusSignal> {
    match params {
        [b"7501", b"?"] => Some(ProgramStatusSignal::Query),
        [b"7501", body] => parse_report(body),
        [b"133", b"A"] => Some(ProgramStatusSignal::ShellPrompt),
        _ => None,
    }
}

fn parse_report(body: &[u8]) -> Option<ProgramStatusSignal> {
    if body.len() > MAX_REPORT_BYTES {
        return None;
    }
    let mut fields = HashMap::<String, String>::new();
    for pair in body.split(|byte| *byte == b':') {
        let Some(separator) = pair.iter().position(|byte| *byte == b'=') else {
            continue;
        };
        let key = trim_ascii(&pair[..separator]);
        let value = trim_ascii(&pair[separator + 1..]);
        if !key.iter().all(|byte| byte.is_ascii_lowercase())
            || key.is_empty()
            || !value.iter().all(|byte| {
                byte.is_ascii_alphanumeric()
                    || matches!(byte, b'_' | b'.' | b',' | b'+' | b'/' | b'=' | b'-')
            })
        {
            continue;
        }
        fields.insert(
            String::from_utf8_lossy(key).into_owned(),
            String::from_utf8_lossy(value).into_owned(),
        );
    }

    let state = fields.get("state")?.clone();
    if !matches!(
        state.as_str(),
        "idle" | "working" | "done" | "blocked" | "error" | "clear"
    ) {
        return None;
    }
    let id = fields.get("id").cloned().unwrap_or_default();
    if !valid_id(&id) {
        return None;
    }
    if state == "clear" {
        return Some(ProgramStatusSignal::Clear { id });
    }

    let title = match fields.get("title") {
        Some(value) => decode_text(value).ok().flatten(),
        None => None,
    };
    let msg = match fields.get("msg") {
        Some(value) => decode_text(value).ok().flatten(),
        None => None,
    };
    if fields.contains_key("title") && title.is_none() && !fields["title"].is_empty() {
        return None;
    }
    if fields.contains_key("msg") && msg.is_none() && !fields["msg"].is_empty() {
        return None;
    }

    let kind = if state == "blocked" {
        fields
            .get("kind")
            .filter(|kind| matches!(kind.as_str(), "permission" | "question" | "auth"))
            .cloned()
    } else {
        None
    };
    let progress = if matches!(state.as_str(), "working" | "blocked") {
        fields
            .get("progress")
            .and_then(|value| value.parse::<u8>().ok())
            .filter(|value| *value <= 100)
    } else {
        None
    };
    let app = fields
        .get("app")
        .filter(|value| valid_segment(value))
        .cloned();

    Some(ProgramStatusSignal::Upsert(ProgramStatusRecord {
        id,
        state,
        kind,
        progress,
        app,
        title,
        msg,
    }))
}

fn trim_ascii(mut bytes: &[u8]) -> &[u8] {
    while bytes.first().is_some_and(|byte| byte.is_ascii_whitespace()) {
        bytes = &bytes[1..];
    }
    while bytes.last().is_some_and(|byte| byte.is_ascii_whitespace()) {
        bytes = &bytes[..bytes.len() - 1];
    }
    bytes
}

fn decode_text(value: &str) -> Result<Option<String>, ()> {
    if value.is_empty() {
        return Ok(None);
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(value)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(value))
        .map_err(|_| ())?;
    if decoded.len() > MAX_TEXT_BYTES {
        return Err(());
    }
    let text = String::from_utf8(decoded).map_err(|_| ())?;
    if text.chars().any(char::is_control) {
        return Err(());
    }
    Ok(Some(text))
}

fn valid_segment(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'+' | b'-'))
}

fn valid_id(value: &str) -> bool {
    value.len() <= MAX_ID_BYTES && (value.is_empty() || value.split('/').all(valid_segment))
}

pub fn upsert_record(
    records: &mut HashMap<String, ProgramStatusRecord>,
    record: ProgramStatusRecord,
) -> bool {
    if records.get(&record.id) == Some(&record) {
        return false;
    }
    if !records.contains_key(&record.id) && records.len() >= MAX_STATUS_RECORDS {
        let eviction = records
            .iter()
            .filter(|(_, existing)| matches!(existing.state.as_str(), "idle" | "done" | "error"))
            .min_by_key(|(_, existing)| match existing.state.as_str() {
                "idle" => 0,
                "done" => 1,
                _ => 2,
            })
            .map(|(id, _)| id.clone());
        let Some(eviction) = eviction else {
            return false;
        };
        records.remove(&eviction);
    }
    records.insert(record.id.clone(), record);
    true
}

pub fn clear_records(
    records: &mut HashMap<String, ProgramStatusRecord>,
    id: &str,
) -> Vec<ProgramStatusRecord> {
    let prefix = if id.is_empty() {
        String::new()
    } else {
        format!("{id}/")
    };
    let keys: Vec<String> = records
        .keys()
        .filter(|key| {
            if id.is_empty() {
                true
            } else {
                key.as_str() == id || key.starts_with(&prefix)
            }
        })
        .cloned()
        .collect();
    keys.into_iter()
        .filter_map(|key| records.remove(&key))
        .collect()
}

pub fn drop_active_records(
    records: &mut HashMap<String, ProgramStatusRecord>,
) -> Vec<ProgramStatusRecord> {
    let keys: Vec<String> = records
        .iter()
        .filter(|(_, record)| matches!(record.state.as_str(), "working" | "blocked"))
        .map(|(key, _)| key.clone())
        .collect();
    keys.into_iter()
        .filter_map(|key| records.remove(&key))
        .collect()
}

pub fn sorted_records(records: &HashMap<String, ProgramStatusRecord>) -> Vec<ProgramStatusRecord> {
    let mut out: Vec<_> = records.values().cloned().collect();
    for record in &mut out {
        if record.app.is_none() {
            record.app = inherited_app(records, &record.id);
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

fn inherited_app(records: &HashMap<String, ProgramStatusRecord>, id: &str) -> Option<String> {
    let mut current = id.to_owned();
    loop {
        let Some((parent, _)) = current.rsplit_once('/') else {
            return records.get("").and_then(|record| record.app.clone());
        };
        current = parent.to_owned();
        if let Some(app) = records.get(&current).and_then(|record| record.app.clone()) {
            return Some(app);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: &str, state: &str) -> ProgramStatusRecord {
        ProgramStatusRecord {
            id: id.into(),
            state: state.into(),
            kind: None,
            progress: None,
            app: None,
            title: None,
            msg: None,
        }
    }

    #[test]
    fn parses_working_records() {
        let msg = base64::engine::general_purpose::STANDARD.encode("building tests");
        let report = format!("state=working:app=cargo:progress=42:msg={msg}");
        let Some(ProgramStatusSignal::Upsert(record)) = parse_report(report.as_bytes()) else {
            panic!("report did not parse");
        };
        assert_eq!(record.state, "working");
        assert_eq!(record.app.as_deref(), Some("cargo"));
        assert_eq!(record.progress, Some(42));
        assert_eq!(record.msg.as_deref(), Some("building tests"));
    }

    #[test]
    fn rejects_control_characters_in_text() {
        let msg = base64::engine::general_purpose::STANDARD.encode("bad\nmessage");
        let report = format!("state=done:msg={msg}");
        assert_eq!(parse_report(report.as_bytes()), None);
    }

    #[test]
    fn clear_removes_descendants() {
        let mut records = HashMap::new();
        for id in ["build", "build/test", "other"] {
            records.insert(
                id.into(),
                ProgramStatusRecord {
                    id: id.into(),
                    state: "working".into(),
                    kind: None,
                    progress: None,
                    app: None,
                    title: None,
                    msg: None,
                },
            );
        }
        assert_eq!(clear_records(&mut records, "build").len(), 2);
        assert!(records.contains_key("other"));
    }

    #[test]
    fn unchanged_upserts_do_not_emit_changes() {
        let mut records = HashMap::new();
        assert!(upsert_record(&mut records, record("build", "working")));
        assert!(!upsert_record(&mut records, record("build", "working")));
        assert!(upsert_record(&mut records, record("build", "done")));
    }

    #[test]
    fn record_cap_evicts_inactive_records_before_rejecting_new_work() {
        let mut records = HashMap::new();
        for index in 0..MAX_STATUS_RECORDS {
            let state = if index == 0 { "done" } else { "working" };
            assert!(upsert_record(
                &mut records,
                record(&format!("job{index}"), state)
            ));
        }
        assert!(upsert_record(&mut records, record("new", "blocked")));
        assert!(!records.contains_key("job0"));
        assert!(records.contains_key("new"));

        let mut active = HashMap::new();
        for index in 0..MAX_STATUS_RECORDS {
            assert!(upsert_record(
                &mut active,
                record(&format!("active{index}"), "working")
            ));
        }
        assert!(!upsert_record(&mut active, record("overflow", "working")));
        assert_eq!(active.len(), MAX_STATUS_RECORDS);
    }

    #[test]
    fn rejects_overlong_ids() {
        let long = "a".repeat(MAX_ID_BYTES + 1);
        let report = format!("state=working:id={long}");
        assert_eq!(parse_report(report.as_bytes()), None);
    }

    #[test]
    fn child_records_inherit_parent_app() {
        let mut records = HashMap::new();
        records.insert(
            "build".into(),
            ProgramStatusRecord {
                id: "build".into(),
                state: "working".into(),
                kind: None,
                progress: None,
                app: Some("cargo".into()),
                title: None,
                msg: None,
            },
        );
        records.insert(
            "build/test".into(),
            ProgramStatusRecord {
                id: "build/test".into(),
                state: "working".into(),
                kind: None,
                progress: None,
                app: None,
                title: None,
                msg: None,
            },
        );
        let sorted = sorted_records(&records);
        assert_eq!(sorted[1].app.as_deref(), Some("cargo"));
    }
}
