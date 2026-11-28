//! Access mode — how much latitude the agent has, and where it is persisted.
//!
//! Orbit ships a bundled pi extension (`contrib/orbit-guard-extension/`) that
//! intercepts every `tool_call` and confirms the ones the active mode does not
//! auto-approve. The mode is the single source of truth on both sides:
//!
//! - the app persists one mode file per pi session id under `~/.orbit-pi/access-sessions/`
//! - the extension reads that file fresh on every tool call, including in workers
//!
//! Modes are Supervised, Auto-accept edits, Auto Review, and Full access.
//! `Supervised` is the default, and it is also what every
//! unreadable or unrecognised state resolves to: the guard is a confirmation
//! boundary, so a missing, truncated, or hand-edited file has to fall back to
//! *asking*, never to allowing. The extension applies the same rule
//! (`DEFAULT_MODE` in `policy.js`) — the two defaults must not drift, or the
//! chip would name one mode while the guard enforced another.

use std::path::PathBuf;

use serde_json::json;

/// The active access mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AccessMode {
    /// Ask before file changes and commands; reads pass through.
    #[default]
    Supervised,
    /// Auto-approve edits; ask before commands and other actions.
    AutoAcceptEdits,
    /// Auto-approve edits and use the selected reviewer for default asks.
    AutoReview,
    /// Allow commands and edits without prompts.
    FullAccess,
}

impl AccessMode {
    /// Every mode, in picker order.
    pub const ALL: [AccessMode; 4] = [
        Self::Supervised,
        Self::AutoAcceptEdits,
        Self::AutoReview,
        Self::FullAccess,
    ];

    /// The wire/persistence id. Kept in sync with `MODES` in the extension's
    /// `policy.js`.
    pub fn as_wire(self) -> &'static str {
        match self {
            Self::Supervised => "supervised",
            Self::AutoAcceptEdits => "auto-accept-edits",
            Self::AutoReview => "auto-review",
            Self::FullAccess => "full-access",
        }
    }

    /// Parse a stored id, falling back to [`AccessMode::default`] on anything
    /// unknown so a hand-edited file can never widen access by accident.
    pub fn from_wire(value: &str) -> Self {
        match value {
            "supervised" => Self::Supervised,
            "auto-accept-edits" => Self::AutoAcceptEdits,
            "auto-review" => Self::AutoReview,
            "full-access" => Self::FullAccess,
            _ => Self::default(),
        }
    }

    /// Short label for the composer chip and picker rows.
    pub fn label(self) -> String {
        match self {
            Self::Supervised => tr!("access.supervised"),
            Self::AutoAcceptEdits => tr!("access.auto_accept_edits"),
            Self::AutoReview => tr!("access.auto_review"),
            Self::FullAccess => tr!("access.full_access"),
        }
    }

    /// One-line explanation shown under the label in the picker.
    pub fn description(self) -> String {
        match self {
            Self::Supervised => tr!("access.supervised_hint"),
            Self::AutoAcceptEdits => tr!("access.auto_accept_edits_hint"),
            Self::AutoReview => tr!("access.auto_review_hint"),
            Self::FullAccess => tr!("access.full_access_hint"),
        }
    }

    /// The bundled icon path for the chip and picker row.
    pub fn icon(self) -> &'static str {
        match self {
            Self::Supervised => "icons/lock.svg",
            Self::AutoAcceptEdits => "icons/compose.svg",
            Self::AutoReview => "icons/access-terminal-hexagon.svg",
            Self::FullAccess => "icons/access-shield-alert.svg",
        }
    }

    /// An optional semantic status tint, shared by the composer and Settings.
    pub(crate) fn icon_tint(self, theme: &crate::theme::Theme) -> Option<gpui::Hsla> {
        (self == Self::FullAccess).then_some(theme.warning)
    }

    /// Load this session's mode. Legacy global modes are intentionally not
    /// inherited by fresh sessions.
    pub fn load_for(session_id: &str) -> Self {
        store_path(session_id).map_or_else(Self::default, |path| Self::load_at(&path))
    }

    fn load_at(path: &std::path::Path) -> Self {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
            return Self::default();
        };
        value
            .get("mode")
            .and_then(serde_json::Value::as_str)
            .map(Self::from_wire)
            .unwrap_or_default()
    }

    /// Persist only this session's mode. The guard reads the file on every
    /// call, so this also re-arms its live workers.
    pub fn persist_for(self, session_id: &str) -> Result<(), String> {
        let path = store_path(session_id).ok_or_else(|| tr!("access.mode_set_unavailable", mode = self.label()))?;
        Self::persist_at(&path, self)
    }

    fn persist_at(path: &std::path::Path, mode: Self) -> Result<(), String> {
        let parent = path.parent().unwrap_or_else(|| std::path::Path::new("."));
        std::fs::create_dir_all(parent).map_err(|err| {
            tr!(
                "errors.could_not_create",
                path = parent.display().to_string(),
                error = err
            )
        })?;
        let temporary = path.with_extension(format!("json.{}.tmp", std::process::id()));
        let write = || -> Result<(), String> {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)
                .map_err(|err| {
                    tr!(
                        "errors.could_not_write",
                        path = temporary.display().to_string(),
                        error = err
                    )
                })?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                file.set_permissions(std::fs::Permissions::from_mode(0o600))
                    .map_err(|err| {
                        tr!(
                            "errors.could_not_write",
                            path = temporary.display().to_string(),
                            error = err
                        )
                    })?;
            }
            use std::io::Write;
            file.write_all(json!({ "mode": mode.as_wire() }).to_string().as_bytes())
                .map_err(|err| {
                    tr!(
                        "errors.could_not_write",
                        path = temporary.display().to_string(),
                        error = err
                    )
                })?;
            std::fs::rename(&temporary, path).map_err(|err| {
                tr!(
                    "errors.could_not_replace",
                    path = path.display().to_string(),
                    error = err
                )
            })
        };
        let result = write();
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        result
    }
}

/// The guard stores remembered grants for one session, grouped by mode.
fn allowlist_path(session_id: &str) -> Option<PathBuf> {
    store_path(session_id).map(|path| path.with_extension("allow.json"))
}

/// Tool names the user has chosen "Always allow" for, across every mode, in a
/// stable order. Anything unreadable or malformed reads as "nothing granted" —
/// the safe direction, since a missing grant only means the prompt returns.
pub(crate) fn remembered_approvals(session_id: Option<&str>) -> Vec<String> {
    session_id
        .and_then(allowlist_path)
        .map_or_else(Vec::new, |path| remembered_approvals_at(&path))
}

fn remembered_approvals_at(path: &std::path::Path) -> Vec<String> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(serde_json::Value::Object(modes)) = serde_json::from_str(&raw) else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    for list in modes.values() {
        let Some(list) = list.as_array() else {
            continue;
        };
        for name in list.iter().filter_map(serde_json::Value::as_str) {
            if !out.iter().any(|known| known == name) {
                out.push(name.to_string());
            }
        }
    }
    out.sort();
    out
}

/// Forget every "Always allow" grant. Returns how many tool names were dropped
/// so the caller can report it; a missing file is not an error.
pub(crate) fn clear_remembered_approvals(session_id: Option<&str>) -> Result<usize, String> {
    session_id
        .and_then(allowlist_path)
        .map_or(Ok(0), |path| clear_remembered_approvals_at(&path))
}

fn clear_remembered_approvals_at(path: &std::path::Path) -> Result<usize, String> {
    let dropped = remembered_approvals_at(path).len();
    match std::fs::remove_file(path) {
        Ok(()) => Ok(dropped),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(dropped),
        Err(err) => Err(tr!(
            "errors.could_not_replace",
            path = path.display().to_string(),
            error = err
        )),
    }
}

/// Validate ids before using a protocol value as a filename. Keep this in
/// sync with `readMode` in the guard and `readAccessMode` in subagents.
fn store_path(session_id: &str) -> Option<PathBuf> {
    if session_id.is_empty()
        || session_id.len() > 128
        || !session_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    Some(
        crate::platform::home_dir()
            .join(".orbit-pi/access-sessions")
            .join(format!("{session_id}.json")),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("orbit-access-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn every_unreadable_state_falls_back_to_the_strictest_mode() {
        // The guard is a confirmation boundary: a missing, truncated, or
        // hand-edited file has to prompt, never allow.
        assert_eq!(AccessMode::default(), AccessMode::Supervised);
        assert_eq!(
            AccessMode::from_wire("bypass-everything"),
            AccessMode::Supervised
        );

        let dir = temp_dir("load");
        let path = dir.join("access.json");
        assert_eq!(
            AccessMode::load_at(&path),
            AccessMode::Supervised,
            "missing"
        );
        std::fs::write(&path, "{not json").unwrap();
        assert_eq!(
            AccessMode::load_at(&path),
            AccessMode::Supervised,
            "corrupt"
        );
        std::fs::write(&path, r#"{"mode":"bogus"}"#).unwrap();
        assert_eq!(
            AccessMode::load_at(&path),
            AccessMode::Supervised,
            "unknown"
        );
        std::fs::write(&path, r#"{"mode":"full-access"}"#).unwrap();
        assert_eq!(AccessMode::load_at(&path), AccessMode::FullAccess, "chosen");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn persist_writes_owner_only_and_round_trips() {
        let dir = temp_dir("persist");
        let path = dir.join("access.json");
        AccessMode::persist_at(&path, AccessMode::FullAccess).unwrap();
        assert_eq!(AccessMode::load_at(&path), AccessMode::FullAccess);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "access.json must stay owner-only");
        }
        // Rewriting leaves no temp file behind for the guard to trip over.
        AccessMode::persist_at(&path, AccessMode::Supervised).unwrap();
        assert_eq!(AccessMode::load_at(&path), AccessMode::Supervised);
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "stray temp files: {leftovers:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remembered_approvals_lists_and_clears() {
        let dir = temp_dir("allowlist");
        let path = dir.join("access-allow.json");
        assert!(remembered_approvals_at(&path).is_empty(), "missing file");
        std::fs::write(
            &path,
            r#"{"supervised":["edit"],"full-access":["write","edit"]}"#,
        )
        .unwrap();
        assert_eq!(
            remembered_approvals_at(&path),
            vec!["edit".to_string(), "write".to_string()],
            "deduped across modes, sorted"
        );
        assert_eq!(clear_remembered_approvals_at(&path).unwrap(), 2);
        assert!(!path.exists(), "the file is gone, not emptied");
        assert_eq!(
            clear_remembered_approvals_at(&path).unwrap(),
            0,
            "idempotent"
        );
        std::fs::write(&path, "{not json").unwrap();
        assert!(
            remembered_approvals_at(&path).is_empty(),
            "corrupt reads as none"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wire_round_trips() {
        for mode in AccessMode::ALL {
            assert_eq!(AccessMode::from_wire(mode.as_wire()), mode);
        }
    }

    #[test]
    fn unknown_wire_falls_back_to_default() {
        assert_eq!(
            AccessMode::from_wire("bypass-everything"),
            AccessMode::default()
        );
        assert_eq!(AccessMode::from_wire(""), AccessMode::default());
    }

    #[test]
    fn every_mode_has_distinct_copy() {
        let labels: std::collections::HashSet<_> =
            AccessMode::ALL.iter().map(|m| m.label()).collect();
        assert_eq!(labels.len(), AccessMode::ALL.len());
        for mode in AccessMode::ALL {
            assert!(!mode.description().is_empty());
            assert!(mode.icon().starts_with("icons/"));
        }
    }
}
