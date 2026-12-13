use super::*;
use base64::Engine;
use grammers_mtproto::{authentication, mtp, transport};
use serde_json::json;

fn rpc(code: i32, name: &str) -> InvocationError {
    InvocationError::Rpc(grammers_mtsender::RpcError {
        code,
        name: name.into(),
        value: None,
        caused_by: None,
    })
}

#[test]
fn invocation_error_classification_separates_revoked_unauthorized_network_and_unknown() {
    for name in [
        "SESSION_REVOKED",
        "SESSION_EXPIRED",
        "AUTH_KEY_DUPLICATED",
        "USER_DEACTIVATED",
        "USER_DEACTIVATED_BAN",
    ] {
        assert_eq!(classify_invocation_error(&rpc(401, name)), "revoked");
    }
    for error in [
        rpc(401, "OTHER"),
        rpc(400, "AUTH_KEY_INVALID"),
        rpc(400, "AUTH_KEY_UNREGISTERED"),
        rpc(400, "SESSION_PASSWORD_NEEDED"),
        rpc(400, "USER_DEACTIVATED_OTHER"),
    ] {
        assert_eq!(classify_invocation_error(&error), "unauthorized");
    }
    let status = |status| InvocationError::Transport(transport::Error::BadStatus { status });
    assert_eq!(classify_invocation_error(&status(404)), "revoked");
    for error in [
        rpc(500, "RPC_CALL_FAIL"),
        rpc(420, "FLOOD_WAIT"),
        rpc(500, "TIMEOUT"),
        status(429),
        InvocationError::Io(std::io::ErrorKind::TimedOut.into()),
        InvocationError::Authentication(authentication::Error::DhParamsFail),
    ] {
        assert_eq!(classify_invocation_error(&error), "network");
    }
    for error in [
        InvocationError::InvalidDc,
        InvocationError::Dropped("cancelled"),
        InvocationError::Session(Box::new(crate::session::SessionError)),
        InvocationError::Deserialize(mtp::DeserializeError::BadMessageId { got: 0 }),
    ] {
        assert_eq!(classify_invocation_error(&error), "unknown");
    }
}

#[test]
fn open_error_classification_unwraps_invocation_causes_and_maps_lock_and_config_errors() {
    let wrapped = anyhow::Error::new(rpc(401, "SESSION_EXPIRED"))
        .context("busy")
        .context("opening");
    assert_eq!(classify_open_error(&wrapped), "revoked");
    for (message, status) in [
        ("Already open", "busy"),
        ("authorization is already active", "busy"),
        ("Lease unavailable", "busy"),
        ("BUSY", "busy"),
        ("No longer configured", "invalid"),
        ("No native or legacy session", "invalid"),
        ("Unsupported StringSession version", "invalid"),
        ("Invalid StringSession", "invalid"),
        ("Invalid session", "invalid"),
        ("Custody unverified", "unknown"),
        ("Storage failure", "unknown"),
    ] {
        let wrapped = anyhow::anyhow!(message).context("open failed");
        assert_eq!(classify_open_error(&wrapped), status, "{message}");
    }
}

fn snapshot(key: &str, value: &str) -> ConfigSnapshot {
    ConfigSnapshot {
        values: [(key.to_owned(), value.to_owned())].into(),
        path: "fixture.env".into(),
        digest: "fixture".into(),
        process_keys: Default::default(),
    }
}

#[tokio::test]
async fn direct_probe_reports_busy_when_session_or_auth_lock_is_already_held() {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(State::at(dir.path().to_owned(), vec![]).unwrap());
    let mut bytes = vec![2, 127, 0, 0, 1, 1, 187];
    bytes.extend([0x41; 256]);
    let value = format!(
        "1{}",
        base64::engine::general_purpose::URL_SAFE.encode(&bytes)
    );
    let digest = config_digest(&value);
    let owner = PersistentSession::open(state.clone(), "owner").unwrap();
    owner.import_string_session(&value).unwrap();
    for (label, key) in [
        ("owner", "TELEGRAM_SESSION_STRING_OWNER"),
        ("alias", "TELEGRAM_SESSION_STRING_ALIAS"),
        ("default", "TELEGRAM_SESSION_STRINGS"),
    ] {
        let source = snapshot(key, &value);
        let answer = probe_session_health(&state, label, &source, key, &digest).await;
        assert_eq!(
            answer,
            json!({"status":"busy","repairable":false,"config_digest":digest})
        );
    }
    bytes[7] = 0x42;
    let other = format!(
        "1{}",
        base64::engine::general_purpose::URL_SAFE.encode(bytes)
    );
    let key = "TELEGRAM_SESSION_STRINGS";
    let pool = format!("{value};{other}");
    let source = snapshot(key, &pool);
    let pool_digest = config_digest(&pool);
    let probe = || probe_session_health(&state, "default", &source, key, &pool_digest);
    // The second slot is free but the synthetic configuration has no API id.
    assert_eq!(probe().await["status"], "unknown");
    assert!(!state.root().join("alias.session.json").exists());
    assert!(!std::fs::read_dir(state.root()).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("pool_")
    }));
    let second = config::pooled_sessions(&source)[1].slot_label.clone();
    let slot = PersistentSession::open(state.clone(), &second).unwrap();
    assert_eq!(probe().await["status"], "busy");
    drop(slot);
    drop(owner);
    assert_eq!(probe().await["status"], "unknown");

    // A loopback peer closing before resPQ must leave both session and proxy state untouched.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut raw = vec![2, 127, 0, 0, 1];
    raw.extend(listener.local_addr().unwrap().port().to_be_bytes());
    raw.extend([0x43; 256]);
    let text = format!("1{}", base64::engine::general_purpose::URL_SAFE.encode(raw));
    let key = "TELEGRAM_SESSION_STRING_LOOPBACK";
    let mut source = snapshot(key, &text);
    source.values.insert("TELEGRAM_API_ID".into(), "1".into());
    state
        .write_json("proxy-pool.json", &json!({"shared":[]}))
        .unwrap();
    let digest = config_digest(&text);
    let result = probe_session_health(&state, "loopback", &source, key, &digest);
    let peer = async {
        let (socket, _) = listener.accept().await.unwrap();
        drop(socket);
    };
    let (answer, ()) = timeout(Duration::from_secs(20), async {
        tokio::join!(result, peer)
    })
    .await
    .unwrap();
    assert_eq!(answer["status"], "network");
    assert_eq!(answer["repairable"], false);
    for path in [
        "loopback.session.json",
        "proxy-legacy-import-v1.json",
        "proxies-v1.json",
        "proxy-routes-v1.json",
    ] {
        assert!(!state.root().join(path).exists(), "{path}");
    }
}

#[tokio::test]
async fn direct_probe_reports_unauthorized_when_snapshot_has_no_auth_key() {
    let dir = tempfile::tempdir().unwrap();
    let state = State::at(dir.path().to_owned(), vec![]).unwrap();
    let key = "TELEGRAM_SESSION_NAME_WORK";
    let source = snapshot(key, "work");
    let digest = config_digest("work");
    let probe = || probe_session_health(&state, "work", &source, key, &digest);
    let data = json!({"home_dc":2,"dc_options":[],"peer_infos":[],
        "updates_state":{"pts":0,"qts":0,"date":0,"seq":0,"channels":[]}});
    state.write_json("work.session.json", &data).unwrap();
    assert_eq!(
        probe().await,
        json!({"status":"unauthorized","repairable":true,"config_digest":digest})
    );
    assert_eq!(
        state.read_json("work.session.json", Value::Null).unwrap(),
        data
    );
    let mut stale = data;
    stale["authorization_source"] = json!("another revision");
    state.write_json("work.session.json", &stale).unwrap();
    assert_eq!(probe().await["status"], "unknown");
    state.write_json("work.session.json", &json!({})).unwrap();
    assert_eq!(probe().await["status"], "invalid");
    std::fs::write(state.root().join("work.session.json"), "{").unwrap();
    assert_eq!(probe().await["status"], "invalid");
}
