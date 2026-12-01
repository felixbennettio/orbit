//! Automatic context-compaction threshold preference (Settings → Agent).
//!
//! Pi's built-in auto-compaction uses a fixed `reserveTokens` margin, which
//! waits until ~98% on a 1M-token window yet would over-compact a smaller
//! model if set to hundreds of thousands of tokens. Storing a percentage
//! threshold in `~/.orbit-pi/auto-compaction.json` lets Orbit trigger native
//! `compact` at a consistent fraction of whichever model's context window is
//! active, live and without restarting Pi.

use std::path::PathBuf;

use orbit_rpc::ContextUsage;
use serde_json::{json, Value};

pub(crate) const PERCENT_PRESETS: [u8; 8] = [50, 60, 70, 75, 80, 85, 90, 95];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum AutoCompactionThreshold {
    /// Defer entirely to Pi's built-in `reserveTokens` threshold.
    #[default]
    Default,
    /// Trigger compaction once context usage reaches `percent`% of the window.
    Percent(u8),
}

impl AutoCompactionThreshold {
    pub const OPTIONS: [Self; 9] = [
        Self::Default,
        Self::Percent(50),
        Self::Percent(60),
        Self::Percent(70),
        Self::Percent(75),
        Self::Percent(80),
        Self::Percent(85),
        Self::Percent(90),
        Self::Percent(95),
    ];

    pub fn from_percent(percent: u8) -> Self {
        if PERCENT_PRESETS.contains(&percent) {
            Self::Percent(percent)
        } else {
            Self::Default
        }
    }

    pub fn from_index(ix: usize) -> Self {
        Self::OPTIONS.get(ix).copied().unwrap_or_default()
    }

    pub fn index(self) -> usize {
        Self::OPTIONS
            .iter()
            .position(|candidate| *candidate == self)
            .unwrap_or(0)
    }

    pub fn percent(self) -> Option<u8> {
        match self {
            Self::Default => None,
            Self::Percent(percent) => Some(percent),
        }
    }

    /// Whether an idle session with `auto_compaction` enabled should compact
    /// now. `last_compacted_tokens` prevents re-triggering on a post-compaction
    /// baseline that already sits above a low threshold until new tokens land.
    pub fn should_compact(
        self,
        usage: &ContextUsage,
        last_compacted_tokens: Option<u64>,
    ) -> bool {
        let Self::Percent(percent) = self else {
            return false;
        };
        let Some(fraction) = usage.fraction() else {
            return false;
        };
        if fraction + 1e-6 < f32::from(percent) / 100.0 {
            return false;
        }
        match (last_compacted_tokens, usage.tokens) {
            (Some(floor), Some(tokens)) => tokens > floor,
            (Some(_), None) => false,
            (None, _) => true,
        }
    }

    pub fn load() -> Self {
        std::fs::read_to_string(store_path())
            .map(|raw| Self::from_json(&raw))
            .unwrap_or_default()
    }

    pub fn from_json(raw: &str) -> Self {
        serde_json::from_str::<Value>(raw)
            .ok()
            .and_then(|value| value.get("thresholdPercent")?.as_u64())
            .and_then(|raw_pct| u8::try_from(raw_pct).ok())
            .map(Self::from_percent)
            .unwrap_or_default()
    }

    pub fn to_json(self) -> String {
        match self.percent() {
            Some(percent) => json!({ "thresholdPercent": percent }).to_string(),
            None => json!({ "thresholdPercent": Value::Null }).to_string(),
        }
    }

    pub fn persist(self) {
        let path = store_path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(path, self.to_json());
    }
}

pub(crate) fn store_path() -> PathBuf {
    crate::platform::home_dir()
        .join(".orbit-pi")
        .join("auto-compaction.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_round_trips_every_threshold() {
        for option in AutoCompactionThreshold::OPTIONS {
            assert_eq!(
                AutoCompactionThreshold::from_json(&option.to_json()),
                option
            );
        }
    }

    #[test]
    fn malformed_or_out_of_range_json_falls_back_to_default() {
        for raw in [
            "not json",
            "{}",
            r#"{"thresholdPercent":null}"#,
            r#"{"thresholdPercent":12}"#,
            r#"{"thresholdPercent":150}"#,
        ] {
            assert_eq!(
                AutoCompactionThreshold::from_json(raw),
                AutoCompactionThreshold::Default,
                "{raw}"
            );
        }
    }

    #[test]
    fn dropdown_index_round_trips() {
        for (ix, option) in AutoCompactionThreshold::OPTIONS.into_iter().enumerate() {
            assert_eq!(AutoCompactionThreshold::from_index(ix), option);
            assert_eq!(option.index(), ix);
        }
        assert_eq!(
            AutoCompactionThreshold::from_index(99),
            AutoCompactionThreshold::Default
        );
    }

    #[test]
    fn should_compact_honors_threshold_and_prevents_repeat_on_same_token_floor() {
        let threshold = AutoCompactionThreshold::Percent(80);
        let below = ContextUsage {
            tokens: Some(79_000),
            context_window: 100_000,
            percent: Some(79.0),
        };
        let at_threshold = ContextUsage {
            tokens: Some(80_000),
            context_window: 100_000,
            percent: Some(80.0),
        };
        let grown = ContextUsage {
            tokens: Some(85_000),
            context_window: 100_000,
            percent: Some(85.0),
        };

        assert!(!AutoCompactionThreshold::Default.should_compact(&at_threshold, None));
        assert!(!threshold.should_compact(&below, None));
        assert!(threshold.should_compact(&at_threshold, None));
        assert!(!threshold.should_compact(&at_threshold, Some(80_000)));
        assert!(threshold.should_compact(&grown, Some(80_000)));
    }
}
