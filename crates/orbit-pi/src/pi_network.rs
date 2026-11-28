//! Pi 1.6.1 user-level model network preferences.

use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use serde_json::{Map, Value};

const KEYS: [(Option<&str>, &str); 6] = [
    (None, "transport"),
    (None, "httpIdleTimeoutMs"),
    (None, "websocketConnectTimeoutMs"),
    (Some("retry"), "maxRetries"),
    (Some("retry"), "baseDelayMs"),
    (Some("retry"), "maxAgentDelayMs"),
];
pub(super) const TRANSPORTS: [&str; 4] = ["auto", "sse", "websocket", "websocket-cached"];
pub(crate) const FIELD_COUNT: usize = KEYS.len();
pub(crate) type Fields = [String; FIELD_COUNT];

pub(crate) fn path() -> PathBuf {
    crate::pi_install::agent_dir().join("settings.json")
}

pub(crate) fn load(path: &Path) -> Result<Fields, String> {
    let root = read_object(path)?;
    Ok(KEYS.map(|(parent, key)| {
        let value = match parent {
            Some(parent) => root.get(parent).and_then(|value| value.get(key)),
            None => root.get(key),
        };
        match value {
            Some(Value::String(text)) => text.clone(),
            Some(value) => value.to_string(),
            None => String::new(),
        }
    }))
}

pub(crate) fn is_retry_field(index: usize) -> bool {
    KEYS[index].0.is_some()
}

fn read_object(path: &Path) -> Result<Map<String, Value>, String> {
    match fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str::<Map<String, Value>>(&raw).map_err(|error| {
            // Report the location, without including any setting's value in the error.
            tr!(
                "runtime.network_bad_json",
                line = error.line(),
                column = error.column()
            )
        }),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Map::new()),
        Err(error) => Err(error.to_string()),
    }
}

fn parse(index: usize, input: &str) -> Result<Option<Value>, ()> {
    let input = input.trim();
    if input.is_empty() {
        return Ok(None);
    }
    if index == 0 {
        return TRANSPORTS
            .contains(&input)
            .then(|| Some(Value::from(input)))
            .ok_or(());
    }
    if !is_retry_field(index) && input.eq_ignore_ascii_case("disabled") {
        return Ok(Some(Value::from("disabled")));
    }
    // Keep numeric inputs within the signed 32-bit range supported by Node timers.
    let number = input.parse::<u32>().map_err(|_| ())?;
    if number > i32::MAX as u32 {
        return Err(());
    }
    Ok(Some(Value::from(number)))
}

pub(crate) fn validate(before: &Fields, after: &Fields) -> Result<(), usize> {
    for (index, (old, new)) in before.iter().zip(after).enumerate() {
        if old != new && parse(index, new).is_err() {
            return Err(index);
        }
    }
    Ok(())
}

pub(crate) fn save(path: &Path, before: &Fields, after: &Fields) -> Result<(), String> {
    let mut changes = Vec::new();
    for (index, (old, new)) in before.iter().zip(after).enumerate() {
        if old != new {
            let value = parse(index, new).map_err(|_| tr!("runtime.network_invalid_value"))?;
            changes.push((KEYS[index], value));
        }
    }
    if changes.is_empty() {
        return Ok(());
    }
    // Preserve a user's dotfile symlink when replacing the target atomically.
    let resolved;
    let path = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_symlink() => {
            resolved = path.canonicalize().map_err(|error| error.to_string())?;
            resolved.as_path()
        }
        Ok(_) => path,
        Err(error) if error.kind() == ErrorKind::NotFound => path,
        Err(error) => return Err(error.to_string()),
    };
    let mut root = read_object(path)?;
    for ((parent, key), value) in changes {
        let settings = if let Some(parent) = parent {
            if value.is_none() && !root.contains_key(parent) {
                continue;
            }
            root.entry(parent)
                .or_insert_with(|| Value::Object(Map::new()))
                .as_object_mut()
                .ok_or_else(|| tr!("runtime.network_bad_retry"))?
        } else {
            &mut root
        };
        if let Some(value) = value {
            settings.insert(key.into(), value);
        } else {
            settings.remove(key);
        }
    }
    let contents = serde_json::to_string_pretty(&root).map_err(|error| error.to_string())?;
    crate::mcp::config::write_atomic_secure(path, &(contents + "\n"))
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests;
