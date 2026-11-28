//! Preferences read by the local permission guard before reviewing a tool call.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub(crate) struct ReviewModel {
    pub provider: String,
    pub id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct AutoReviewConfig {
    /// The existing opt-in for Supervised and Auto-accept edits. The UI can
    /// clear it, while the per-session Auto Review mode only needs `model`.
    pub enabled: bool,
    /// Without an explicit choice, permission requests stay manual.
    pub model: Option<ReviewModel>,
}

impl AutoReviewConfig {
    pub fn load() -> Self {
        std::fs::read_to_string(store_path())
            .map(|raw| Self::from_json(&raw))
            .unwrap_or_default()
    }

    fn from_json(raw: &str) -> Self {
        // Read the two fields independently so a malformed model can never be
        // used, even if the config explicitly has enabled set to true.
        let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) else {
            return Self::default();
        };
        let enabled = value
            .get("enabled")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let model = value
            .get("model")
            .and_then(|model| serde_json::from_value::<ReviewModel>(model.clone()).ok())
            .filter(|model| !model.provider.trim().is_empty() && !model.id.trim().is_empty());
        Self { enabled, model }
    }

    pub fn save(&self) -> Result<(), String> {
        let bytes = serde_json::to_vec(self).map_err(|error| error.to_string())?;
        crate::subagent_file::write_atomic(&store_path(), &bytes)
    }
}

fn store_path() -> PathBuf {
    crate::platform::home_dir()
        .join(".orbit-pi")
        .join("auto-review.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_review_defaults_off_without_a_model() {
        for input in ["{}", "invalid JSON", r#"{"enabled":"true"}"#] {
            assert_eq!(
                AutoReviewConfig::from_json(input),
                AutoReviewConfig::default()
            );
        }
        assert_eq!(
            serde_json::to_value(AutoReviewConfig::default()).unwrap(),
            serde_json::json!({"enabled": false, "model": null}),
        );
    }

    #[test]
    fn auto_review_model_requires_both_exact_identifiers() {
        for model in [r#"{"provider":"example"}"#, r#"{"provider":" ","id":"model"}"#] {
            let input = format!(r#"{{"enabled":true,"model":{model}}}"#);
            assert_eq!(AutoReviewConfig::from_json(&input).model, None);
        }

        let wire = serde_json::json!({
            "enabled": true,
            "model": { "provider": "example~work", "id": "model" }
        });
        let config = AutoReviewConfig::from_json(&wire.to_string());
        assert_eq!(serde_json::to_value(config).unwrap(), wire);
    }
}
