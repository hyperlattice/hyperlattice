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
    #[serde(default)]
    pub reasoning_five_hours: u64,
    #[serde(default)]
    pub reasoning_week: u64,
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

    /// Remaining quota in the most constrained usage window.
    ///
    /// Missing or unavailable data is `None`; signed-out accounts report zero.
    pub fn quota_headroom_pct(&self) -> Option<f32> {
        let windows = self.windows();
        if windows.is_empty() {
            return match self {
                UsageState::SignedOut => Some(0.0),
                UsageState::Unavailable(_) | UsageState::Fresh(_) | UsageState::Stale { .. } => {
                    None
                }
            };
        }
        Some(
            windows
                .iter()
                .map(|window| (100.0 - window.used_pct).clamp(0.0, 100.0))
                .min_by(f32::total_cmp)
                .unwrap_or(0.0),
        )
    }
}

/// Compares quota headroom for scheduling and account selection.
///
/// Positive observed headroom is preferable to unknown headroom, and unknown
/// headroom is preferable to observed exhaustion.
pub fn compare_quota_headroom(left: Option<f32>, right: Option<f32>) -> std::cmp::Ordering {
    fn class(headroom: Option<f32>) -> u8 {
        match headroom {
            Some(headroom) if headroom > 0.0 => 2,
            None => 1,
            Some(_) => 0,
        }
    }
    class(left)
        .cmp(&class(right))
        .then_with(|| left.unwrap_or(0.0).total_cmp(&right.unwrap_or(0.0)))
}
