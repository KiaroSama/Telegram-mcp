use super::*;
use crate::server::access::AccessPolicy;
use anyhow::Result;
use serde_json::{Value, json};

#[tokio::test]
async fn blocklist_and_allowed_folders_refresh_and_filter_export_contacts() {
    struct FolderApi {
        folder_members: std::sync::Mutex<Vec<i64>>,
    }
    #[async_trait::async_trait]
    impl crate::backend::Telegram for FolderApi {
        async fn resolve_peer(&self, value: &Value) -> Result<Value> {
            let id = value
                .as_i64()
                .or_else(|| {
                    value
                        .as_str()
                        .and_then(|s| s.trim_start_matches('@').parse().ok())
                })
                .unwrap_or(77);
            Ok(json!({"_":"inputPeerUser","user_id":id,"access_hash":id*10}))
        }
        async fn invoke(&self, method: &str, _: Value) -> Result<Value> {
            assert_eq!(method, "messages.getDialogFilters");
            let peers: Vec<Value> = self
                .folder_members
                .lock()
                .unwrap()
                .iter()
                .map(|id| json!({"_":"inputPeerUser","user_id":id,"access_hash":id*10}))
                .collect();
            Ok(
                json!({"filters":[{"_":"dialogFilter","id":2,"title":{"_":"textWithEntities","text":"Work"},"pinned_peers":[],"include_peers":peers,"exclude_peers":[{"_":"inputPeerUser","user_id":99,"access_hash":990}]}]}),
            )
        }
    }

    let api = FolderApi {
        folder_members: std::sync::Mutex::new(vec![11, 99]),
    };
    let policy = AccessPolicy::from_parts(None, Some("Work"), Some("99"), None).unwrap();
    let mut contacts =
        json!({"results":[{"_":"user","id":"11"},{"_":"user","id":"22"},{"_":"user","id":"99"}]});
    let scoped = policy
        .scoped("export_contacts", &json!({}), &api)
        .await
        .unwrap();
    scoped.filter_for("export_contacts", &mut contacts).unwrap();
    let ids: Vec<_> = contacts["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec!["11"]);

    // Updating Telegram folder membership takes effect immediately on the next request.
    *api.folder_members.lock().unwrap() = vec![22, 99];
    assert!(
        policy
            .scoped("get_messages", &json!({"chat_id":"22"}), &api)
            .await
            .is_ok()
    );
    assert!(
        policy
            .scoped("get_messages", &json!({"chat_id":"99"}), &api)
            .await
            .is_err()
    );

    // Blocklist-only allows non-blocked peers and rejects blocked ones.
    let block_only = AccessPolicy::from_parts(None, None, Some("99"), None).unwrap();
    assert!(
        block_only
            .scoped("get_messages", &json!({"chat_id":"22"}), &api)
            .await
            .is_ok()
    );
    assert!(
        block_only
            .scoped("get_messages", &json!({"chat_id":"99"}), &api)
            .await
            .is_err()
    );
}
