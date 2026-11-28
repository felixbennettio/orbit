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
fn writes_only_changed_keys_and_refuses_malformed_settings() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    fs::write(
        &path,
        r#"{"transport":"auto","httpIdleTimeoutMs":1000,"retry":{"enabled":false},"future":[1]}"#,
    )
    .unwrap();
    let initial = load(&path).unwrap();
    let updated = ["".into(), "1000".into(), "disabled".into()];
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
