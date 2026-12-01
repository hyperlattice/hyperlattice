use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UsageWindow {
    pub label: String,
    pub used_pct: f32,
    pub resets_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenSpend {
    pub five_hours: u64,
    pub week: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum UsageState {
    Fresh(Vec<UsageWindow>),
    Stale {
        windows: Vec<UsageWindow>,
        as_of: DateTime<Utc>,
    },
    Unavailable(String),
    SignedOut,
}

impl UsageState {
    pub fn windows(&self) -> &[UsageWindow] {
        match self {
            UsageState::Fresh(windows) | UsageState::Stale { windows, .. } => windows,
            UsageState::Unavailable(_) | UsageState::SignedOut => &[],
        }
    }

    pub fn peak_pct(&self) -> Option<f32> {
        self.windows()
            .iter()
            .map(|window| window.used_pct)
            .reduce(f32::max)
    }
}
