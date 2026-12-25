use crate::history::Stores;
use chrono::{DateTime, Utc};
use hl_core::{AccountId, TokenSpend};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, BufWriter, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::thread;

const RECENT_SECONDS: i64 = 5 * 3600;
const WEEK_SECONDS: i64 = 7 * 24 * 3600;
const READ_BUFFER: usize = 64 * 1024;
const MAX_LOG_LINE_BYTES: usize = 1024 * 1024;
const LEDGER_VERSION: u32 = 4;

fn allocate_weighted(amount: u64, weights: &[(i64, u64)]) -> Vec<(i64, u64)> {
    if amount == 0 {
        return Vec::new();
    }
    let total: u128 = weights.iter().map(|(_, weight)| u128::from(*weight)).sum();
    if total == 0 || u128::from(amount) > total {
        return Vec::new();
    }
    let mut shares = Vec::with_capacity(weights.len());
    let mut allocated = 0_u64;
    let mut fractions = Vec::with_capacity(weights.len());
    for &(at, weight) in weights {
        let exact = u128::from(amount) * u128::from(weight);
        let share = (exact / total) as u64;
        allocated += share;
        fractions.push(exact % total);
        shares.push((at, weight, share));
    }
    let remainder = amount - allocated;
    let mut order: Vec<usize> = (0..shares.len()).collect();
    order.sort_by(|left, right| fractions[*right].cmp(&fractions[*left]));
    for index in order.into_iter().take(remainder as usize) {
        shares[index].2 += 1;
    }
    shares
        .into_iter()
        .filter_map(|(at, _, share)| (share > 0).then_some((at, share)))
        .collect()
}

#[derive(serde::Deserialize)]
struct SpendLine {
    timestamp: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    payload: Option<CodexPayload>,
    message: Option<ClaudeMessage>,
}

#[derive(serde::Deserialize)]
struct CodexPayload {
    #[serde(rename = "type")]
    kind: Option<String>,
    info: Option<CodexInfo>,
}

#[derive(serde::Deserialize)]
struct CodexInfo {
    total_token_usage: Option<CodexTokens>,
}

#[derive(serde::Deserialize)]
struct CodexTokens {
    total_tokens: Option<u64>,
    reasoning_output_tokens: Option<u64>,
}

#[derive(serde::Deserialize)]
struct ClaudeMessage {
    id: Option<Value>,
    usage: Option<ClaudeUsage>,
}

#[derive(serde::Deserialize)]
struct ClaudeUsage {
    input_tokens: Option<Value>,
    output_tokens: Option<Value>,
    cache_creation_input_tokens: Option<Value>,
    cache_read_input_tokens: Option<Value>,
    output_tokens_details: Option<Value>,
}

#[derive(Clone, Copy)]
enum Format {
    Codex,
    Claude,
}

impl Format {
    fn marker(self) -> &'static str {
        match self {
            Format::Codex => "\"token_count\"",
            Format::Claude => "\"usage\"",
        }
    }
}

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
struct Tally {
    offset: u64,
    running_total: u64,
    #[serde(default)]
    running_reasoning_total: u64,
    #[serde(default)]
    reasoning_gap: Vec<(i64, u64)>,
    last_message: Option<(String, u64, u64)>,
    spent: Vec<(i64, u64)>,
    #[serde(default)]
    reasoning_spent: Vec<(i64, u64)>,
}

impl Tally {
    fn push_reasoning(&mut self, at: i64, tokens: u64) {
        if tokens == 0 {
            return;
        }
        if let Some((last_at, last_tokens)) = self.reasoning_spent.last_mut()
            && *last_at == at
        {
            *last_tokens += tokens;
        } else {
            self.reasoning_spent.push((at, tokens));
        }
    }

    fn push_reasoning_gap(&mut self, at: i64, tokens: u64) {
        if tokens == 0 {
            return;
        }
        if let Some((last_at, last_tokens)) = self.reasoning_gap.last_mut()
            && *last_at == at
        {
            *last_tokens = last_tokens.saturating_add(tokens);
        } else {
            self.reasoning_gap.push((at, tokens));
        }
    }

    fn read(&mut self, path: &Path, listed: Option<u64>, format: Format) -> bool {
        if listed == Some(self.offset) {
            return false;
        }
        let Ok(mut file) = std::fs::File::open(path) else {
            return false;
        };
        let len = file.metadata().map_or(0, |meta| meta.len());
        if len < self.offset {
            *self = Tally::default();
        }
        if len == self.offset || file.seek(SeekFrom::Start(self.offset)).is_err() {
            return false;
        }
        let mut reader = BufReader::with_capacity(READ_BUFFER, file.take(len - self.offset));
        let start = self.offset;
        let marker = format.marker();
        let mut line = Vec::new();
        while let Ok((count, true)) = read_capped_line(&mut reader, &mut line) {
            self.offset += count as u64;
            if line.len() <= MAX_LOG_LINE_BYTES
                && memchr::memmem::find(&line, marker.as_bytes()).is_some()
                && let Ok(text) = std::str::from_utf8(&line)
            {
                self.record(text, format);
            }
        }
        self.offset != start
    }

    fn record(&mut self, line: &str, format: Format) {
        let Ok(entry) = serde_json::from_str::<SpendLine>(line) else {
            return;
        };
        let Some(at) = entry
            .timestamp
            .as_deref()
            .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
            .map(|time| time.timestamp())
        else {
            return;
        };
        let tokens = match format {
            Format::Codex => {
                let Some(payload) = entry.payload else {
                    return;
                };
                if payload.kind.as_deref() != Some("token_count") {
                    return;
                }
                let Some(usage) = payload.info.and_then(|info| info.total_token_usage) else {
                    return;
                };
                let Some(total) = usage.total_tokens else {
                    return;
                };
                let reset = total < self.running_total;
                let spent = if reset {
                    total
                } else {
                    total - self.running_total
                };
                self.running_total = total;
                if reset {
                    self.running_reasoning_total = 0;
                    self.reasoning_gap.clear();
                }
                if let Some(reasoning_total) = usage.reasoning_output_tokens {
                    let reasoning = if reasoning_total < self.running_reasoning_total {
                        reasoning_total
                    } else {
                        reasoning_total - self.running_reasoning_total
                    };
                    self.running_reasoning_total = reasoning_total;
                    let mut weights = std::mem::take(&mut self.reasoning_gap);
                    weights.push((at, spent));
                    let gap_total = weights
                        .iter()
                        .fold(0_u64, |total, (_, weight)| total.saturating_add(*weight));
                    for (at, tokens) in allocate_weighted(reasoning.min(gap_total), &weights) {
                        self.push_reasoning(at, tokens);
                    }
                } else if spent > 0 {
                    self.push_reasoning_gap(at, spent);
                }
                spent
            }
            Format::Claude => {
                if entry.kind.as_deref() != Some("assistant") {
                    return;
                }
                let Some(message) = entry.message else {
                    return;
                };
                let Some(usage) = message.usage else {
                    return;
                };
                let tokens: u64 = [
                    &usage.input_tokens,
                    &usage.output_tokens,
                    &usage.cache_creation_input_tokens,
                    &usage.cache_read_input_tokens,
                ]
                .iter()
                .filter_map(|value| value.as_ref().and_then(Value::as_u64))
                .sum();
                let output = usage
                    .output_tokens
                    .as_ref()
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let reasoning = usage
                    .output_tokens_details
                    .as_ref()
                    .and_then(|details| details.get("thinking_tokens"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
                    .min(output);
                let id = message
                    .id
                    .as_ref()
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let (tokens, reasoning) = match &mut self.last_message {
                    Some((last, counted, counted_reasoning)) if !id.is_empty() && last == &id => {
                        let extra = tokens.saturating_sub(*counted);
                        let extra_reasoning = reasoning.saturating_sub(*counted_reasoning);
                        *counted = (*counted).max(tokens);
                        *counted_reasoning = (*counted_reasoning).max(reasoning);
                        (extra, extra_reasoning)
                    }
                    last => {
                        *last = Some((id, tokens, reasoning));
                        (tokens, reasoning)
                    }
                };
                self.push_reasoning(at, reasoning);
                tokens
            }
        };
        if tokens > 0 {
            self.spent.push((at, tokens));
        }
    }
}

fn read_capped_line(
    reader: &mut impl BufRead,
    line: &mut Vec<u8>,
) -> std::io::Result<(usize, bool)> {
    line.clear();
    let mut consumed = 0;
    loop {
        let buffer = reader.fill_buf()?;
        if buffer.is_empty() {
            return Ok((consumed, false));
        }
        let newline = memchr::memchr(b'\n', buffer);
        let count = newline.map_or(buffer.len(), |index| index + 1);
        let room = (MAX_LOG_LINE_BYTES + 1).saturating_sub(line.len());
        line.extend_from_slice(&buffer[..count.min(room)]);
        consumed += count;
        reader.consume(count);
        if newline.is_some() {
            return Ok((consumed, true));
        }
    }
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Ledger {
    files: HashMap<PathBuf, Tally>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SavedLedger {
    version: u32,
    files: HashMap<PathBuf, Tally>,
}

#[derive(serde::Serialize)]
struct SavedLedgerRef<'a> {
    version: u32,
    files: &'a HashMap<PathBuf, Tally>,
}

impl Ledger {
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str::<SavedLedger>(&text).ok())
            .filter(|saved| saved.version == LEDGER_VERSION)
            .map(|saved| Self { files: saved.files })
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) {
        let Some(parent) = path.parent() else {
            return;
        };
        if std::fs::create_dir_all(parent).is_err() {
            return;
        }
        let saved = SavedLedgerRef {
            version: LEDGER_VERSION,
            files: &self.files,
        };
        let Ok(mut temporary) = tempfile::NamedTempFile::new_in(parent) else {
            return;
        };
        let mut writer = BufWriter::new(&mut temporary);
        if serde_json::to_writer(&mut writer, &saved).is_ok()
            && std::io::Write::flush(&mut writer).is_ok()
        {
            drop(writer);
            let _ = temporary.persist(path);
        }
    }

    pub fn tally(
        &mut self,
        stores: &Stores,
        now: DateTime<Utc>,
    ) -> (Vec<(AccountId, TokenSpend)>, bool) {
        self.tally_scoped(stores, now, true)
    }

    pub fn tally_scoped(
        &mut self,
        stores: &Stores,
        now: DateTime<Utc>,
        prune_unvisited: bool,
    ) -> (Vec<(AccountId, TokenSpend)>, bool) {
        let now = now.timestamp();
        let since = now - WEEK_SECONDS;
        let codex = stores
            .codex
            .iter()
            .map(|(account, home)| (account.id, home.join("sessions"), Format::Codex));
        let claude = stores
            .claude
            .iter()
            .map(|(account, home)| (account.id, home.join("projects"), Format::Claude));
        let mut out = Vec::new();
        let mut visited = HashSet::new();
        let mut scan_roots = Vec::new();
        let mut any_changed = false;
        for (account, root, format) in codex.chain(claude) {
            scan_roots.push(root.clone());
            let mut files = Vec::new();
            collect(&root, 0, since, &mut files);
            let mut work = Vec::new();
            for (path, listed) in files {
                visited.insert(path.clone());
                let tally = self.files.remove(&path).unwrap_or_default();
                work.push((path, listed, tally, false));
            }
            parallel_each(&mut work, |(path, listed, tally, changed)| {
                *changed = tally.read(path, *listed, format);
            });
            let mut changed = false;
            let mut spend = TokenSpend::default();
            for (path, _, tally, read) in work {
                changed |= read;
                let mut tally = tally;
                tally.spent.retain(|(at, _)| *at >= since);
                tally.reasoning_spent.retain(|(at, _)| *at >= since);
                let mut expired_gap = 0_u64;
                tally.reasoning_gap.retain(|(at, tokens)| {
                    if *at < since {
                        expired_gap = expired_gap.saturating_add(*tokens);
                        false
                    } else {
                        true
                    }
                });
                if expired_gap > 0 {
                    tally.reasoning_gap.insert(0, (since - 1, expired_gap));
                }
                for &(at, tokens) in &tally.spent {
                    spend.week += tokens;
                    if now - at <= RECENT_SECONDS {
                        spend.five_hours += tokens;
                    }
                }
                for &(at, tokens) in &tally.reasoning_spent {
                    spend.reasoning_week += tokens;
                    if now - at <= RECENT_SECONDS {
                        spend.reasoning_five_hours += tokens;
                    }
                }
                self.files.insert(path, tally);
            }
            any_changed |= changed;
            out.push((account, spend));
        }
        if prune_unvisited {
            self.files.retain(|path, _| visited.contains(path));
        } else {
            self.files.retain(|path, _| {
                visited.contains(path) || !scan_roots.iter().any(|root| path.starts_with(root))
            });
        }
        (out, any_changed)
    }
}

fn parallel_each<T>(items: &mut [T], apply: impl Fn(&mut T) + Sync)
where
    T: Send,
{
    if items.len() < 8 {
        items.iter_mut().for_each(apply);
        return;
    }
    let threads = std::thread::available_parallelism()
        .map_or(1, |count| count.get())
        .min(8)
        .min(items.len());
    if threads == 1 {
        items.iter_mut().for_each(apply);
        return;
    }
    let chunk_size = items.len().div_ceil(threads);
    thread::scope(|scope| {
        let jobs: Vec<_> = items
            .chunks_mut(chunk_size)
            .map(|chunk| {
                let apply = &apply;
                scope.spawn(move || chunk.iter_mut().for_each(apply))
            })
            .collect();
        for job in jobs {
            job.join().unwrap();
        }
    });
}

fn collect(dir: &Path, depth: usize, since: i64, files: &mut Vec<(PathBuf, Option<u64>)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            if depth < 5 {
                collect(&path, depth + 1, since, files);
            }
        } else if path.extension().is_some_and(|ext| ext == "jsonl")
            && meta
                .modified()
                .is_ok_and(|time| DateTime::<Utc>::from(time).timestamp() >= since)
        {
            files.push((path, (!meta.is_symlink()).then_some(meta.len())));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::AccountRef;
    use chrono::Duration;
    use hl_core::{AccountSlot, ProviderId};
    use std::io::Write;

    fn account(slot: AccountSlot) -> AccountRef {
        AccountRef {
            id: slot.id(),
            provider: slot.provider(),
            slug: slot.slug().into(),
        }
    }

    fn codex_line(at: DateTime<Utc>, total: u64) -> String {
        format!(
            "{{\"timestamp\":\"{}\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"total_token_usage\":{{\"total_tokens\":{total}}}}}}}}}\n",
            at.to_rfc3339()
        )
    }

    fn claude_line(at: DateTime<Utc>, id: &str, input: u64, output: u64) -> String {
        format!(
            "{{\"type\":\"assistant\",\"timestamp\":\"{}\",\"message\":{{\"id\":\"{id}\",\"usage\":{{\"input_tokens\":{input},\"cache_read_input_tokens\":1000,\"output_tokens\":{output}}}}}}}\n",
            at.to_rfc3339()
        )
    }

    #[test]
    fn weighted_allocation_uses_largest_remainders() {
        assert_eq!(
            allocate_weighted(2, &[(1, 1), (2, 2), (3, 2)]),
            vec![(2, 1), (3, 1)]
        );
        assert_eq!(
            allocate_weighted(5, &[(1, 1), (2, 2), (3, 2)]),
            vec![(1, 1), (2, 2), (3, 2)]
        );
    }

    #[test]
    fn codex_reasoning_gaps_coalesce_and_prune_with_the_week() {
        let now = Utc::now();
        let mut tally = Tally::default();
        for total in [100, 200] {
            let line = format!(
                "{{\"timestamp\":\"{}\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"total_token_usage\":{{\"total_tokens\":{total}}}}}}}}}\n",
                now.to_rfc3339()
            );
            tally.record(&line, Format::Codex);
        }
        assert_eq!(tally.reasoning_gap, vec![(now.timestamp(), 200)]);

        let home = tempfile::tempdir().unwrap();
        let codex_home = home.path().join("codex");
        let day = codex_home.join("sessions/2026/01/01");
        std::fs::create_dir_all(&day).unwrap();
        let rollout = day.join("rollout-a.jsonl");
        std::fs::write(&rollout, codex_line(now - Duration::days(8), 1_000)).unwrap();
        let stores = Stores {
            codex: vec![(account(AccountSlot::CodexMain), codex_home)],
            claude: Vec::new(),
            devin: None,
            cursor: None,
            pi: None,
        };
        let mut ledger = Ledger::default();
        ledger.tally(&stores, now);
        assert_eq!(
            ledger.files[&rollout].reasoning_gap,
            vec![(now.timestamp() - WEEK_SECONDS - 1, 1_000)],
            "expired reasoning gaps should collapse into one bounded weight"
        );
    }

    #[test]
    fn pruning_reasoning_gaps_preserves_incremental_scan_distribution() {
        let home = tempfile::tempdir().unwrap();
        let now = Utc::now();
        let old = now - Duration::days(8);
        let codex_home = home.path().join("codex");
        let day = codex_home.join("sessions/2026/01/01");
        std::fs::create_dir_all(&day).unwrap();
        let rollout = day.join("rollout-a.jsonl");
        std::fs::write(&rollout, codex_line(old, 100_000)).unwrap();
        let stores = Stores {
            codex: vec![(account(AccountSlot::CodexMain), codex_home)],
            claude: Vec::new(),
            devin: None,
            cursor: None,
            pi: None,
        };

        let mut incremental = Ledger::default();
        incremental.tally(&stores, now);
        let reasoning_line = format!(
            "{{\"timestamp\":\"{}\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"total_token_usage\":{{\"total_tokens\":200000,\"reasoning_output_tokens\":100000}}}}}}}}\n",
            now.to_rfc3339()
        );
        std::fs::OpenOptions::new()
            .append(true)
            .open(&rollout)
            .unwrap()
            .write_all(reasoning_line.as_bytes())
            .unwrap();
        incremental.tally(&stores, now);

        let mut fresh = Ledger::default();
        fresh.tally(&stores, now);
        assert_eq!(
            incremental.files[&rollout].reasoning_spent,
            fresh.files[&rollout].reasoning_spent
        );
        assert_eq!(
            incremental.files[&rollout].reasoning_spent,
            vec![(now.timestamp(), 50_000)]
        );
    }

    #[test]
    fn sums_codex_and_claude_tokens_by_window_and_reads_only_what_was_appended() {
        let home = tempfile::tempdir().unwrap();
        let now = Utc::now();
        let codex_home = home.path().join("codex");
        let day = codex_home
            .join("sessions")
            .join("2026")
            .join("11")
            .join("30");
        std::fs::create_dir_all(&day).unwrap();
        let rollout = day.join("rollout-a.jsonl");
        std::fs::write(
            &rollout,
            [
                "{\"timestamp\":\"x\",\"type\":\"session_meta\",\"payload\":{}}\n".to_owned(),
                codex_line(now - Duration::days(8), 9_000),
                codex_line(now - Duration::days(2), 10_000),
                codex_line(now - Duration::hours(1), 10_500),
                codex_line(now - Duration::hours(1), 10_500),
            ]
            .concat(),
        )
        .unwrap();
        let claude_home = home.path().join("claude");
        let project = claude_home.join("projects").join("C--code");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(
            project.join("chat.jsonl"),
            [
                "{\"type\":\"user\",\"message\":{\"content\":\"usage\"}}\n".to_owned(),
                claude_line(now - Duration::days(1), "msg_1", 10, 5),
                claude_line(now - Duration::days(1), "msg_1", 10, 40),
                claude_line(now - Duration::minutes(5), "msg_2", 20, 30),
            ]
            .concat(),
        )
        .unwrap();
        let stores = Stores {
            codex: vec![(account(AccountSlot::CodexMain), codex_home)],
            claude: vec![(account(AccountSlot::ClaudeMain), claude_home)],
            devin: None,
            cursor: None,
            pi: None,
        };
        assert_eq!(AccountSlot::ClaudeMain.provider(), ProviderId::Claude);
        let mut ledger = Ledger::default();
        let spend: HashMap<_, _> = ledger.tally(&stores, now).0.into_iter().collect();
        assert_eq!(
            spend[&AccountSlot::CodexMain.id()],
            TokenSpend {
                five_hours: 500,
                week: 1_500,
                reasoning_five_hours: 0,
                reasoning_week: 0,
            }
        );
        assert_eq!(
            spend[&AccountSlot::ClaudeMain.id()],
            TokenSpend {
                five_hours: 1_050,
                week: 1_050 + 1_050,
                reasoning_five_hours: 0,
                reasoning_week: 0,
            }
        );

        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&rollout)
            .unwrap();
        file.write_all(codex_line(now, 10_800).as_bytes()).unwrap();
        file.write_all(b"{\"timestamp\":\"partial").unwrap();
        drop(file);
        let spend: HashMap<_, _> = ledger.tally(&stores, now).0.into_iter().collect();
        assert_eq!(
            spend[&AccountSlot::CodexMain.id()],
            TokenSpend {
                five_hours: 800,
                week: 1_800,
                reasoning_five_hours: 0,
                reasoning_week: 0,
            }
        );
    }

    #[test]
    fn malformed_claude_usage_fields_do_not_drop_valid_tokens() {
        let now = Utc::now();
        let mut tally = Tally::default();
        let line = format!(
            "{{\"type\":\"assistant\",\"timestamp\":\"{}\",\"message\":{{\"id\":123,\"usage\":{{\"input_tokens\":10,\"cache_read_input_tokens\":\"bad\",\"output_tokens\":5,\"output_tokens_details\":\"bad\"}}}}}}\n",
            now.to_rfc3339()
        );
        tally.record(&line, Format::Claude);
        assert_eq!(tally.spent, vec![(now.timestamp(), 15)]);
    }

    #[test]
    fn codex_reasoning_resets_and_is_clamped_to_spent_tokens() {
        let now = Utc::now();
        let mut tally = Tally::default();
        let lines = [
            format!(
                "{{\"timestamp\":\"{}\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"total_token_usage\":{{\"total_tokens\":1000,\"reasoning_output_tokens\":120}}}}}}}}\n",
                now.to_rfc3339()
            ),
            format!(
                "{{\"timestamp\":\"{}\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"total_token_usage\":{{\"total_tokens\":10}}}}}}}}\n",
                now.to_rfc3339()
            ),
            format!(
                "{{\"timestamp\":\"{}\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"total_token_usage\":{{\"total_tokens\":200,\"reasoning_output_tokens\":130}}}}}}}}\n",
                now.to_rfc3339()
            ),
            format!(
                "{{\"timestamp\":\"{}\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"total_token_usage\":{{\"total_tokens\":300,\"reasoning_output_tokens\":400}}}}}}}}\n",
                now.to_rfc3339()
            ),
        ];
        for line in &lines {
            tally.record(line, Format::Codex);
        }
        assert_eq!(
            tally.spent,
            vec![
                (now.timestamp(), 1_000),
                (now.timestamp(), 10),
                (now.timestamp(), 190),
                (now.timestamp(), 100),
            ]
        );
        assert_eq!(tally.reasoning_spent, vec![(now.timestamp(), 350)]);
    }

    #[test]
    fn codex_reasoning_spans_missing_samples() {
        let now = Utc::now();
        let mut tally = Tally::default();
        let lines = [
            format!(
                "{{\"timestamp\":\"{}\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"total_token_usage\":{{\"total_tokens\":100,\"reasoning_output_tokens\":50}}}}}}}}\n",
                now.to_rfc3339()
            ),
            format!(
                "{{\"timestamp\":\"{}\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"total_token_usage\":{{\"total_tokens\":200}}}}}}}}\n",
                now.to_rfc3339()
            ),
            format!(
                "{{\"timestamp\":\"{}\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"total_token_usage\":{{\"total_tokens\":300,\"reasoning_output_tokens\":180}}}}}}}}\n",
                now.to_rfc3339()
            ),
        ];
        for line in &lines {
            tally.record(line, Format::Codex);
        }
        assert_eq!(tally.reasoning_spent, vec![(now.timestamp(), 180)]);
    }

    #[test]
    fn codex_reasoning_is_distributed_across_missing_samples() {
        let now = Utc::now();
        let old = now - Duration::hours(10);
        let mut tally = Tally::default();
        let lines = [
            format!(
                "{{\"timestamp\":\"{}\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"total_token_usage\":{{\"total_tokens\":10,\"reasoning_output_tokens\":0}}}}}}}}\n",
                (now - Duration::hours(11)).to_rfc3339()
            ),
            format!(
                "{{\"timestamp\":\"{}\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"total_token_usage\":{{\"total_tokens\":100}}}}}}}}\n",
                old.to_rfc3339()
            ),
            format!(
                "{{\"timestamp\":\"{}\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"total_token_usage\":{{\"total_tokens\":110,\"reasoning_output_tokens\":100}}}}}}}}\n",
                now.to_rfc3339()
            ),
        ];
        for line in &lines {
            tally.record(line, Format::Codex);
        }
        assert_eq!(
            tally.reasoning_spent,
            vec![(old.timestamp(), 90), (now.timestamp(), 10)]
        );
    }

    #[test]
    fn codex_reasoning_resets_with_the_total_token_counter() {
        let now = Utc::now();
        let mut tally = Tally::default();
        let lines = [
            format!(
                "{{\"timestamp\":\"{}\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"total_token_usage\":{{\"total_tokens\":1000,\"reasoning_output_tokens\":120}}}}}}}}\n",
                now.to_rfc3339()
            ),
            format!(
                "{{\"timestamp\":\"{}\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"total_token_usage\":{{\"total_tokens\":500,\"reasoning_output_tokens\":200}}}}}}}}\n",
                now.to_rfc3339()
            ),
        ];
        for line in &lines {
            tally.record(line, Format::Codex);
        }
        assert_eq!(tally.reasoning_spent, vec![(now.timestamp(), 320)]);
    }

    #[test]
    fn spend_tracks_reasoning_tokens_by_window() {
        let home = tempfile::tempdir().unwrap();
        let now = Utc::now();
        let codex_home = home.path().join("codex");
        let day = codex_home.join("sessions/2026/01/01");
        std::fs::create_dir_all(&day).unwrap();
        std::fs::write(
            day.join("rollout-a.jsonl"),
            format!(
                "{{\"timestamp\":\"{}\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"total_token_usage\":{{\"total_tokens\":1000,\"reasoning_output_tokens\":120}}}}}}}}\n",
                now.to_rfc3339()
            ),
        )
        .unwrap();
        let claude_home = home.path().join("claude");
        let project = claude_home.join("projects").join("C--code");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(
            project.join("chat.jsonl"),
            format!(
                "{{\"type\":\"assistant\",\"timestamp\":\"{}\",\"message\":{{\"id\":\"msg_1\",\"usage\":{{\"input_tokens\":10,\"output_tokens\":30,\"output_tokens_details\":{{\"thinking_tokens\":12}}}}}}}}\n",
                now.to_rfc3339()
            ),
        )
        .unwrap();
        let stores = Stores {
            codex: vec![(account(AccountSlot::CodexMain), codex_home)],
            claude: vec![(account(AccountSlot::ClaudeMain), claude_home)],
            devin: None,
            cursor: None,
            pi: None,
        };
        let mut ledger = Ledger::default();
        let spend: HashMap<_, _> = ledger.tally(&stores, now).0.into_iter().collect();
        assert_eq!(spend[&AccountSlot::CodexMain.id()].reasoning_week, 120);
        assert_eq!(
            spend[&AccountSlot::CodexMain.id()].reasoning_five_hours,
            120
        );
        assert_eq!(spend[&AccountSlot::ClaudeMain.id()].reasoning_week, 12);
        assert_eq!(
            spend[&AccountSlot::ClaudeMain.id()].reasoning_five_hours,
            12
        );
    }

    #[test]
    fn ledgers_restore_offsets_and_token_state() {
        let home = tempfile::tempdir().unwrap();
        let codex_home = home.path().join("codex");
        let day = codex_home.join("sessions/2026/01/01");
        std::fs::create_dir_all(&day).unwrap();
        let now = Utc::now();
        std::fs::write(day.join("rollout-a.jsonl"), codex_line(now, 1_000)).unwrap();
        let stores = Stores {
            codex: vec![(account(AccountSlot::CodexMain), codex_home)],
            claude: Vec::new(),
            devin: None,
            cursor: None,
            pi: None,
        };
        let cache = home.path().join("token-spend.json");
        let mut ledger = Ledger::default();
        let (first, changed) = ledger.tally(&stores, now);
        assert!(changed);
        ledger.save(&cache);

        let mut restored = Ledger::load(&cache);
        let (second, changed) = restored.tally(&stores, now);
        assert!(!changed);
        assert_eq!(second, first);

        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(day.join("rollout-a.jsonl"))
            .unwrap();
        file.write_all(codex_line(now, 1_500).as_bytes()).unwrap();
        drop(file);
        let (_, changed) = restored.tally(&stores, now);
        assert!(changed);
        let spend: HashMap<_, _> = restored.tally(&stores, now).0.into_iter().collect();
        assert_eq!(spend[&AccountSlot::CodexMain.id()].week, 1_500);
    }

    #[test]
    fn ledgers_drop_logs_outside_the_usage_window() {
        let home = tempfile::tempdir().unwrap();
        let codex_home = home.path().join("codex");
        let day = codex_home.join("sessions/2026/01/01");
        std::fs::create_dir_all(&day).unwrap();
        let now = Utc::now();
        std::fs::write(day.join("rollout-a.jsonl"), codex_line(now, 1_000)).unwrap();
        let stores = Stores {
            codex: vec![(account(AccountSlot::CodexMain), codex_home.clone())],
            claude: Vec::new(),
            devin: None,
            cursor: None,
            pi: None,
        };
        let mut ledger = Ledger::default();
        let stale = codex_home.join("sessions/2025/01/01/rollout-old.jsonl");
        ledger.files.insert(stale.clone(), Tally::default());
        ledger.tally(&stores, now);
        assert!(!ledger.files.contains_key(&stale));
    }

    #[test]
    fn scoped_tallies_preserve_cache_entries_outside_their_roots() {
        let home = tempfile::tempdir().unwrap();
        let codex_home = home.path().join("codex");
        let day = codex_home.join("sessions/2026/01/01");
        std::fs::create_dir_all(&day).unwrap();
        let now = Utc::now();
        std::fs::write(day.join("rollout-a.jsonl"), codex_line(now, 1_000)).unwrap();
        let stores = Stores {
            codex: vec![(account(AccountSlot::CodexMain), codex_home.clone())],
            claude: Vec::new(),
            devin: None,
            cursor: None,
            pi: None,
        };
        let mut ledger = Ledger::default();
        let outside = home
            .path()
            .join("other/sessions/2026/01/01/rollout-b.jsonl");
        let stale_in_scope = day.join("rollout-stale.jsonl");
        ledger.files.insert(outside.clone(), Tally::default());
        ledger
            .files
            .insert(stale_in_scope.clone(), Tally::default());
        ledger.tally_scoped(&stores, now, false);
        assert!(ledger.files.contains_key(&outside));
        assert!(!ledger.files.contains_key(&stale_in_scope));
    }

    #[test]
    fn oversized_log_lines_are_skipped_without_buffering_the_rest() {
        let mut data = vec![b'x'; MAX_LOG_LINE_BYTES + 32];
        data.extend_from_slice(b"\n");
        let mut line = Vec::new();
        let mut reader = BufReader::new(data.as_slice());
        let (count, complete) = read_capped_line(&mut reader, &mut line).unwrap();
        assert_eq!(count, MAX_LOG_LINE_BYTES + 33);
        assert!(complete);
        assert_eq!(line.len(), MAX_LOG_LINE_BYTES + 1);

        let mut data = vec![b'x'; MAX_LOG_LINE_BYTES + 32];
        data.extend_from_slice(b"\n");
        data.extend(codex_line(Utc::now(), 500).into_bytes());
        let len = data.len() as u64;
        let path = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(path.path(), data).unwrap();
        let mut tally = Tally::default();
        assert!(tally.read(path.path(), None, Format::Codex));
        assert_eq!(tally.spent.len(), 1);
        assert_eq!(tally.offset, len);
    }

    #[test]
    fn parallel_file_scans_count_every_file_once() {
        let home = tempfile::tempdir().unwrap();
        let codex_home = home.path().join("codex");
        let day = codex_home.join("sessions/2026/01/01");
        std::fs::create_dir_all(&day).unwrap();
        let now = Utc::now();
        for file in 0..12 {
            std::fs::write(
                day.join(format!("rollout-{file}.jsonl")),
                codex_line(now, 100 + file),
            )
            .unwrap();
        }
        let stores = Stores {
            codex: vec![(account(AccountSlot::CodexMain), codex_home)],
            claude: Vec::new(),
            devin: None,
            cursor: None,
            pi: None,
        };
        let mut ledger = Ledger::default();
        let spend: HashMap<_, _> = ledger.tally(&stores, now).0.into_iter().collect();
        assert_eq!(spend[&AccountSlot::CodexMain.id()].week, 12 * 100 + 66);
        assert_eq!(ledger.files.len(), 12);
    }
}

#[cfg(test)]
#[path = "spend_properties.rs"]
mod properties;
