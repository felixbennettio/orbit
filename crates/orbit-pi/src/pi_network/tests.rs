use super::*;
use serde_json::json;

#[test]
fn validates_pi_network_fields_independently() {
    for transport in ["auto", "sse", "websocket", "websocket-cached"] {
        assert_eq!(parse(0, transport), Ok(Some(json!(transport))));
    }
    assert!(parse(0, "http").is_err());
    assert_eq!(parse(1, " 300000 "), Ok(Some(json!(300000))));
    assert_eq!(parse(2, "0"), Ok(Some(json!(0))));
    assert_eq!(parse(2, "disabled"), Ok(Some(json!("disabled"))));
    assert_eq!(parse(2, " "), Ok(None));
    for timeout in ["-1", "1.5", "NaN", "2147483648"] {
        assert!(parse(2, timeout).is_err());
    }
}

#[test]
fn validates_agent_retry_fields() {
    let initial = Fields::default();
    let mut updated = initial.clone();
    for index in 3..FIELD_COUNT {
        for input in ["disabled", "-1", "1.5", "NaN", "2147483648"] {
            updated[index] = input.into();
            assert_eq!(validate(&initial, &updated), Err(index));
        }
        updated[index] = " 0 ".into();
        assert_eq!(validate(&initial, &updated), Ok(()));
        updated[index].clear();
    }
}

#[test]
fn edits_and_resets_only_selected_agent_retry_keys() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    let mut settings = json!({
        "transport": "sse",
        "retry": {
            "enabled": false,
            "provider": {"maxRetries": 2, "future": [7]},
            "maxRetries": 3,
            "baseDelayMs": 2000,
            "future": {"value": 1}
        },
        "future": [1]
    });
    fs::write(&path, settings.to_string()).unwrap();
    let initial = load(&path).unwrap();
    assert_eq!(&initial[3..], &["3", "2000", ""]);
    let mut updated = initial.clone();
    updated[3] = "0".into();
    updated[4].clear();
    updated[5] = "5000".into();

    settings["retry"]["provider"]["maxRetries"] = json!(4);
    fs::write(&path, settings.to_string()).unwrap();
    save(&path, &initial, &updated).unwrap();
    settings["retry"]["maxRetries"] = json!(0);
    settings["retry"]
        .as_object_mut()
        .unwrap()
        .remove("baseDelayMs");
    settings["retry"]["maxAgentDelayMs"] = json!(5000);
    assert_eq!(Value::Object(read_object(&path).unwrap()), settings);
    assert_eq!(load(&path).unwrap(), updated);

    let mut reset = updated.clone();
    reset[3..].fill(String::new());
    save(&path, &updated, &reset).unwrap();
    let retry = settings["retry"].as_object_mut().unwrap();
    retry.remove("maxRetries");
    retry.remove("maxAgentDelayMs");
    assert_eq!(Value::Object(read_object(&path).unwrap()), settings);
    assert_eq!(load(&path).unwrap(), reset);
}

#[test]
fn creates_retry_when_needed_and_refuses_to_replace_a_non_object() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    let initial = load(&path).unwrap();
    let mut updated = initial.clone();
    updated[4] = "1000".into();
    save(&path, &initial, &updated).unwrap();
    assert_eq!(
        Value::Object(read_object(&path).unwrap()),
        json!({"retry": {"baseDelayMs": 1000}})
    );

    let raw = r#"{"transport":"auto","retry":[1]}"#;
    fs::write(&path, raw).unwrap();
    updated[0] = "sse".into();
    assert!(save(&path, &initial, &updated).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), raw);
}

#[test]
fn writes_only_changed_keys_and_refuses_malformed_settings() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    fs::write(
        &path,
        r#"{"transport":"auto","httpIdleTimeoutMs":1000,"retry":{"enabled":false},"future":[1]}"#,
    )
    .unwrap();
    let initial = load(&path).unwrap();
    let mut updated = initial.clone();
    updated[0].clear();
    updated[2] = "disabled".into();
    // Another editor changed an untouched field after the form opened.
    fs::write(
        &path,
        r#"{"transport":"auto","httpIdleTimeoutMs":2000,"retry":{"enabled":false},"future":[1]}"#,
    )
    .unwrap();
    save(&path, &initial, &updated).unwrap();
    assert_eq!(
        Value::Object(read_object(&path).unwrap()),
        json!({"httpIdleTimeoutMs":2000,"websocketConnectTimeoutMs":"disabled","retry":{"enabled":false},"future":[1]})
    );
    for raw in ["{bad", "[]", ""] {
        fs::write(&path, raw).unwrap();
        assert!(save(&path, &initial, &updated).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), raw);
    }
}
