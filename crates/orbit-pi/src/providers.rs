//! Provider configuration — Orbit's read/write surface for pi's
//! `~/.pi/agent/models.json`.
//!
//! pi reads custom providers and built-in overrides from this file; Orbit
//! edits the same file, so an entry added here works in the CLI too and one
//! added from the CLI shows up here on refresh. The boundary is deliberate:
//! Orbit only ever touches the `providers` object and leaves every other
//! top-level key untouched, so hand-written config survives a round trip.
//!
//! Nothing here talks to the pi process. `get_available_models` reports what
//! the *running* agent advertises; this module reports what the *file* says.
//! The Providers page combines both to tell "Active" from "Configured but
//! not loaded".

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde_json::{Map, Value};

/// `~/.pi/agent/models.json`, matching the pi CLI's own store.
pub(crate) fn models_json_path() -> PathBuf {
    crate::platform::home_dir()
        .join(".pi")
        .join("agent")
        .join("models.json")
}

/// One provider entry from `models.json`, flattened to what the UI edits.
#[derive(Debug, Clone)]
pub(crate) struct CustomProvider {
    pub(crate) id: String,
    pub(crate) name: Option<String>,
    pub(crate) base_url: String,
    pub(crate) api: String,
    /// A key (or `$ENV` / `!command`) is stored in the file.
    pub(crate) has_api_key: bool,
    pub(crate) model_ids: Vec<String>,
}

/// Read the `providers` object. A missing file is an empty list; malformed
/// JSON is surfaced so the page can warn instead of silently overwriting it.
pub(crate) fn read_custom() -> Result<Vec<CustomProvider>, String> {
    read_custom_at(&models_json_path())
}

fn read_custom_at(path: &Path) -> Result<Vec<CustomProvider>, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => {
            return Err(tr!(
                "errors.could_not_read",
                path = path.display().to_string(),
                error = err
            ))
        }
    };
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    let root: Value =
        serde_json::from_str(&raw).map_err(|err| tr!("errors.models_json_invalid", error = err))?;
    let Some(providers) = root.get("providers").and_then(Value::as_object) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(providers.len());
    for (id, entry) in providers {
        let Some(entry) = entry.as_object() else {
            continue;
        };
        out.push(CustomProvider {
            id: id.clone(),
            name: entry
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_string),
            base_url: entry
                .get("baseUrl")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            api: entry
                .get("api")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            has_api_key: entry
                .get("apiKey")
                .and_then(Value::as_str)
                .is_some_and(|key| !key.is_empty()),
            model_ids: entry
                .get("models")
                .and_then(Value::as_array)
                .map(|models| {
                    models
                        .iter()
                        .filter_map(|model| {
                            model.get("id").and_then(Value::as_str).map(str::to_string)
                        })
                        .collect()
                })
                .unwrap_or_default(),
        });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

/// A saved endpoint can carry credentials in userinfo, a query, or a fragment.
/// Keep the original on disk and expose only a stored-value marker in the editor.
pub(crate) fn editor_url_is_hidden(value: &str) -> bool {
    !value.is_empty()
        && url::Url::parse(value).map_or(true, |url| {
            !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
        })
}

pub(crate) fn valid_editor_url(value: &str) -> bool {
    (value.starts_with("http://") || value.starts_with("https://"))
        && url::Url::parse(value).is_ok_and(|url| url.has_host())
}

/// The editor's snapshot includes schema fields but never credential values.
#[derive(Default)]
pub(crate) struct ProviderDetails {
    pub(crate) provider: Map<String, Value>,
    pub(crate) models: Map<String, Value>,
    pub(crate) overrides: Map<String, Value>,
}

pub(crate) fn read_provider_details(id: &str) -> Result<ProviderDetails, String> {
    read_provider_details_at(&models_json_path(), id)
}

fn read_provider_details_at(path: &Path, id: &str) -> Result<ProviderDetails, String> {
    fn safe_fields(value: &Value, fields: &[&str]) -> Map<String, Value> {
        fields
            .iter()
            .filter_map(|&key| {
                let value = value.get(key)?;
                Some((
                    key.to_owned(),
                    match key {
                        "headers" => Value::Bool(true),
                        "baseUrl" if value.as_str().is_none_or(editor_url_is_hidden) => {
                            Value::Null
                        }
                        _ => value.clone(),
                    },
                ))
            })
            .collect()
    }
    const MODEL_FIELDS: &[&str] = &[
        "name",
        "contextWindow",
        "maxTokens",
        "input",
        "reasoning",
        "api",
        "baseUrl",
        "thinkingLevelMap",
        "inputLimits",
        "cost",
        "promptCache",
        "samplingParams",
        "samplingParamsByThinkingLevel",
        "headers",
        "compat",
    ];
    let root = read_root_at(path)?;
    let Some(entry) = root.get("providers").and_then(|value| value.get(id)) else {
        return Ok(ProviderDetails::default());
    };
    Ok(ProviderDetails {
        provider: safe_fields(entry, &["authHeader", "headers", "compat", "oauth"]),
        models: entry
            .get("models")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|model| {
                Some((
                    model.get("id")?.as_str()?.to_owned(),
                    Value::Object(safe_fields(model, MODEL_FIELDS)),
                ))
            })
            .collect(),
        overrides: entry
            .get("modelOverrides")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .map(|(id, model)| (id.clone(), Value::Object(safe_fields(model, MODEL_FIELDS))))
            .collect(),
    })
}

/// The inner `None` removes one mapping (inherit); `Some(Null)` hides it.
pub(crate) type ThinkingChanges = std::collections::BTreeMap<String, Option<Value>>;

/// Sparse edits. Missing keys leave the current file alone; null removes a setting.
#[derive(Default)]
pub(crate) struct ProviderChanges {
    pub(crate) fields: Map<String, Value>,
    pub(crate) model_ids: Option<Vec<String>>,
    pub(crate) model_renames: std::collections::BTreeMap<String, String>,
    pub(crate) models: std::collections::BTreeMap<String, Map<String, Value>>,
    pub(crate) overrides: std::collections::BTreeMap<String, Map<String, Value>>,
    pub(crate) model_thinking: std::collections::BTreeMap<String, ThinkingChanges>,
    pub(crate) override_thinking: std::collections::BTreeMap<String, ThinkingChanges>,
}

pub(crate) fn write_provider_changes(id: &str, changes: ProviderChanges) -> Result<(), String> {
    write_provider_changes_at(&models_json_path(), id, changes)
}

#[cfg(test)]
fn write_provider_at(
    path: &Path,
    id: &str,
    name: Option<&str>,
    base_url: &str,
    api: &str,
    api_key: Option<&str>,
    model_ids: &[String],
) -> Result<(), String> {
    let mut changes = ProviderChanges {
        model_ids: Some(model_ids.to_vec()),
        ..Default::default()
    };
    for (key, value) in [
        ("name", name.unwrap_or_default()),
        ("baseUrl", base_url),
        ("api", api),
    ] {
        changes.fields.insert(
            key.into(),
            if value.trim().is_empty() {
                Value::Null
            } else {
                Value::from(value.trim())
            },
        );
    }
    if let Some(key) = api_key.map(str::trim).filter(|key| !key.is_empty()) {
        changes.fields.insert("apiKey".into(), Value::from(key));
    }
    write_provider_changes_at(path, id, changes)
}

fn write_provider_changes_at(
    path: &Path,
    id: &str,
    changes: ProviderChanges,
) -> Result<(), String> {
    let id = id.trim();
    if id.is_empty() {
        return Err(tr!("settings.provider_id_required"));
    }
    let mut root = read_root_at(path)?;
    let providers = root
        .as_object_mut()
        .expect("read_root always returns an object")
        .entry("providers")
        .or_insert_with(|| Value::Object(Map::new()));
    let providers = providers
        .as_object_mut()
        .ok_or_else(|| tr!("providers.models_json_providers_not_object"))?;

    if changes.fields.is_empty()
        && changes.model_ids.is_none()
        && changes.model_renames.is_empty()
        && changes.models.is_empty()
        && changes.overrides.is_empty()
        && changes.model_thinking.is_empty()
        && changes.override_thinking.is_empty()
    {
        return Ok(());
    }
    fn patch(entry: &mut Map<String, Value>, fields: Map<String, Value>) {
        for (key, value) in fields {
            if value.is_null() {
                entry.remove(&key);
            } else {
                entry.insert(key, value);
            }
        }
    }
    fn patch_thinking(entry: &mut Map<String, Value>, fields: ThinkingChanges) -> Result<(), String> {
        let map = entry
            .entry("thinkingLevelMap")
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
            .ok_or_else(|| tr!("errors.models_json_invalid", error = "thinkingLevelMap"))?;
        for (level, choice) in fields {
            match choice {
                Some(value) => { map.insert(level, value); }
                None => { map.remove(&level); }
            }
        }
        if map.is_empty() {
            entry.remove("thinkingLevelMap");
        }
        Ok(())
    }
    let mut entry = providers
        .get(id)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    patch(&mut entry, changes.fields);
    if let Some(model_ids) = changes.model_ids {
        if model_ids.is_empty() {
            entry.remove("models");
        } else {
            let existing = entry.get("models").and_then(Value::as_array);
            let models = model_ids
                .into_iter()
                .map(|id| {
                    existing
                        .and_then(|models| {
                            models.iter().find(|model| {
                                model.get("id").and_then(Value::as_str) == Some(id.as_str())
                            })
                        })
                        .cloned()
                        .unwrap_or_else(|| serde_json::json!({ "id": id }))
                })
                .collect();
            entry.insert("models".into(), Value::Array(models));
        }
    }
    let mut model_thinking = changes.model_thinking;
    if let Some(models) = entry.get_mut("models").and_then(Value::as_array_mut) {
        for model in models.iter_mut().filter_map(Value::as_object_mut) {
            let Some(id) = model.get("id").and_then(Value::as_str) else {
                continue;
            };
            let fields = changes.models.get(id);
            let thinking = model_thinking.remove(id);
            if let Some(fields) = fields {
                patch(model, fields.clone());
            }
            if let Some(thinking) = thinking {
                patch_thinking(model, thinking)?;
            }
        }
    }
    let mut override_thinking = changes.override_thinking;
    let mut override_fields = changes.overrides;
    if !override_fields.is_empty() || !override_thinking.is_empty() {
        let overrides = entry
            .entry("modelOverrides")
            .or_insert_with(|| Value::Object(Map::new()));
        let overrides = overrides
            .as_object_mut()
            .ok_or_else(|| tr!("errors.models_json_invalid", error = "modelOverrides"))?;
        let ids: std::collections::BTreeSet<_> = override_fields
            .keys()
            .chain(override_thinking.keys())
            .cloned()
            .collect();
        for id in ids {
            let model = overrides
                .entry(id.clone())
                .or_insert_with(|| Value::Object(Map::new()))
                .as_object_mut()
                .ok_or_else(|| tr!("errors.models_json_invalid", error = "modelOverrides"))?;
            if let Some(fields) = override_fields.remove(&id) {
                patch(model, fields);
            }
            if let Some(thinking) = override_thinking.remove(&id) {
                patch_thinking(model, thinking)?;
            }
            if model.is_empty() {
                overrides.remove(&id);
            }
        }
        if overrides.is_empty() {
            entry.remove("modelOverrides");
        }
    }

    for (old, new) in changes.model_renames {
        let models = entry
            .get_mut("models")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| invalid_model_id(&old))?;
        if models.iter().any(|model| model.get("id").and_then(Value::as_str) == Some(&new)) {
            return Err(invalid_model_id(&new));
        }
        let model = models
            .iter_mut()
            .find(|model| model.get("id").and_then(Value::as_str) == Some(&old))
            .and_then(Value::as_object_mut)
            .ok_or_else(|| invalid_model_id(&old))?;
        model.insert("id".into(), Value::String(new.clone()));
        if let Some(overrides) = entry.get_mut("modelOverrides") {
            let overrides = overrides
                .as_object_mut()
                .ok_or_else(|| tr!("errors.models_json_invalid", error = "modelOverrides"))?;
            if overrides.contains_key(&new) {
                return Err(invalid_model_id(&new));
            }
            if let Some(fields) = overrides.remove(&old) {
                overrides.insert(new, fields);
            }
        }
    }

    if !entry.is_empty() {
        validate_provider_entry(id, &entry)?;
    }
    if entry.is_empty() {
        // Nothing left to say about this provider — drop the key rather than
        // leaving an empty object behind.
        providers.remove(id);
    } else {
        providers.insert(id.to_string(), Value::Object(entry));
    }
    write_root_at(path, &root)
}

pub(crate) fn valid_model_id(id: &str) -> bool {
    let trimmed = id.trim();
    !trimmed.is_empty() && !trimmed.chars().any(char::is_control)
}

pub(crate) fn invalid_model_id(id: &str) -> String {
    tr!("settings.provider_model_invalid", id = id, field = tr!("settings.provider_model_id"))
}

fn validate_provider_entry(id: &str, entry: &Map<String, Value>) -> Result<(), String> {
    let has_text = |value: Option<&Value>| value.and_then(Value::as_str).is_some_and(|s| !s.is_empty());
    let has_url = has_text(entry.get("baseUrl"));
    let models = entry.get("models").and_then(Value::as_array);
    if entry.contains_key("oauth") && !has_url {
        return Err(tr!("settings.base_url_required"));
    }
    if !has_url
        && !has_text(entry.get("apiKey"))
        && !["headers", "compat", "oauth", "authHeader"].iter().any(|key| entry.contains_key(*key))
        && models.is_none_or(Vec::is_empty)
        && entry.get("modelOverrides").and_then(Value::as_object).is_none_or(Map::is_empty)
    {
        return Err(tr!("settings.provider_config_required"));
    }
    // Pi resolves definitions before extension models. Only the built-in
    // catalog can supply an endpoint to a definition in models.json.
    if builtin(id).is_none() {
        for model in models.into_iter().flatten() {
            if !has_url && !has_text(model.get("baseUrl")) {
                return Err(tr!("settings.base_url_required"));
            }
            if !has_text(entry.get("api")) && !has_text(model.get("api")) {
                return Err(tr!("settings.provider_api_required"));
            }
        }
    }
    Ok(())
}

/// Remove a provider entry. Removing a built-in override restores pi's own
/// defaults; removing a custom provider drops it entirely.
pub(crate) fn remove_provider(id: &str) -> Result<(), String> {
    remove_provider_at(&models_json_path(), id)
}

fn remove_provider_at(path: &Path, id: &str) -> Result<(), String> {
    let mut root = read_root_at(path)?;
    let Some(providers) = root
        .as_object_mut()
        .and_then(|root| root.get_mut("providers"))
        .and_then(Value::as_object_mut)
    else {
        return Ok(());
    };
    providers.remove(id);
    write_root_at(path, &root)
}

/// Read the whole file as a JSON object, defaulting to `{"providers": {}}`.
fn read_root_at(path: &Path) -> Result<Value, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(serde_json::json!({ "providers": {} }));
        }
        Err(err) => {
            return Err(tr!(
                "errors.could_not_read",
                path = path.display().to_string(),
                error = err
            ))
        }
    };
    if raw.trim().is_empty() {
        return Ok(serde_json::json!({ "providers": {} }));
    }
    match serde_json::from_str::<Value>(&raw) {
        Ok(value @ Value::Object(_)) => Ok(value),
        Ok(_) => Err(tr!("providers.models_json_not_object")),
        Err(err) => Err(tr!("errors.models_json_invalid", error = err)),
    }
}

/// Pretty-print and atomically replace the file (temp + rename), so a crash
/// mid-write can never leave a truncated config behind.
///
/// Written owner-only, because this file holds provider `apiKey` values as well
/// as addresses: the Providers editor stores them here, not in `auth.json`, and
/// a config file that the process umask left at `0644` would expose them to
/// every other account on the machine.
fn write_root_at(path: &Path, root: &Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| {
            tr!(
                "errors.could_not_create",
                path = parent.display().to_string(),
                error = err
            )
        })?;
    }
    let pretty = serde_json::to_string_pretty(root)
        .map_err(|err| tr!("errors.could_not_serialize_models_json", error = err))?;
    write_atomic_secure(path, &format!("{pretty}\n"), |err| {
        tr!(
            "errors.could_not_write",
            path = path.display().to_string(),
            error = err
        )
    })
}

/// Write `contents` to a fresh temp file beside `path` with `0600` permissions,
/// then rename it into place.
///
/// `create_new` means the temp file is created rather than truncated, so a
/// symlink planted at that path — by another local user, or by a repository that
/// contains one — cannot redirect the write. The mode is set before the rename,
/// so the secret is never briefly readable under the process umask.
fn write_atomic_secure(
    path: &Path,
    contents: &str,
    on_error: impl Fn(std::io::Error) -> String,
) -> Result<(), String> {
    /// Distinguishes concurrent writers inside one process.
    static TEMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "models.json".into());
    let seq = TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let temp = parent.join(format!(
        ".{file_name}.orbit-{}-{seq}.tmp",
        std::process::id()
    ));
    let result = (|| -> Result<(), String> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(&on_error)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))
                .map_err(&on_error)?;
        }
        use std::io::Write;
        file.write_all(contents.as_bytes()).map_err(&on_error)?;
        drop(file);
        std::fs::rename(&temp, path).map_err(&on_error)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// `~/.pi/agent/auth.json`, pi's credential store (0600).
pub(crate) fn auth_path() -> PathBuf {
    crate::platform::home_dir()
        .join(".pi")
        .join("agent")
        .join("auth.json")
}

/// A provider pi ships with, independent of whether it is authenticated.
/// Mirrors `builtinProviders()` in `@earendil-works/pi-ai` plus the docs'
/// env-var / OAuth table, so Orbit can list every provider individually.
pub(crate) struct BuiltinProvider {
    pub(crate) id: &'static str,
    pub(crate) name: &'static str,
    /// Environment variable pi reads for an API key ("" when OAuth-only).
    pub(crate) env_var: &'static str,
    /// Storing an API key in `auth.json` works for this provider.
    pub(crate) api_key: bool,
    /// `/login <id>` offers a subscription/OAuth flow.
    pub(crate) oauth: bool,
    /// Extra setup the key alone does not cover ("" when none).
    pub(crate) note: &'static str,
}

/// Every built-in provider, in the order the pi docs list them.
pub(crate) const BUILTIN_PROVIDERS: &[BuiltinProvider] = &[
    BuiltinProvider { id: "anthropic", name: "Anthropic", env_var: "ANTHROPIC_API_KEY", api_key: true, oauth: true, note: "" },
    BuiltinProvider { id: "openai", name: "OpenAI", env_var: "OPENAI_API_KEY", api_key: true, oauth: false, note: "" },
    BuiltinProvider { id: "openai-codex", name: "ChatGPT (Codex)", env_var: "", api_key: false, oauth: true, note: "ChatGPT Plus/Pro subscription." },
    BuiltinProvider { id: "github-copilot", name: "GitHub Copilot", env_var: "COPILOT_GITHUB_TOKEN", api_key: true, oauth: true, note: "" },
    BuiltinProvider { id: "xai", name: "xAI", env_var: "XAI_API_KEY", api_key: true, oauth: true, note: "" },
    BuiltinProvider { id: "openrouter", name: "OpenRouter", env_var: "OPENROUTER_API_KEY", api_key: true, oauth: true, note: "" },
    BuiltinProvider { id: "radius", name: "Radius", env_var: "RADIUS_API_KEY", api_key: true, oauth: true, note: "" },
    BuiltinProvider { id: "kimi-coding", name: "Kimi For Coding", env_var: "KIMI_API_KEY", api_key: true, oauth: true, note: "" },
    BuiltinProvider { id: "ant-ling", name: "Ant Ling", env_var: "ANT_LING_API_KEY", api_key: true, oauth: false, note: "" },
    BuiltinProvider { id: "azure-openai-responses", name: "Azure OpenAI", env_var: "AZURE_OPENAI_API_KEY", api_key: true, oauth: false, note: "Also needs AZURE_OPENAI_BASE_URL or AZURE_OPENAI_RESOURCE_NAME." },
    BuiltinProvider { id: "deepseek", name: "DeepSeek", env_var: "DEEPSEEK_API_KEY", api_key: true, oauth: false, note: "" },
    BuiltinProvider { id: "nvidia", name: "NVIDIA NIM", env_var: "NVIDIA_API_KEY", api_key: true, oauth: false, note: "" },
    BuiltinProvider { id: "google", name: "Google Gemini", env_var: "GEMINI_API_KEY", api_key: true, oauth: false, note: "" },
    BuiltinProvider { id: "google-vertex", name: "Google Vertex", env_var: "GOOGLE_CLOUD_API_KEY", api_key: true, oauth: false, note: "Or Application Default Credentials plus GOOGLE_CLOUD_PROJECT and GOOGLE_CLOUD_LOCATION." },
    BuiltinProvider { id: "amazon-bedrock", name: "Amazon Bedrock", env_var: "AWS_BEARER_TOKEN_BEDROCK", api_key: true, oauth: false, note: "Or ambient AWS credentials (profile, IAM keys, SSO)." },
    BuiltinProvider { id: "mistral", name: "Mistral", env_var: "MISTRAL_API_KEY", api_key: true, oauth: false, note: "" },
    BuiltinProvider { id: "groq", name: "Groq", env_var: "GROQ_API_KEY", api_key: true, oauth: false, note: "" },
    BuiltinProvider { id: "cerebras", name: "Cerebras", env_var: "CEREBRAS_API_KEY", api_key: true, oauth: false, note: "" },
    BuiltinProvider { id: "cloudflare-ai-gateway", name: "Cloudflare AI Gateway", env_var: "CLOUDFLARE_API_KEY", api_key: true, oauth: false, note: "Also needs CLOUDFLARE_ACCOUNT_ID and CLOUDFLARE_GATEWAY_ID." },
    BuiltinProvider { id: "cloudflare-workers-ai", name: "Cloudflare Workers AI", env_var: "CLOUDFLARE_API_KEY", api_key: true, oauth: false, note: "Also needs CLOUDFLARE_ACCOUNT_ID." },
    BuiltinProvider { id: "vercel-ai-gateway", name: "Vercel AI Gateway", env_var: "AI_GATEWAY_API_KEY", api_key: true, oauth: false, note: "" },
    BuiltinProvider { id: "zai", name: "ZAI Coding Plan (Global)", env_var: "ZAI_API_KEY", api_key: true, oauth: false, note: "" },
    BuiltinProvider { id: "zai-coding-cn", name: "ZAI Coding Plan (China)", env_var: "ZAI_CODING_CN_API_KEY", api_key: true, oauth: false, note: "" },
    BuiltinProvider { id: "opencode", name: "OpenCode Zen", env_var: "OPENCODE_API_KEY", api_key: true, oauth: false, note: "" },
    BuiltinProvider { id: "opencode-go", name: "OpenCode Go", env_var: "OPENCODE_API_KEY", api_key: true, oauth: false, note: "" },
    BuiltinProvider { id: "huggingface", name: "Hugging Face", env_var: "HF_TOKEN", api_key: true, oauth: false, note: "" },
    BuiltinProvider { id: "fireworks", name: "Fireworks", env_var: "FIREWORKS_API_KEY", api_key: true, oauth: false, note: "" },
    BuiltinProvider { id: "together", name: "Together AI", env_var: "TOGETHER_API_KEY", api_key: true, oauth: false, note: "" },
    BuiltinProvider { id: "baseten", name: "Baseten", env_var: "BASETEN_API_KEY", api_key: true, oauth: false, note: "" },
    BuiltinProvider { id: "minimax", name: "MiniMax", env_var: "MINIMAX_API_KEY", api_key: true, oauth: false, note: "" },
    BuiltinProvider { id: "minimax-cn", name: "MiniMax (China)", env_var: "MINIMAX_CN_API_KEY", api_key: true, oauth: false, note: "" },
    BuiltinProvider { id: "moonshotai", name: "Moonshot AI", env_var: "MOONSHOT_API_KEY", api_key: true, oauth: false, note: "" },
    BuiltinProvider { id: "moonshotai-cn", name: "Moonshot AI (China)", env_var: "MOONSHOT_API_KEY", api_key: true, oauth: false, note: "" },
    BuiltinProvider { id: "qwen-token-plan", name: "Qwen Token Plan", env_var: "QWEN_TOKEN_PLAN_API_KEY", api_key: true, oauth: false, note: "" },
    BuiltinProvider { id: "qwen-token-plan-individual", name: "Qwen Token Plan (Individual)", env_var: "QWEN_TOKEN_PLAN_API_KEY", api_key: true, oauth: false, note: "" },
    BuiltinProvider { id: "qwen-token-plan-cn", name: "Qwen Token Plan (China)", env_var: "QWEN_TOKEN_PLAN_CN_API_KEY", api_key: true, oauth: false, note: "" },
    BuiltinProvider { id: "xiaomi", name: "Xiaomi MiMo", env_var: "XIAOMI_API_KEY", api_key: true, oauth: false, note: "" },
    BuiltinProvider { id: "xiaomi-token-plan-cn", name: "Xiaomi MiMo Token Plan (China)", env_var: "XIAOMI_TOKEN_PLAN_CN_API_KEY", api_key: true, oauth: false, note: "" },
    BuiltinProvider { id: "xiaomi-token-plan-ams", name: "Xiaomi MiMo Token Plan (Amsterdam)", env_var: "XIAOMI_TOKEN_PLAN_AMS_API_KEY", api_key: true, oauth: false, note: "" },
    BuiltinProvider { id: "xiaomi-token-plan-sgp", name: "Xiaomi MiMo Token Plan (Singapore)", env_var: "XIAOMI_TOKEN_PLAN_SGP_API_KEY", api_key: true, oauth: false, note: "" },
];

/// Look up a built-in provider by id.
pub(crate) fn builtin(id: &str) -> Option<&'static BuiltinProvider> {
    BUILTIN_PROVIDERS.iter().find(|provider| provider.id == id)
}

/// Built-in catalog size per provider, read from pi's bundled model data.
///
/// pi's CLI and RPC only expose *configured* models, so this is the only way
/// to show what an unauthenticated provider would offer. Discovery is
/// best-effort: a missing or relocated package degrades to an empty map and
/// the card simply omits the catalog count.
static BUILTIN_CATALOG_COUNTS: OnceLock<HashMap<String, usize>> = OnceLock::new();

/// Lazily read (once) the built-in catalog counts. Safe to call from any
/// thread; the first call does the file IO.
pub(crate) fn builtin_catalog_counts() -> &'static HashMap<String, usize> {
    BUILTIN_CATALOG_COUNTS.get_or_init(|| {
        pi_ai_data_dir()
            .and_then(|dir| read_catalog_counts(&dir))
            .unwrap_or_default()
    })
}

/// Locate `@earendil-works/pi-ai/dist/providers/data` by walking up the
/// install tree of the resolved `pi` binary. Works for npm/yarn/pnpm layouts
/// because the walk checks every ancestor's `node_modules`.
fn pi_ai_data_dir() -> Option<PathBuf> {
    let canonical = std::fs::canonicalize(orbit_rpc::pi_binary()).ok()?;
    for ancestor in canonical.ancestors() {
        let candidate = ancestor
            .join("node_modules")
            .join("@earendil-works")
            .join("pi-ai")
            .join("dist")
            .join("providers")
            .join("data");
        if candidate.is_dir() {
            return Some(candidate);
        }
    }
    None
}

/// Extra setup guidance for providers whose key alone isn't enough. Sourced
/// from the curated table; `""` when there is nothing to add.
pub(crate) fn provider_note(id: &str) -> &'static str {
    builtin(id).map(|provider| provider.note).unwrap_or("")
}

/// Translate a provider note for display. The curated table stores English
/// copy; this maps each note to its localized string.
pub(crate) fn localize_note(note: &str) -> String {
    match note {
        "" => String::new(),
        "ChatGPT Plus/Pro subscription." => tr!("providers.note_chatgpt_codex"),
        "Also needs AZURE_OPENAI_BASE_URL or AZURE_OPENAI_RESOURCE_NAME." => {
            tr!("providers.note_azure_openai")
        }
        "Or Application Default Credentials plus GOOGLE_CLOUD_PROJECT and GOOGLE_CLOUD_LOCATION." => {
            tr!("providers.note_google_vertex")
        }
        "Or ambient AWS credentials (profile, IAM keys, SSO)." => {
            tr!("providers.note_amazon_bedrock")
        }
        "Also needs CLOUDFLARE_ACCOUNT_ID and CLOUDFLARE_GATEWAY_ID." => {
            tr!("providers.note_cloudflare_gateway")
        }
        "Also needs CLOUDFLARE_ACCOUNT_ID." => tr!("providers.note_cloudflare_workers_ai"),
        other => other.to_string(),
    }
}

/// Provider metadata introspected from pi-ai — authoritative, so Orbit does
/// not need a hardcoded table to stay current with pi releases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DynamicProvider {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) oauth: bool,
    pub(crate) api_key: bool,
    pub(crate) env_vars: Vec<String>,
}

static DYNAMIC_PROVIDERS: OnceLock<Option<Vec<DynamicProvider>>> = OnceLock::new();

/// Introspect pi's built-in providers by running a tiny node script against
/// `@earendil-works/pi-ai`. `None` when node or the package can't be found;
/// callers fall back to [`BUILTIN_PROVIDERS`]. Safe to call from any thread.
pub(crate) fn dynamic_providers() -> Option<&'static [DynamicProvider]> {
    DYNAMIC_PROVIDERS
        .get_or_init(|| {
            let data_dir = pi_ai_data_dir()?;
            // data → providers → dist → pi-ai → @earendil-works → node_modules
            // → the package whose node_modules resolves the bare specifier.
            let env_keys = data_dir.parent()?.parent()?.join("env-api-keys.js");
            let package_dir = data_dir.ancestors().nth(6)?.to_path_buf();
            let node = node_binary()?;
            run_introspection(&node, &package_dir, &env_keys)
        })
        .as_deref()
}

/// The `node` executable, from PATH then the usual install dirs (a bundled
/// `.app` launches with a minimal PATH). Shared with the RPC-patch runner.
pub(crate) fn node_binary() -> Option<String> {
    let name = if cfg!(windows) { "node.exe" } else { "node" };
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate.to_string_lossy().into_owned());
            }
        }
    }
    for dir in [
        "/opt/homebrew/bin",
        "/usr/local/bin",
        "/opt/local/bin",
        "/usr/bin",
        "/bin",
    ] {
        let candidate = Path::new(dir).join(name);
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

/// Reads `builtinProviders()` and reports id / name / OAuth / API-key support
/// plus the env vars each provider reads. `findEnvKeys` is fed a proxy that
/// answers every name, which makes it return the full candidate list rather
/// than only the variables currently set.
const INTROSPECT_SCRIPT: &str = r#"
import { builtinProviders } from '@earendil-works/pi-ai/providers/all';
import { pathToFileURL } from 'node:url';
let findEnvKeys = () => undefined;
try {
  const mod = await import(pathToFileURL(process.env.PI_AI_ENV_KEYS).href);
  if (typeof mod.findEnvKeys === 'function') findEnvKeys = mod.findEnvKeys;
} catch {}
const anyEnv = new Proxy({}, { get: (_, k) => (typeof k === 'string' ? 'x' : undefined) });
const out = builtinProviders().map((p) => ({
  id: p.id,
  name: p.name ?? p.id,
  oauth: !!(p.auth && p.auth.oauth),
  apiKey: !!(p.auth && p.auth.apiKey),
  envVars: findEnvKeys(p.id, anyEnv) ?? [],
}));
console.log(JSON.stringify(out));
"#;

fn run_introspection(
    node: &str,
    package_dir: &Path,
    env_keys: &Path,
) -> Option<Vec<DynamicProvider>> {
    let mut command = std::process::Command::new(node);
    command
        .arg("--input-type=module")
        .arg("-e")
        .arg(INTROSPECT_SCRIPT)
        .current_dir(package_dir)
        .env("PI_AI_ENV_KEYS", env_keys);
    orbit_rpc::hide_console(&mut command);
    let output = command.output().ok()?;
    if !output.status.success() {
        return None;
    }
    parse_dynamic(std::str::from_utf8(&output.stdout).ok()?)
}

/// Parse the introspection JSON into providers (empty/absent → `None`).
fn parse_dynamic(raw: &str) -> Option<Vec<DynamicProvider>> {
    let value: Value = serde_json::from_str(raw.trim()).ok()?;
    let items = value.as_array()?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let id = item.get("id").and_then(Value::as_str)?;
        out.push(DynamicProvider {
            id: id.to_string(),
            name: item
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(id)
                .to_string(),
            oauth: item.get("oauth").and_then(Value::as_bool).unwrap_or(false),
            api_key: item.get("apiKey").and_then(Value::as_bool).unwrap_or(false),
            env_vars: item
                .get("envVars")
                .and_then(Value::as_array)
                .map(|vars| {
                    vars.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default(),
        });
    }
    (!out.is_empty()).then_some(out)
}

/// Count models in each `<provider>.json` catalog. The files are shaped
/// `{ "<api>": { "<modelId>": {…} } }`, so the count is the sum of the inner
/// objects' lengths (a provider may speak more than one API).
fn read_catalog_counts(dir: &Path) -> Option<HashMap<String, usize>> {
    let mut out = HashMap::new();
    for entry in std::fs::read_dir(dir).ok()? {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Some(id) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let count: usize = value
            .as_object()
            .map(|apis| {
                apis.values()
                    .filter_map(|api| api.as_object().map(|models| models.len()))
                    .sum()
            })
            .unwrap_or(0);
        if count > 0 {
            out.insert(id.to_string(), count);
        }
    }
    Some(out)
}

/// Credential kind stored for a provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AuthKind {
    ApiKey,
    OAuth,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ProviderAuth {
    pub(crate) kind: AuthKind,
}

/// Read `auth.json` into provider id → credential kind. A missing file is an
/// empty map; malformed JSON is surfaced so the page can warn.
pub(crate) fn read_auth() -> Result<HashMap<String, ProviderAuth>, String> {
    read_auth_at(&auth_path())
}

pub(crate) fn read_auth_at(path: &Path) -> Result<HashMap<String, ProviderAuth>, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(HashMap::new()),
        Err(err) => {
            return Err(tr!(
                "errors.could_not_read",
                path = path.display().to_string(),
                error = err
            ))
        }
    };
    if raw.trim().is_empty() {
        return Ok(HashMap::new());
    }
    let root: Value =
        serde_json::from_str(&raw).map_err(|err| tr!("errors.auth_json_invalid", error = err))?;
    let Some(entries) = root.as_object() else {
        return Ok(HashMap::new());
    };
    let mut out = HashMap::new();
    for (id, entry) in entries {
        let Some(entry) = entry.as_object() else {
            continue;
        };
        let kind = match entry.get("type").and_then(Value::as_str) {
            Some("oauth") => AuthKind::OAuth,
            Some("api_key") => AuthKind::ApiKey,
            // Older/partial entries: infer from the fields present.
            _ if entry.contains_key("refresh") || entry.contains_key("access") => AuthKind::OAuth,
            _ if entry.contains_key("key") => AuthKind::ApiKey,
            _ => continue,
        };
        out.insert(id.clone(), ProviderAuth { kind });
    }
    Ok(out)
}

/// Store an API key for `id` in `auth.json`, preserving every other entry.
/// The file is written atomically with `0600` permissions.
pub(crate) fn write_api_key(id: &str, key: &str) -> Result<(), String> {
    write_api_key_at(&auth_path(), id, key)
}

fn write_api_key_at(path: &Path, id: &str, key: &str) -> Result<(), String> {
    let id = id.trim();
    let key = key.trim();
    if id.is_empty() {
        return Err(tr!("settings.provider_id_required"));
    }
    if key.is_empty() {
        return Err(tr!("providers.api_key_required"));
    }
    let mut root = read_auth_root_at(path)?;
    let entries = root
        .as_object_mut()
        .ok_or_else(|| tr!("providers.auth_json_not_object"))?;
    let mut entry = Map::new();
    entry.insert("type".into(), Value::String("api_key".into()));
    entry.insert("key".into(), Value::String(key.to_string()));
    entries.insert(id.to_string(), Value::Object(entry));
    write_json_secure(path, &root)
}

/// This Mac's stored API key for `id`, for **Use this Mac's key** on a remote
/// host. Only a literal `api_key` entry qualifies: an OAuth credential is
/// never copied (providers rotate refresh tokens, so two machines sharing one
/// sign each other out), and a `!command` key names a secret manager that
/// exists on this machine, not the host.
pub(crate) fn local_api_key(id: &str) -> Option<String> {
    let root = read_auth_root_at(&auth_path()).ok()?;
    let entry = root.get(id)?.as_object()?;
    if entry.get("type").and_then(Value::as_str) != Some("api_key") {
        return None;
    }
    let key = entry.get("key").and_then(Value::as_str)?.trim();
    (!key.is_empty() && !key.starts_with('!')).then(|| key.to_string())
}

/// Remove a provider's stored credential (sign out).
pub(crate) fn remove_auth(id: &str) -> Result<(), String> {
    remove_auth_at(&auth_path(), id)
}

pub(crate) fn remove_auth_at(path: &Path, id: &str) -> Result<(), String> {
    let mut root = read_auth_root_at(path)?;
    if let Some(entries) = root.as_object_mut() {
        entries.remove(id);
    }
    write_json_secure(path, &root)
}

/// Add `value` as `id`'s credential unless `id` already has one. Used to move
/// a credential under a new provider id without ever overwriting a live one;
/// `Ok(false)` means an entry was already there.
pub(crate) fn insert_auth_entry_at(path: &Path, id: &str, value: Value) -> Result<bool, String> {
    let mut root = read_auth_root_at(path)?;
    let entries = root
        .as_object_mut()
        .ok_or_else(|| tr!("providers.auth_json_not_object"))?;
    if entries.contains_key(id) {
        return Ok(false);
    }
    entries.insert(id.to_string(), value);
    write_json_secure(path, &root)?;
    Ok(true)
}

fn read_auth_root_at(path: &Path) -> Result<Value, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(serde_json::json!({}));
        }
        Err(err) => {
            return Err(tr!(
                "errors.could_not_read",
                path = path.display().to_string(),
                error = err
            ))
        }
    };
    if raw.trim().is_empty() {
        return Ok(serde_json::json!({}));
    }
    match serde_json::from_str::<Value>(&raw) {
        Ok(value @ Value::Object(_)) => Ok(value),
        Ok(_) => Err(tr!("providers.auth_json_not_object")),
        Err(err) => Err(tr!("errors.auth_json_invalid", error = err)),
    }
}

/// Atomic write with owner-only permissions (matching pi's own `0600`).
fn write_json_secure(path: &Path, root: &Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| {
            tr!(
                "errors.could_not_create",
                path = parent.display().to_string(),
                error = err
            )
        })?;
    }
    let pretty = serde_json::to_string_pretty(root)
        .map_err(|err| tr!("errors.could_not_serialize_auth_json", error = err))?;
    write_atomic_secure(path, &format!("{pretty}\n"), |err| {
        tr!(
            "errors.could_not_write",
            path = path.display().to_string(),
            error = err
        )
    })
}

/// Human label for a provider id (`amazon-bedrock` → `Amazon Bedrock`), with
/// the handful of brands that don't title-case cleanly spelled out.
pub(crate) fn provider_display_name(id: &str) -> String {
    // An extra account of a provider (`openai-codex~work`): the provider's own
    // name and the account's.
    if let Some((base, slug)) = crate::provider_accounts::split_alias(id) {
        let label = crate::provider_accounts::alias_label(id).unwrap_or_else(|| slug.to_string());
        return format!("{} · {label}", provider_display_name(base));
    }
    if let Some(provider) = builtin(id) {
        return provider.name.to_string();
    }
    let known = match id {
        "openai" => "OpenAI",
        "openai-codex" => "OpenAI Codex",
        "xai" => "xAI",
        "zai" => "Z.ai",
        "zai-coding-cn" => "Z.ai Coding (CN)",
        "moonshotai" => "Moonshot AI",
        "moonshotai-cn" => "Moonshot AI (CN)",
        "minimax" => "MiniMax",
        "minimax-cn" => "MiniMax (CN)",
        "nvidia" => "NVIDIA",
        "ollama" => "Ollama",
        "ollama-cloud" => "Ollama Cloud",
        "github-copilot" => "GitHub Copilot",
        "cloudflare-ai-gateway" => "Cloudflare AI Gateway",
        "cloudflare-workers-ai" => "Cloudflare Workers AI",
        "amazon-bedrock" => "Amazon Bedrock",
        "azure-openai-responses" => "Azure OpenAI",
        "google-vertex" => "Google Vertex",
        "vercel-ai-gateway" => "Vercel AI Gateway",
        "kimi-coding" => "Kimi Coding",
        "opencode" => "opencode",
        "opencode-go" => "opencode Go",
        "ant-ling" => "Ant Ling",
        "baseten" => "Baseten",
        "cerebras" => "Cerebras",
        "deepseek" => "DeepSeek",
        "fireworks" => "Fireworks",
        "google" => "Google",
        "groq" => "Groq",
        "huggingface" => "Hugging Face",
        "mistral" => "Mistral",
        "openrouter" => "OpenRouter",
        "together" => "Together",
        "xiaomi" => "Xiaomi",
        _ => "",
    };
    if !known.is_empty() {
        return known.to_string();
    }
    id.split(['-', '_'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The id a shared surface speaks for when `provider` names a sibling of
/// another provider id. Ollama Cloud's third-party provider id and the local
/// `ollama` id resolve the same [ollama.com](http://ollama.com) account, so a
/// per-account surface (the usage popover) must key on one of them.
///
/// `None` means the id is its own account. Only true aliases belong here; a
/// provider that merely resembles another keeps its own identity.
pub(crate) fn provider_alias(provider: &str) -> Option<&'static str> {
    Some(match provider {
        "ollama-cloud" => "ollama",
        _ => return None,
    })
}

/// Brand ink for a provider's mark, as `(dark, light)` hex — the same
/// per-mode shape as `mentions::file_type_badge`, so identity color reads on
/// both canvases.
///
/// `None` means the brand *is* ink, not hue — OpenAI's wordmark, Ollama,
/// opencode, xAI, Vercel, llama.cpp, and the rest — and the caller keeps its
/// neutral. Marks are monochrome SVGs (GPUI rasterizes them as a single-color
/// mask), so this is a tint, not a multi-color logo; only the identity hue
/// comes through.
pub(crate) fn provider_brand(provider: &str) -> Option<(u32, u32)> {
    // The catalog-index filename is not a real provider id; Ollama Cloud
    // shares Ollama's mark through the alias table above.
    let provider = match provider_alias(provider) {
        Some(alias) => alias,
        None if provider == ".manifest" => "manifest",
        None => provider,
    };
    Some(match provider {
        "amazon-bedrock" => (0xFF9900, 0xC77700),
        "ant-ling" => (0x1677FF, 0x0E5FCC),
        "anthropic" => (0xD97757, 0xB55035),
        "azure-openai-responses" => (0x0078D4, 0x005A9E),
        "baseten" => (0x16A34A, 0x128040),
        "cerebras" => (0xF15A29, 0xC7461C),
        "cloudflare-ai-gateway" | "cloudflare-workers-ai" => (0xF38020, 0xC25E00),
        "deepseek" => (0x4D6BFE, 0x3A52C9),
        "fireworks" => (0x8B5CF6, 0x6D28D9),
        "google" | "google-vertex" => (0x4285F4, 0x1A73E8),
        "groq" => (0xF55036, 0xC93A22),
        "huggingface" => (0xFFD21E, 0xA87800),
        "kimi-coding" | "moonshotai" | "moonshotai-cn" => (0x3D5AFE, 0x2E45C9),
        "minimax" | "minimax-cn" => (0xFF4D4F, 0xCC3B3D),
        "mistral" => (0xFA520F, 0xC63D00),
        "nvidia" => (0x76B900, 0x5A8C00),
        "openrouter" => (0x6467F2, 0x5053C9),
        "qwen-token-plan" | "qwen-token-plan-cn" | "qwen-token-plan-individual" => {
            (0x615CED, 0x4E49C9)
        }
        "together" => (0x0F6FFF, 0x0B57CC),
        "xiaomi" | "xiaomi-token-plan-ams" | "xiaomi-token-plan-cn" | "xiaomi-token-plan-sgp" => {
            (0xFF6900, 0xCC5400)
        }
        "zai" | "zai-coding-cn" => (0x3B5BFF, 0x2A43CC),
        _ => return None,
    })
}

/// The model-list endpoint for a custom provider's API family (#131), when
/// Orbit knows how to ask: OpenAI-compatible servers (OpenAI, OpenRouter,
/// Ollama, LM Studio, vLLM, Mistral) and Anthropic all answer `GET
/// {base}/models` with `{"data": [{"id": …}, …]}`. Other families have their
/// own catalogs and return `None`.
pub(crate) fn models_endpoint(base_url: &str, api: &str) -> Option<String> {
    let base = base_url.trim().trim_end_matches('/');
    if !(base.starts_with("http://") || base.starts_with("https://")) {
        return None;
    }
    matches!(
        api,
        "openai-completions" | "openai-responses" | "mistral-conversations" | "anthropic-messages"
    )
    .then(|| format!("{base}/models"))
}

/// Model ids from a `/models` response, in the server's order, deduplicated.
pub(crate) fn parse_model_ids(body: &Value) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    let entries = body
        .get("data")
        .or_else(|| body.get("models"))
        .and_then(Value::as_array);
    for entry in entries.into_iter().flatten() {
        let id = entry
            .get("id")
            .or_else(|| entry.get("name"))
            .and_then(Value::as_str)
            .map(str::trim);
        if let Some(id) = id.filter(|id| !id.is_empty()) {
            if !ids.iter().any(|known| known == id) {
                ids.push(id.to_string());
            }
        }
    }
    ids
}

/// One ID per line so punctuation belongs to the ID. Quote only IDs whose
/// whitespace or leading quote would otherwise make the display ambiguous.
pub(crate) fn format_editor_model_ids(ids: &[String]) -> String {
    ids.iter()
        .map(|id| {
            if id.trim() != id || id.contains(['\r', '\n']) || id.starts_with('"') {
                Value::String(id.clone()).to_string()
            } else {
                id.clone()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn editor_model_ids(existing: &str) -> Vec<String> {
    existing
        .lines()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(|id| {
            if id.starts_with('"') {
                if let Ok(decoded) = serde_json::from_str::<String>(id) {
                    return decoded;
                }
            }
            id.to_owned()
        })
        .collect()
}

/// Drop a configured model at the target’s index, preserving every ID verbatim.
pub(crate) fn reorder_editor_model_ids(ids: &mut Vec<String>, source: &str, target: &str) -> bool {
    if source == target {
        return false;
    }
    let Some(from) = ids.iter().position(|id| id == source) else {
        return false;
    };
    let Some(to) = ids.iter().position(|id| id == target) else {
        return false;
    };
    let model = ids.remove(from);
    ids.insert(to, model);
    true
}

pub(crate) fn merge_model_ids(mut ids: Vec<String>, fetched: &[String]) -> Vec<String> {
    for id in fetched {
        if !ids.contains(id) {
            ids.push(id.clone());
        }
    }
    ids
}

/// Ask a custom provider for its model list. Blocking: run it off the UI
/// thread. Only called from the editor's explicit **Fetch models** action,
/// and only against the base URL the user typed, with the key they typed.
pub(crate) fn fetch_model_ids(
    url: &str,
    api: &str,
    key: Option<&str>,
) -> Result<Vec<String>, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|err| err.to_string())?;
    let mut request = client
        .get(url)
        .header("User-Agent", concat!("Orbit/", env!("CARGO_PKG_VERSION")));
    if let Some(key) = key
        .map(str::trim)
        .filter(|key| !key.is_empty() && !key.starts_with(['$', '!']))
    {
        request = if api == "anthropic-messages" {
            request
                .header("x-api-key", key)
                .header("anthropic-version", "2023-06-01")
        } else {
            request.bearer_auth(key)
        };
    }
    let response = request
        .send()
        .map_err(|err| err.without_url().to_string())?;
    let status = response.status();
    if !status.is_success() {
        return Err(status.to_string());
    }
    let text = response.text().map_err(|err| err.to_string())?;
    let body: Value = serde_json::from_str(&text).map_err(|err| err.to_string())?;
    Ok(parse_model_ids(&body))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_models(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("orbit-providers-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("models.json")
    }

    #[test]
    fn brand_aliases_and_skips_monochrome_brands() {
        // Aliases share the underlying brand's ink.
        assert_eq!(provider_brand("google-vertex"), provider_brand("google"));
        assert_eq!(
            provider_brand("moonshotai-cn"),
            provider_brand("moonshotai")
        );
        assert_eq!(provider_brand("ollama-cloud"), provider_brand("ollama"));
        // The mark follows the alias table, so a new sibling id needs one edit.
        assert_eq!(provider_alias("ollama-cloud"), Some("ollama"));
        assert_eq!(provider_alias("ollama"), None);
        assert_eq!(provider_alias("deepseek"), None);
        // Distinct brands get distinct hues…
        assert!(provider_brand("deepseek").is_some());
        assert_ne!(provider_brand("deepseek"), provider_brand("nvidia"));
        // …and ink-only brands stay neutral. OpenAI's knot and Codex are
        // black/white wordmarks: the theme ink, never a tinted hue.
        assert!(provider_brand("openai").is_none());
        assert!(provider_brand("openai-codex").is_none());
        assert!(provider_brand("opencode-go").is_none());
        assert!(provider_brand("my-gateway").is_none());
    }

    #[test]
    fn humanizes_unknown_ids() {
        assert_eq!(provider_display_name("my-gateway"), "My Gateway");
        assert_eq!(provider_display_name("openai"), "OpenAI");
        assert_eq!(provider_display_name("amazon-bedrock"), "Amazon Bedrock");
        assert_eq!(
            provider_display_name("qwen-token-plan-individual"),
            "Qwen Token Plan (Individual)"
        );
    }

    #[test]
    fn discovers_pi_catalog_when_installed() {
        // Skips on machines without pi; asserts real counts where it is present.
        if pi_ai_data_dir().is_none() {
            return;
        }
        let counts = builtin_catalog_counts();
        assert!(
            counts.get("anthropic").copied().unwrap_or(0) > 0,
            "anthropic's built-in catalog should be discovered"
        );
        assert!(
            counts.len() > 20,
            "expected most providers to have catalog data, got {}",
            counts.len()
        );
    }

    #[test]
    fn parses_introspected_providers() {
        let raw = r#"[{"id":"anthropic","name":"Anthropic","oauth":true,"apiKey":true,"envVars":["ANTHROPIC_API_KEY"]},{"id":"openai-codex","name":"OpenAI Codex","oauth":true,"apiKey":false,"envVars":[]}]"#;
        let parsed = parse_dynamic(raw).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].name, "Anthropic");
        assert!(parsed[0].oauth && parsed[0].api_key);
        assert_eq!(parsed[0].env_vars, vec!["ANTHROPIC_API_KEY"]);
        assert!(parsed[1].oauth && !parsed[1].api_key);
        assert!(parse_dynamic("[]").is_none());
        assert!(parse_dynamic("not json").is_none());
    }

    #[test]
    fn introspects_pi_providers_when_installed() {
        // Skips when node/pi-ai aren't present; asserts real metadata where they are.
        let Some(providers) = dynamic_providers() else {
            return;
        };
        assert!(providers.len() >= 30, "got {} providers", providers.len());
        let anthropic = providers.iter().find(|p| p.id == "anthropic").unwrap();
        assert!(anthropic.oauth && anthropic.api_key);
        assert!(anthropic.env_vars.iter().any(|v| v == "ANTHROPIC_API_KEY"));
        // OAuth-only provider has no API key.
        let codex = providers.iter().find(|p| p.id == "openai-codex").unwrap();
        assert!(codex.oauth && !codex.api_key);
    }

    #[test]
    fn counts_models_per_catalog_file() {
        let dir = std::env::temp_dir().join(format!("orbit-pi-ai-data-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("anthropic.json"),
            r#"{"anthropic-messages":{"a":{},"b":{}}}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("google.json"),
            r#"{"google-generative-ai":{"x":{}},"google-vertex":{"y":{}}}"#,
        )
        .unwrap();
        std::fs::write(dir.join("ignored.txt"), "nope").unwrap();
        let counts = read_catalog_counts(&dir).unwrap();
        assert_eq!(counts["anthropic"], 2);
        assert_eq!(counts["google"], 2);
        assert!(!counts.contains_key("ignored"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lists_every_builtin_with_unique_ids() {
        let mut ids: Vec<&str> = BUILTIN_PROVIDERS.iter().map(|p| p.id).collect();
        let count = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), count, "builtin provider ids must be unique");
        assert!(
            count >= 40,
            "expected the full builtin catalog, got {count}"
        );
        // OAuth-only providers advertise no API key.
        let codex = builtin("openai-codex").unwrap();
        assert!(codex.oauth && !codex.api_key);
        assert!(builtin("anthropic").unwrap().oauth);
    }

    #[test]
    fn round_trips_api_keys_and_preserves_other_credentials() {
        let dir = std::env::temp_dir().join(format!("orbit-auth-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("auth.json");
        std::fs::write(
            &path,
            r#"{"openai":{"type":"oauth","refresh":"r","access":"a","expires":1}}"#,
        )
        .unwrap();

        write_api_key_at(&path, "anthropic", "sk-ant-test").unwrap();
        let auth = read_auth_at(&path).unwrap();
        assert_eq!(auth["anthropic"].kind, AuthKind::ApiKey);
        assert_eq!(auth["openai"].kind, AuthKind::OAuth);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "auth.json must stay owner-only");
        }

        remove_auth_at(&path, "anthropic").unwrap();
        let auth = read_auth_at(&path).unwrap();
        assert!(!auth.contains_key("anthropic"));
        assert!(auth.contains_key("openai"));
    }

    #[test]
    fn rejects_empty_api_keys() {
        let dir = std::env::temp_dir().join(format!("orbit-auth-empty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("auth.json");
        assert!(write_api_key_at(&path, "anthropic", "   ").is_err());
        assert!(!path.exists());
    }

    #[test]
    fn round_trips_and_preserves_unrelated_config() {
        let path = temp_models("roundtrip");
        std::fs::write(&path, r#"{"other":{"keep":true},"providers":{}}"#).unwrap();

        write_provider_at(
            &path,
            "my-gateway",
            Some("My Gateway"),
            "https://api.example.com/v1",
            "openai-completions",
            Some("sk-test"),
            &["m1".to_string(), "m2".to_string()],
        )
        .unwrap();
        let list = read_custom_at(&path).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "my-gateway");
        assert_eq!(list[0].name.as_deref(), Some("My Gateway"));
        assert_eq!(list[0].model_ids, vec!["m1", "m2"]);
        assert!(list[0].has_api_key);
        // The editor stores provider keys in this file, so it is a credential
        // store like auth.json and must not be readable by other accounts.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "models.json holds apiKey values: owner-only");
        }

        // A blank key keeps the stored secret; other keys survive.
        write_provider_at(
            &path,
            "my-gateway",
            None,
            "https://api.example.com/v2",
            "openai-completions",
            None,
            &["m1".to_string()],
        )
        .unwrap();
        let list = read_custom_at(&path).unwrap();
        assert_eq!(list[0].base_url, "https://api.example.com/v2");
        assert!(list[0].has_api_key);
        assert_eq!(list[0].model_ids, vec!["m1"]);
        let root: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(root["other"]["keep"], Value::Bool(true));

        remove_provider_at(&path, "my-gateway").unwrap();
        assert!(read_custom_at(&path).unwrap().is_empty());
    }

    #[test]
    fn editor_patch_preserves_absence_secrets_and_model_metadata() {
        let path = temp_models("editor-patch");
        let before = serde_json::json!({"providers": {"p": {
            "baseUrl": "https://example.invalid/v1", "api": "openai-completions",
            "apiKey": "$TOKEN", "headers": {"X-Key": "!command"}, "future": true,
            "models": [{"id": "m", "contextWindow": 4096, "future": 1}],
            "modelOverrides": {"catalog": {"headers": {"X-Key": "$TOKEN"}}}
        }}});
        std::fs::write(&path, before.to_string()).unwrap();
        let mut changes = ProviderChanges {
            model_ids: Some(vec!["m".into(), "fetched".into()]),
            ..ProviderChanges::default()
        };
        changes.models.insert(
            "m".into(),
            Map::from_iter([("reasoning".into(), Value::Bool(false))]),
        );
        changes.overrides.insert(
            "catalog".into(),
            Map::from_iter([("maxTokens".into(), Value::from(2048))]),
        );
        write_provider_changes_at(&path, "p", changes).unwrap();
        let root = read_root_at(&path).unwrap();
        let entry = &root["providers"]["p"];
        assert_eq!(entry["api"], "openai-completions");
        assert_eq!(entry["baseUrl"], "https://example.invalid/v1");
        assert!(entry["models"][0].get("api").is_none());
        assert!(entry["models"][0].get("baseUrl").is_none());
        assert!(entry["models"][0].get("maxTokens").is_none());
        assert_eq!(entry["apiKey"], "$TOKEN");
        assert_eq!(entry["headers"], before["providers"]["p"]["headers"]);
        assert_eq!(entry["future"], true);
        assert_eq!(entry["models"][0]["future"], 1);
        assert_eq!(entry["models"][0]["contextWindow"], 4096);
        assert_eq!(entry["models"][0]["reasoning"], false);
        assert_eq!(entry["models"][1], serde_json::json!({"id": "fetched"}));
        assert_eq!(
            entry["modelOverrides"]["catalog"]["headers"]["X-Key"],
            "$TOKEN"
        );
        assert_eq!(entry["modelOverrides"]["catalog"]["maxTokens"], 2048);
        let snapshot = read_provider_details_at(&path, "p").unwrap();
        assert_eq!(snapshot.provider["headers"], true);
        assert!(snapshot.provider.get("apiKey").is_none());
        assert_eq!(snapshot.overrides["catalog"]["headers"], true);
    }

    #[test]
    fn editor_reorder_keeps_exact_id_order_and_model_objects() {
        let path = temp_models("editor-reorder");
        let before = serde_json::json!({"providers": {"p": {
            "baseUrl": "https://example.invalid/v1", "api": "openai-completions",
            "models": [
                {"id":"z, v2", "headers":{"X-Key":"$TOKEN"}},
                {"id":"a", "future":true},
                {"id":"m", "contextWindow":8192}
            ]
        }}});
        std::fs::write(&path, before.to_string()).unwrap();
        let models = before["providers"]["p"]["models"].as_array().unwrap();
        let mut ids = vec!["z, v2".into(), "a".into(), "m".into()];
        assert!(reorder_editor_model_ids(&mut ids, "z, v2", "m"));
        assert!(!reorder_editor_model_ids(&mut ids, "a", "missing"));
        assert_eq!(ids, ["a", "m", "z, v2"]);
        write_provider_changes_at(&path, "p", ProviderChanges {
            model_ids: Some(ids),
            ..Default::default()
        }).unwrap();
        assert_eq!(read_root_at(&path).unwrap()["providers"]["p"]["models"],
            Value::Array(vec![models[1].clone(), models[2].clone(), models[0].clone()]));
    }

    #[test]
    fn thinking_edit_distinguishes_hidden_from_inherited_and_keeps_unknown_entries() {
        let path = temp_models("editor-thinking");
        let before = serde_json::json!({"providers": {"p": {
            "baseUrl": "https://example.invalid/v1", "api": "openai-completions",
            "models": [{"id":"m", "thinkingLevelMap": {
                "low":"low", "future":"provider-specific"
            }}]
        }}});
        std::fs::write(&path, before.to_string()).unwrap();
        let mut changes = ProviderChanges::default();
        changes.model_thinking.insert("m".into(), ThinkingChanges::from([
            ("low".into(), None),
            ("high".into(), Some(Value::Null)),
        ]));
        write_provider_changes_at(&path, "p", changes).unwrap();
        assert_eq!(read_root_at(&path).unwrap()["providers"]["p"]["models"][0]["thinkingLevelMap"],
            serde_json::json!({"high":null,"future":"provider-specific"}));
    }

    #[test]
    fn preserves_per_model_fields_by_id() {
        let path = temp_models("per-model");
        std::fs::write(
            &path,
            r#"{"providers":{"p":{"baseUrl":"https://x/v1","models":[{"id":"m1","contextWindow":128000,"reasoning":true}]}}}"#,
        )
        .unwrap();
        write_provider_at(
            &path,
            "p",
            None,
            "https://x/v1",
            "openai-completions",
            None,
            &["m1".to_string(), "m2".to_string()],
        )
        .unwrap();
        let root: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let models = root["providers"]["p"]["models"].as_array().unwrap();
        assert_eq!(models[0]["contextWindow"], Value::from(128000));
        assert_eq!(models[0]["reasoning"], Value::Bool(true));
        assert_eq!(models[1]["id"], Value::String("m2".into()));
    }

    /// Clearing the models field on a built-in provider must drop a previously
    /// saved override so pi's catalog applies again, not keep the old list.
    #[test]
    fn clearing_models_drops_the_override_and_keeps_other_fields() {
        let path = temp_models("clear-models");
        std::fs::write(
            &path,
            r#"{"other":{"keep":true},"providers":{"anthropic":{"baseUrl":"https://proxy.example.com","apiKey":"sk-test","models":[{"id":"m1","contextWindow":1000},{"id":"m2"}]}}}"#,
        )
        .unwrap();

        write_provider_at(
            &path,
            "anthropic",
            Some("Anthropic"),
            "https://proxy.example.com",
            "anthropic-messages",
            None,
            &[],
        )
        .unwrap();

        let root: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(root["providers"]["anthropic"].get("models").is_none());
        assert_eq!(
            root["providers"]["anthropic"]["baseUrl"],
            Value::String("https://proxy.example.com".into())
        );
        assert_eq!(
            root["providers"]["anthropic"]["apiKey"],
            Value::String("sk-test".into())
        );
        assert_eq!(root["other"]["keep"], Value::Bool(true));
        assert!(read_custom_at(&path).unwrap()[0].model_ids.is_empty());

        // Re-saving with every field blank still keeps the stored secret, and
        // models stay cleared rather than coming back.
        write_provider_at(&path, "anthropic", None, "", "", None, &[]).unwrap();
        let root: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let entry = root["providers"]["anthropic"].as_object().unwrap();
        assert_eq!(entry.len(), 1, "only the preserved apiKey should remain");
        assert_eq!(entry["apiKey"], Value::String("sk-test".into()));

        remove_provider_at(&path, "anthropic").unwrap();
        let root: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(root["providers"].get("anthropic").is_none());
    }

    #[test]
    fn malformed_json_is_an_error_not_a_wipe() {
        let path = temp_models("malformed");
        std::fs::write(&path, "{not json").unwrap();
        assert!(read_custom_at(&path).is_err());
        assert!(write_provider_at(
            &path,
            "x",
            None,
            "https://x/v1",
            "openai-completions",
            None,
            &["m".to_string()],
        )
        .is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{not json");
    }

    #[test]
    fn models_endpoint_covers_the_families_with_a_models_route() {
        assert_eq!(
            models_endpoint(" https://openrouter.ai/api/v1/ ", "openai-completions").as_deref(),
            Some("https://openrouter.ai/api/v1/models")
        );
        assert_eq!(
            models_endpoint("http://localhost:11434/v1", "openai-responses").as_deref(),
            Some("http://localhost:11434/v1/models")
        );
        assert!(models_endpoint("https://api.anthropic.com/v1", "anthropic-messages").is_some());
        assert_eq!(models_endpoint("https://x", "google-vertex"), None);
        assert_eq!(models_endpoint("ftp://x", "openai-completions"), None);
        assert_eq!(models_endpoint("", "openai-completions"), None);
    }

    #[test]
    fn model_ids_parse_from_openai_and_ollama_shapes() {
        let openai = serde_json::json!({
            "object": "list",
            "data": [{"id": "gpt-5"}, {"id": " o4-mini "}, {"id": "gpt-5"}, {"id": ""}, {"x": 1}]
        });
        assert_eq!(parse_model_ids(&openai), ["gpt-5", "o4-mini"]);
        let tags = serde_json::json!({ "models": [{"name": "llama3:8b"}] });
        assert_eq!(parse_model_ids(&tags), ["llama3:8b"]);
        assert!(parse_model_ids(&serde_json::json!({"error": "nope"})).is_empty());
    }

    #[test]
    fn a_fetch_only_adds_ids_after_the_typed_ones() {
        let fetched = vec!["b".to_string(), "c".to_string(), "a".to_string()];
        assert_eq!(
            merge_model_ids(vec!["a".into(), "x,y".into()], &fetched),
            ["a", "x,y", "b", "c"]
        );
        assert_eq!(merge_model_ids(Vec::new(), &fetched), ["b", "c", "a"]);
    }
}
