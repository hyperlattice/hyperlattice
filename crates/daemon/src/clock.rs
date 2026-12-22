//! When the turns of a thread happened and which model worked on them. The engine's events
//! leave both out, so they come from the session log itself.

use crate::protocol::{ChatItem, Turn};
use hl_engine::history::Source;
use serde::Deserialize;
use serde_json::Value;
use std::fs::File;
use std::io::{BufRead as _, BufReader, Seek as _, SeekFrom};
use std::path::PathBuf;

/// Enough of a message to know it by.
const KEY: usize = 120;

#[derive(Default)]
pub struct Clock {
    path: PathBuf,
    /// How much of the log has been read.
    read: u64,
    marks: Vec<Mark>,
    model: Option<String>,
}

struct Mark {
    key: String,
    at: String,
    until: String,
    model: Option<String>,
    /// A tool wrote to the agent by itself since, which can be days later.
    over: bool,
}

#[derive(Deserialize)]
struct Line {
    timestamp: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    /// Claude Code.
    message: Option<Value>,
    #[serde(rename = "isSidechain", default)]
    side: bool,
    /// Codex.
    payload: Option<Value>,
}

impl Clock {
    /// Reads what the log gained. Tools with a database don't say when things happened.
    pub fn update(&mut self, source: &Source, clean: impl Fn(&str) -> String) {
        let (Source::Claude(path) | Source::Codex(path)) = source else {
            return;
        };
        let Ok(mut file) = File::open(path) else {
            return;
        };
        let length = file.metadata().map_or(0, |meta| meta.len());
        if *path != self.path || length < self.read {
            *self = Self {
                path: path.clone(),
                ..Self::default()
            };
        }
        if length == self.read || file.seek(SeekFrom::Start(self.read)).is_err() {
            return;
        }
        let mut file = BufReader::new(file);
        let mut line = Vec::new();
        loop {
            line.clear();
            match file.read_until(b'\n', &mut line) {
                // The tool is still writing a line that has no end.
                Ok(count) if count > 0 && line.ends_with(b"\n") => self.read += count as u64,
                _ => return,
            }
            if let Ok(line) = serde_json::from_slice::<Line>(&line) {
                self.add(line, &clean);
            }
        }
    }

    fn add(&mut self, line: Line, clean: &impl Fn(&str) -> String) {
        let Some(at) = line.timestamp.filter(|_| !line.side) else {
            return;
        };
        let kind = line.kind.as_deref();
        let (body, role) = match (&line.message, &line.payload) {
            (Some(message), _) => (message, kind),
            (_, Some(payload)) => (payload, payload["role"].as_str()),
            _ => return,
        };
        if let Some(model) = body["model"]
            .as_str()
            .filter(|model| !model.starts_with('<'))
        {
            self.model = Some(model.to_owned());
            if let Some(mark) = self.marks.last_mut() {
                mark.model.clone_from(&self.model);
            }
        }
        let said = if body["type"] == "user_message" {
            body["message"].as_str().map(str::to_owned)
        } else if role == Some("user") {
            text(&body["content"])
        } else {
            None
        };
        let automatic = said.is_some();
        let key: String = said.map_or_else(String::new, |text| {
            clean(&text).trim().chars().take(KEY).collect()
        });
        match self.marks.last_mut() {
            // Codex logs a message twice.
            Some(mark) if key.is_empty() || mark.key == key => {
                mark.over |= automatic && key.is_empty();
                if !mark.over {
                    mark.until = at;
                }
            }
            _ if key.is_empty() => {}
            _ => self.marks.push(Mark {
                key,
                until: at.clone(),
                at,
                model: self.model.clone(),
                over: false,
            }),
        }
    }

    /// The turns that the messages among `items` started.
    pub fn turns(&self, items: &[ChatItem]) -> Vec<Turn> {
        let mut marks = self.marks.iter().rev();
        let mut turns: Vec<Turn> = Vec::new();
        for item in items.iter().rev() {
            let ChatItem::User { seq, text } = item else {
                continue;
            };
            let mut ahead = marks.clone();
            let text = text.trim();
            let Some(mark) = ahead.find(|mark| text.starts_with(&mark.key)) else {
                continue;
            };
            marks = ahead;
            turns.push(Turn {
                seq: *seq,
                at: mark.at.clone(),
                until: mark.until.clone(),
                model: mark.model.clone(),
            });
        }
        turns.reverse();
        turns
    }
}

fn text(content: &Value) -> Option<String> {
    if let Some(text) = content.as_str() {
        return Some(text.to_owned());
    }
    let blocks = content.as_array()?.iter();
    let text: Vec<_> = blocks.filter_map(|block| block["text"].as_str()).collect();
    (!text.is_empty()).then(|| text.join("\n"))
}
