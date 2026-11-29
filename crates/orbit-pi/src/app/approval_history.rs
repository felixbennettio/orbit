//! Reads the guard's versioned Pi custom entries. Only fields used by the
//! inspector are retained, and the writer's session ID excludes cloned history.

use crate::{dialog::ApprovalReason, permissions::Target};
use serde_json::Value;

pub(super) const PAGE_SIZE: usize = 10;

#[derive(Default)]
pub(super) struct ApprovalHistory {
    pub(super) rows: Vec<ApprovalRecord>,
    pub(super) received: bool,
    pub(super) unavailable: bool,
    pub(super) page: usize,
}

pub(super) struct ApprovalRecord {
    pub(super) timestamp: String,
    pub(super) family: Target,
    pub(super) child: bool,
    pub(super) model: Option<(String, String)>,
    pub(super) disposition: Disposition,
    pub(super) human: Option<HumanChoice>,
    pub(super) reason: Option<ApprovalReason>,
}

#[derive(Clone, Copy)]
pub(super) enum Disposition {
    AutoAllowed,
    Manual,
    Superseded,
}

pub(super) enum HumanChoice {
    AllowOnce,
    AlwaysAllow,
    Deny,
}

impl ApprovalRecord {
    pub(super) fn read(entry: &Value, session: &str) -> Option<Self> {
        if entry.get("type")?.as_str()? != "custom"
            || entry.get("customType")?.as_str()? != "orbit:approval-history"
        {
            return None;
        }
        let data = entry.get("data")?;
        if data.get("version")?.as_u64()? != 1 || data.get("sessionId")?.as_str()? != session {
            return None;
        }
        let timestamp = data.get("timestamp")?.as_str()?;
        let time = chrono::DateTime::parse_from_rfc3339(timestamp).ok()?;
        let timestamp = time
            .with_timezone(&chrono::Utc)
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let disposition = match data.get("disposition")?.as_str()? {
            "auto_allowed" => Disposition::AutoAllowed,
            "manual" => Disposition::Manual,
            "superseded" => Disposition::Superseded,
            _ => return None,
        };
        let human = match data.get("human").and_then(Value::as_str) {
            Some("allow_once") => Some(HumanChoice::AllowOnce),
            Some("always_allow") => Some(HumanChoice::AlwaysAllow),
            Some("deny") => Some(HumanChoice::Deny),
            _ => None,
        };
        let reason = data
            .get("reason")
            .and_then(Value::as_str)
            .and_then(|code| {
                // `reviewer` is a fixed audit code. Freeform explanation text
                // belongs only to the live approval UI.
                let code = if code == "reviewer" {
                    "reviewer_ask"
                } else {
                    code
                };
                serde_json::from_value(serde_json::json!({ "code": code })).ok()
            });
        let model = data.get("model").and_then(|model| {
            let provider = model.get("provider")?.as_str()?;
            let id = model.get("id")?.as_str()?;
            let identifier = |text: &str| {
                !text.is_empty()
                    && text.len() <= 256
                    && !text.contains("://")
                    && text
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_./:@~+-".contains(&b))
            };
            (identifier(provider) && identifier(id)).then(|| (provider.to_owned(), id.to_owned()))
        });
        Some(Self {
            timestamp,
            family: Target::from_wire(data.get("family")?.as_str()?)?,
            child: data.get("child")?.as_bool()?,
            model,
            disposition,
            human,
            reason,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_current_session_entries_with_known_dispositions_are_read() {
        let mut entry = json!({"type": "custom", "customType": "orbit:approval-history", "data": {
            "version": 1, "sessionId": "live", "timestamp": "2026-11-29T00:00:00Z",
            "family": "edit", "child": true, "disposition": "manual", "human": "deny",
            "reason": "reviewer", "explanation": "raw evidence",
            "model": {"provider": "test-provider", "id": "review-model"}
        }});
        assert!(ApprovalRecord::read(&entry, "clone").is_none());
        let record = ApprovalRecord::read(&entry, "live").unwrap();
        assert!(record.child);
        assert!(matches!(record.human, Some(HumanChoice::Deny)));
        assert!(matches!(record.reason, Some(ApprovalReason::ReviewerAsk)));
        assert_eq!(record.timestamp, "2026-11-29T00:00:00.000Z");
        entry["data"]["disposition"] = json!("other");
        assert!(ApprovalRecord::read(&entry, "live").is_none());
    }
}
