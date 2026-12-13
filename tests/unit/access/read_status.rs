use super::*;

#[test]
fn malformed_topic_tokens_fail_closed_without_echoing_the_selector() {
    for token in ["5:6", "5:", "01", "0", "+7", "-7", "", "2147483648", " 2"] {
        let policy = AccessPolicy::parse(Some(&format!("42,@private_chat:{token}")));
        assert!(!policy.err().unwrap().to_string().contains("private_chat"));
    }
    assert!(AccessPolicy::parse(Some("@private_chat:1,-7:2147483647")).is_ok());
}

#[tokio::test]
async fn read_status_restrictions_use_marked_peers_and_intersect_chat_scope() {
    let receipts = AccessPolicy::default().with_read_status(Some(" 42, -9, -1000000000007 "));
    assert!(!receipts.enabled());
    let chats = AccessPolicy::parse(Some("@other"))
        .unwrap()
        .with_read_status(Some("-1000000000007"));
    for tool in [
        "mark_as_read",
        "mark_topic_as_read",
        "mark_chat_unread",
        "mark_poll_votes_read",
    ] {
        let target = if tool == "mark_chat_unread" {
            "chat"
        } else {
            "chat_id"
        };
        let args = json!({(target):"@allowed"});
        receipts.check(tool, &args, &Peers(7)).await.unwrap();
        assert!(receipts.check(tool, &args, &Peers(9)).await.is_err());
        assert!(receipts.check(tool, &json!({}), &Peers(7)).await.is_err());
        assert!(chats.check(tool, &args, &Peers(7)).await.is_err());
        assert!(
            chats
                .check(tool, &json!({(target):"@other"}), &Peers(7))
                .await
                .is_err()
        );
        AccessPolicy::default()
            .check(tool, &args, &Peers(9))
            .await
            .unwrap();
    }
    receipts
        .check("get_history", &json!({"chat_id":"@other"}), &Peers(9))
        .await
        .unwrap();
}

#[tokio::test]
async fn receipt_and_chat_scopes_refuse_an_inconsistent_numeric_resolution() {
    let chat = AccessPolicy::parse(Some("-1000000000009")).unwrap();
    let receipts = AccessPolicy::default().with_read_status(Some("-1000000000009"));
    let args = json!({"chat_id":-1_000_000_000_007_i64});
    for policy in [chat, receipts] {
        assert!(
            policy
                .check("mark_as_read", &args, &Peers(9))
                .await
                .is_err()
        );
        policy
            .check(
                "mark_as_read",
                &json!({"chat_id":"-1000000000009"}),
                &Peers(9),
            )
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn empty_or_malformed_receipt_lists_disable_only_read_status_changes() {
    let api = SecretPeers::default();
    for scope in [
        "",
        " ",
        "7,",
        "7,0",
        "7,+8",
        "7,@allowed",
        "7,8:1",
        "7,9223372036854775808",
    ] {
        let policy = AccessPolicy::default().with_read_status(Some(scope));
        let args = json!({"chat_id":7});
        let error = policy.check("mark_as_read", &args, &api).await.unwrap_err();
        assert!(error.to_string().contains("TELEGRAM_READ_STATUS_CHAT_IDS"));
        policy.check("get_history", &args, &api).await.unwrap();
    }
    assert!(api.0.lock().unwrap().is_empty());
}
