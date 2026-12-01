//! Reads the guard's versioned Pi custom entries. Only fields used by the
//! inspector are retained, and the writer's session ID excludes cloned history.

use crate::{dialog::ApprovalReason, permissions::Target};
use serde_json::Value;
use std::collections::HashSet;

pub(super) const PAGE_SIZE: usize = 10;

#[derive(Default)]
pub(super) struct ApprovalHistory {
    pub(super) rows: Vec<ApprovalRecord>,
    pub(super) received: bool,
    pub(super) unavailable: bool,
    pub(super) page: usize,
    pub(super) expanded_opinion: Option<String>,
}

impl ApprovalHistory {
    /// A pending entry and its resolution share an ID. Keep the newest state
    /// before paginating; historical rows without IDs are independent.
    pub(super) fn visible_rows(&self) -> Vec<(usize, &ApprovalRecord)> {
        let mut seen = HashSet::new();
        self.rows
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, record)| {
                record.approval_id.as_deref().is_none_or(|id| seen.insert(id))
            })
            .collect()
    }
}

pub(super) struct ApprovalRecord {
    pub(super) approval_id: Option<String>,
    pub(super) timestamp: String,
    pub(super) family: Target,
    pub(super) tool: Option<String>,
    pub(super) agent: Option<String>,
    pub(super) child: bool,
    pub(super) model: Option<(String, String)>,
    pub(super) disposition: Disposition,
    pub(super) human: Option<HumanChoice>,
    pub(super) reason: Option<ApprovalReason>,
    pub(super) opinion: Option<String>,
    pub(super) review_superseded: bool,
    pub(super) command: Option<CommandPayload>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum CommandPayload {
    Text(String),
    Omitted,
}

#[derive(Clone, Copy)]
pub(super) enum Disposition {
    AutoAllowed,
    Pending,
    Manual,
    Cancelled,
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
            "pending" => Disposition::Pending,
            "manual" => Disposition::Manual,
            "cancelled" => Disposition::Cancelled,
            "superseded" => Disposition::Superseded,
            _ => return None,
        };
        let approval_id = data.get("approvalId").and_then(Value::as_str).filter(|id| {
            id.len() == 36 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
        });
        let human = match data.get("human").and_then(Value::as_str) {
            Some("allow_once") => Some(HumanChoice::AllowOnce),
            Some("always_allow") => Some(HumanChoice::AlwaysAllow),
            Some("deny") => Some(HumanChoice::Deny),
            _ => None,
        };
        let reason = data
            .get("reason")
            .and_then(Value::as_str)
            .and_then(ApprovalReason::from_audit);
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
        let family = Target::from_wire(data.get("family")?.as_str()?)?;
        let clean_name = |key: &str| {
            data.get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control))
                .map(str::to_owned)
        };
        let tool = clean_name("tool");
        let agent = clean_name("agent");
        let command = if data.get("commandOmitted").and_then(Value::as_bool) == Some(true) {
            Some(CommandPayload::Omitted)
        } else {
            data.get("command")
                .and_then(Value::as_str)
                .map(|text| CommandPayload::Text(text.to_owned()))
        };
        let opinion = approval_id
            .and_then(|_| data.get("opinion"))
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .map(str::to_owned);
        Some(Self {
            approval_id: approval_id.map(str::to_owned),
            timestamp,
            family,
            tool,
            agent,
            child: data.get("child")?.as_bool()?,
            model,
            disposition,
            human,
            reason,
            opinion,
            review_superseded: data.get("reviewSuperseded").and_then(Value::as_bool) == Some(true),
            command,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn shell_command_payload_is_exact_and_omission_wins() {
        let command = format!(
            "  printf '%s\\n' 'a  b'\n\n\tprintf '%s' '{}'  \n",
            "界".repeat(260)
        );
        let mut entry = json!({"type": "custom", "customType": "orbit:approval-history", "data": {
            "version": 1, "sessionId": "live", "timestamp": "2026-11-29T00:00:00Z",
            "family": "exec", "child": true, "disposition": "auto_allowed"
        }});
        let read = |entry: &Value| ApprovalRecord::read(entry, "live").unwrap().command;
        assert_eq!(read(&entry), None);
        entry["data"]["command"] = json!(command);
        let roundtrip = serde_json::from_str(&entry.to_string()).unwrap();
        assert_eq!(read(&roundtrip), Some(CommandPayload::Text(command)));
        entry["data"]["command"] = json!(" \t\n");
        assert_eq!(read(&entry), Some(CommandPayload::Text(" \t\n".into())));
        entry["data"]["commandOmitted"] = json!(true);
        assert_eq!(read(&entry), Some(CommandPayload::Omitted));
        entry["data"].as_object_mut().unwrap().remove("commandOmitted");
        entry["data"]["family"] = json!("other");
        entry["data"]["tool"] = json!("ctx_resume");
        entry["data"]["command"] = json!("{}");
        let other = ApprovalRecord::read(&entry, "live").unwrap();
        assert_eq!(other.tool.as_deref(), Some("ctx_resume"));
        assert_eq!(other.command, Some(CommandPayload::Text("{}".into())));
    }

    #[test]
    fn latest_state_replaces_pending_and_keeps_legacy_rows_independent() {
        let mut entry = json!({"type": "custom", "customType": "orbit:approval-history", "data": {
            "version": 1, "sessionId": "live", "timestamp": "2026-11-29T00:00:00Z",
            "family": "exec", "child": false, "disposition": "pending",
            "approvalId": "0a000000-1111-4222-8333-000000000000",
            "opinion": "  Check <b>the scope</b>.\nSecond line.  ",
            "model": {"provider": "test-provider", "id": "review-model"}
        }});
        let mut history = ApprovalHistory::default();
        history.rows.push(ApprovalRecord::read(&entry, "live").unwrap());
        assert!(matches!(history.visible_rows()[0].1.disposition, Disposition::Pending));
        entry["data"]["disposition"] = json!("superseded");
        entry["data"]["human"] = json!("allow_once");
        history.rows.push(ApprovalRecord::read(&entry, "live").unwrap());
        entry["data"].as_object_mut().unwrap().remove("approvalId");
        for _ in 0..2 {
            history.rows.push(ApprovalRecord::read(&entry, "live").unwrap());
        }
        let rows = history.visible_rows();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[2].0, 1);
        let resolved = rows[2].1;
        assert!(matches!(resolved.disposition, Disposition::Superseded));
        assert!(matches!(resolved.human, Some(HumanChoice::AllowOnce)));
        assert_eq!(resolved.opinion.as_deref(), Some("  Check <b>the scope</b>.\nSecond line.  "));
        assert_eq!(resolved.model, Some(("test-provider".into(), "review-model".into())));
        assert!(rows[0].1.opinion.is_none());
    }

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
