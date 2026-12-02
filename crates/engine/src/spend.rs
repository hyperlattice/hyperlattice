use crate::history::Stores;
use chrono::{DateTime, Utc};
use hl_core::{AccountId, TokenSpend};
use serde_json::Value;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::thread;

const RECENT_SECONDS: i64 = 5 * 3600;
const WEEK_SECONDS: i64 = 7 * 24 * 3600;
const READ_BUFFER: usize = 64 * 1024;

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

#[derive(Default)]
struct Tally {
    offset: u64,
    running_total: u64,
    last_message: Option<(String, u64)>,
    spent: Vec<(i64, u64)>,
}

impl Tally {
    fn read(&mut self, path: &Path, listed: Option<u64>, format: Format) {
        if listed == Some(self.offset) {
            return;
        }
        let Ok(mut file) = std::fs::File::open(path) else {
            return;
        };
        let len = file.metadata().map_or(0, |meta| meta.len());
        if len < self.offset {
            *self = Tally::default();
        }
        if len == self.offset || file.seek(SeekFrom::Start(self.offset)).is_err() {
            return;
        }
        let mut reader = BufReader::with_capacity(READ_BUFFER, file.take(len - self.offset));
        let marker = format.marker();
        let mut line = Vec::new();
        loop {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(count) if count > 0 && line.ends_with(b"\n") => {
                    self.offset += count as u64;
                    if let Ok(text) = std::str::from_utf8(&line)
                        && text.contains(marker)
                    {
                        self.record(text, format);
                    }
                }
                _ => break,
            }
        }
    }

    fn record(&mut self, line: &str, format: Format) {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let Some(at) = entry["timestamp"]
            .as_str()
            .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
            .map(|time| time.timestamp())
        else {
            return;
        };
        let tokens = match format {
            Format::Codex => {
                let payload = &entry["payload"];
                if payload["type"] != "token_count" {
                    return;
                }
                let Some(total) = payload["info"]["total_token_usage"]["total_tokens"].as_u64()
                else {
                    return;
                };
                let spent = if total >= self.running_total {
                    total - self.running_total
                } else {
                    total
                };
                self.running_total = total;
                spent
            }
            Format::Claude => {
                if entry["type"] != "assistant" {
                    return;
                }
                let message = &entry["message"];
                let usage = &message["usage"];
                let tokens: u64 = [
                    "input_tokens",
                    "output_tokens",
                    "cache_creation_input_tokens",
                    "cache_read_input_tokens",
                ]
                .iter()
                .filter_map(|key| usage[*key].as_u64())
                .sum();
                let id = message["id"].as_str().unwrap_or_default();
                match &mut self.last_message {
                    Some((last, counted)) if !id.is_empty() && last == id => {
                        let extra = tokens.saturating_sub(*counted);
                        *counted = (*counted).max(tokens);
                        extra
                    }
                    last => {
                        *last = Some((id.to_owned(), tokens));
                        tokens
                    }
                }
            }
        };
        if tokens > 0 {
            self.spent.push((at, tokens));
        }
    }
}

#[derive(Default)]
pub struct Ledger {
    files: HashMap<PathBuf, Tally>,
}

impl Ledger {
    pub fn tally(&mut self, stores: &Stores, now: DateTime<Utc>) -> Vec<(AccountId, TokenSpend)> {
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
        for (account, root, format) in codex.chain(claude) {
            let mut files = Vec::new();
            collect(&root, 0, since, &mut files);
            let mut work = Vec::new();
            for (path, listed) in files {
                let tally = self.files.remove(&path).unwrap_or_default();
                work.push((path, listed, tally));
            }
            parallel_each(&mut work, |(path, listed, tally)| {
                tally.read(path, *listed, format);
            });
            let mut spend = TokenSpend::default();
            for (path, _, tally) in work {
                let mut tally = tally;
                tally.spent.retain(|(at, _)| *at >= since);
                for &(at, tokens) in &tally.spent {
                    spend.week += tokens;
                    if now - at <= RECENT_SECONDS {
                        spend.five_hours += tokens;
                    }
                }
                self.files.insert(path, tally);
            }
            out.push((account, spend));
        }
        out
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
        };
        assert_eq!(AccountSlot::ClaudeMain.provider(), ProviderId::Claude);
        let mut ledger = Ledger::default();
        let spend: HashMap<_, _> = ledger.tally(&stores, now).into_iter().collect();
        assert_eq!(
            spend[&AccountSlot::CodexMain.id()],
            TokenSpend {
                five_hours: 500,
                week: 1_500
            }
        );
        assert_eq!(
            spend[&AccountSlot::ClaudeMain.id()],
            TokenSpend {
                five_hours: 1_050,
                week: 1_050 + 1_050
            }
        );

        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&rollout)
            .unwrap();
        file.write_all(codex_line(now, 10_800).as_bytes()).unwrap();
        file.write_all(b"{\"timestamp\":\"partial").unwrap();
        drop(file);
        let spend: HashMap<_, _> = ledger.tally(&stores, now).into_iter().collect();
        assert_eq!(
            spend[&AccountSlot::CodexMain.id()],
            TokenSpend {
                five_hours: 800,
                week: 1_800
            }
        );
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
        };
        let mut ledger = Ledger::default();
        let spend: HashMap<_, _> = ledger.tally(&stores, now).into_iter().collect();
        assert_eq!(spend[&AccountSlot::CodexMain.id()].week, 12 * 100 + 66);
        assert_eq!(ledger.files.len(), 12);
    }
}
