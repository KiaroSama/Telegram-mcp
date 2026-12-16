use super::common::*;
use numera_telegram_mcp::{
    server::access::AccessPolicy, tools::identity::community_read_with_policy,
};
use serde_json::json;

#[tokio::test]
async fn community_summaries_filter_joined_rows_without_changing_the_legacy_list() {
    let m = Mock::new();
    let joined = json!({"chats":[
        {"_":"community","id":"7","access_hash":"70","title":"Readers","username":"readers",
         "participants_count":42,"creator":true,"date":1,"photo":{"_":"chatPhotoEmpty"}},
        {"_":"community","id":"8","access_hash":"80","title":"Restricted"}
    ]});
    for _ in 0..2 {
        m.reply("communities.getJoinedCommunities", joined.clone());
    }
    assert_eq!(
        run(&m, "list_my_communities", json!({})).await.unwrap(),
        joined
    );
    let policy = AccessPolicy::parse(Some("-1000000000007")).unwrap();
    let result = community_read_with_policy(&m, "list_communities", &json!({}), &policy)
        .await
        .unwrap();
    assert_eq!(result["untrusted_content"], true);
    assert_eq!(result["count"], 1);
    assert_eq!(result["privacy_skipped"], 1);
    let row = &result["communities"][0];
    assert_eq!(row["id"], "-1000000000007");
    assert_eq!(row["title"], "Readers");
    assert_eq!(row["username"], "readers");
    assert_eq!(row["participants_count"], 42);
    assert_eq!(row["role"], "creator");
    assert_eq!(row["has_photo"], false);
    assert!(row.get("access_hash").is_none());
    assert!(!result.to_string().contains("Restricted"));
    assert_eq!(m.methods(), ["communities.getJoinedCommunities"; 2]);

    let large = json!({"chats":[{"_":"community","id":"1095183913239","access_hash":"3",
        "title":"Large","admin_rights":{"_":"chatAdminRights"}}]});
    m.reply("communities.getJoinedCommunities", large.clone());
    let result = run(&m, "list_communities", json!({})).await.unwrap();
    let row = &result["communities"][0];
    assert_eq!(row["id"], "-1001095183913239");
    assert_eq!(row["role"], "admin");
    assert!(row.get("username").is_none());
    for selector in ["1095183913239", "-2095183913239", "-1001095183913239"] {
        m.reply("communities.getJoinedCommunities", large.clone());
        run(&m, "get_community_chats", json!({"community":selector}))
            .await
            .unwrap();
    }
    assert_eq!(m.sent("channels.getFullChannel").len(), 3);
}

#[tokio::test]
async fn participant_community_chats_accept_ids_or_title_and_exclude_the_umbrella() {
    for selector in [
        json!(7),
        json!("-1000000000007"),
        json!("-1007"),
        json!("MuNi"),
    ] {
        let m = Mock::new();
        m.reply("communities.getParticipantJoinedChats", json!({
            "creator_chat_ids":["8"],"joined_chat_ids":[8,9],"chats":[
                {"_":"community","id":"7","title":"Community"},
                {"_":"channel","id":"8","title":"News","broadcast":true,"access_hash":"80",
                 "usernames":[{"active":false,"username":"old"},{"active":true,"username":"news"}]},
                {"_":"chat","id":"9","title":"Members"},
                {"_":"channel","id":"10","title":"Restricted"}
            ]
        }));
        let policy = AccessPolicy::parse(Some("-1000000000007,-1000000000008,-9")).unwrap();
        let args = json!({"community":selector,"include_participant_chats":true});
        let response = community_read_with_policy(&m, "get_community_chats", &args, &policy)
            .await
            .unwrap();
        let rows = response["chats"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["id"], "-1000000000008");
        assert_eq!(rows[0]["role_in_community"], "creator");
        assert_eq!(rows[0]["username"], "news");
        assert_eq!(rows[1]["id"], "-9");
        assert_eq!(rows[1]["role_in_community"], "member");
        assert_eq!(response["privacy_skipped"], 1);
        assert!(response.get("access_hash").is_none());
        assert!(!response.to_string().contains("Restricted"));
        assert_eq!(
            m.sent("communities.getParticipantJoinedChats")[0]["participant"]["_"],
            "inputPeerSelf"
        );
        assert_eq!(
            m.methods(),
            [
                "communities.getJoinedCommunities",
                "communities.getParticipantJoinedChats"
            ]
        );
    }
}

#[tokio::test]
async fn community_title_reads_refuse_ambiguous_or_restricted_targets_before_fetching() {
    for selector in ["Club", "Read", "missing"] {
        let m = Mock::new();
        m.reply(
            "communities.getJoinedCommunities",
            json!({"chats":[
                {"_":"community","id":"7","title":"Reading Club","access_hash":"70"},
                {"_":"community","id":"8","title":"Chess Club","access_hash":"80"}
            ]}),
        );
        let policy = AccessPolicy::parse(Some("-1000000000008")).unwrap();
        let error = community_read_with_policy(
            &m,
            "get_community_chats",
            &json!({"community":selector}),
            &policy,
        )
        .await
        .unwrap_err();
        assert!(!error.to_string().contains("-1000000000007"));
        assert_eq!(m.methods(), ["communities.getJoinedCommunities"]);
    }
    let m = Mock::new();
    assert!(
        run(&m, "get_community_chats", json!({"community":"  "}))
            .await
            .is_err()
    );
    assert!(
        run(
            &m,
            "rename_community",
            json!({"community":"muNi","title":"Changed"})
        )
        .await
        .is_err()
    );
    assert!(m.methods().is_empty());
}

#[tokio::test]
async fn a_known_community_ban_survives_each_joined_chat_cleanup_failure() {
    let m = Mock::new();
    m.reply("communities.getParticipantJoinedChats",json!({"joined_chat_ids":["9","10","11","12"],"chats":[{"_":"chat","id":"9"},{"_":"channel","id":"10"},{"_":"unknownJoinedChat","id":"11"},{"_":"channel","id":"12","access_hash":"120"}]}));
    m.fail("messages.deleteChatUser");
    let result = run(
        &m,
        "ban_community_member",
        json!({"community":7,"user":8,"also_from_chats":true}),
    )
    .await
    .unwrap();
    assert_eq!(result["banned"], true);
    let rows = result["removed_from_chats"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(
        rows.iter()
            .map(|r| r["removed"].clone())
            .collect::<Vec<_>>(),
        vec![json!(false), json!(false), json!(false), json!(true)]
    );
    assert_eq!(
        m.sent("channels.editBanned")[0]["channel"]["channel_id"],
        "12"
    );
}

#[tokio::test]
async fn an_unchanged_community_ban_still_cleans_joined_chats_without_inventing_status() {
    let m = Mock::new();
    m.reply(
        "communities.getParticipantJoinedChats",
        json!({"joined_chat_ids":["9"],"chats":[{"_":"chat","id":"9"}]}),
    );
    m.reply("communities.toggleParticipantBanned", json!(false));
    let result = run(
        &m,
        "ban_community_member",
        json!({"community":7,"user":8,"also_from_chats":true}),
    )
    .await
    .unwrap();
    assert!(result["banned"].is_null());
    assert_eq!(result["ban_changed"], false);
    assert_eq!(result["removed_from_chats"][0]["removed"], true);
    assert_eq!(m.sent("messages.deleteChatUser").len(), 1);
}

#[tokio::test]
async fn a_lost_joined_chat_removal_response_is_reported_as_unknown() {
    let m = Mock::new();
    m.reply("communities.getParticipantJoinedChats",json!({"joined_chat_ids":["9","12"],"chats":[{"_":"chat","id":"9"},{"_":"channel","id":"12","access_hash":"120"}]}));
    m.fail_with(
        "messages.deleteChatUser",
        "Telegram transport failed; operation outcome may be unknown and was not retried",
    );
    let result = run(
        &m,
        "ban_community_member",
        json!({"community":7,"user":8,"also_from_chats":true}),
    )
    .await
    .unwrap();
    assert_eq!(result["banned"], true);
    assert!(result["removed_from_chats"][0]["removed"].is_null());
    assert_eq!(result["removed_from_chats"][1]["removed"], true);
    assert_eq!(m.sent("messages.deleteChatUser").len(), 1);
}

#[tokio::test]
async fn community_membership_is_verified_before_mutation() {
    let m = Mock::new();
    assert!(
        run(
            &m,
            "rename_community",
            json!({"community":99,"title":"New"})
        )
        .await
        .is_err()
    );
    assert_eq!(m.methods(), ["communities.getJoinedCommunities"]);
}
#[tokio::test]
async fn marked_community_id_resolves_from_joined_list() {
    let m = Mock::new();
    run(
        &m,
        "rename_community",
        json!({"community":"-1000000000007","title":"New"}),
    )
    .await
    .unwrap();
    assert_eq!(
        m.sent("channels.editTitle")[0]["channel"]["channel_id"],
        "7"
    );
}
#[tokio::test]
async fn community_visibility_must_be_explicit_before_network() {
    let m = Mock::new();
    assert!(
        run(
            &m,
            "add_chat_to_community",
            json!({"community":7,"chat":9,"visibility":"guess"})
        )
        .await
        .is_err()
    );
    assert!(m.methods().is_empty());
}
#[tokio::test]
async fn community_link_approval_rejects_ambiguous_targets() {
    let m = Mock::new();
    assert!(
        run(&m, "approve_community_link_request", json!({"community":7}))
            .await
            .is_err()
    );
    assert!(
        run(
            &m,
            "approve_community_link_request",
            json!({"community":7,"chat":9,"all":true})
        )
        .await
        .is_err()
    );
    assert!(m.methods().is_empty());
}
#[tokio::test]
async fn community_who_can_add_keeps_other_default_bans() {
    let m = Mock::new();
    m.reply("communities.getJoinedCommunities",json!({"chats":[{"_":"community","id":"7","access_hash":"70","default_banned_rights":{"_":"chatBannedRights","until_date":0,"send_photos":true}}]}));
    run(
        &m,
        "set_community_who_can_add",
        json!({"community":7,"who":"admins"}),
    )
    .await
    .unwrap();
    let r = &m.sent("messages.editChatDefaultBannedRights")[0]["banned_rights"];
    assert_eq!(r["manage_linked_peers"], true);
    assert_eq!(r["send_photos"], true);
}
#[tokio::test]
async fn authorization_current_session_needs_explicit_opt_in() {
    let m = Mock::new();
    m.reply(
        "account.getAuthorizations",
        json!({"authorizations":[{"hash":"8","current":true}]}),
    );
    assert!(
        run(&m, "terminate_authorization", json!({"hash":"8"}))
            .await
            .is_err()
    );
    assert!(m.sent("account.resetAuthorization").is_empty());
}
#[tokio::test]
async fn terminate_other_authorization_uses_exact_i64_hash() {
    let m = Mock::new();
    m.reply(
        "account.getAuthorizations",
        json!({"authorizations":[{"hash":"9007199254740993","current":false}]}),
    );
    run(
        &m,
        "terminate_authorization",
        json!({"hash":"9007199254740993"}),
    )
    .await
    .unwrap();
    assert_eq!(
        m.sent("account.resetAuthorization")[0]["hash"],
        "9007199254740993"
    );
}
#[tokio::test]
async fn changing_call_authorization_does_not_change_secret_chat_settings() {
    let m = Mock::new();
    run(
        &m,
        "set_authorization_calls",
        json!({"hash":"8","accept_calls":true}),
    )
    .await
    .unwrap();
    let p = &m.sent("account.changeAuthorizationSettings")[0];
    assert_eq!(p["call_requests_disabled"], false);
    assert!(p.get("encrypted_requests_disabled").is_none());
}
#[tokio::test]
async fn profile_photo_replace_uploads_before_removing_old_photo() {
    let m = Mock::new();
    m.reply(
        "photos.getUserPhotos",
        json!({"photos":[{"_":"photo","id":"9","access_hash":"90","file_reference":[1,2]}]}),
    );
    run(
        &m,
        "set_profile_photo",
        json!({"file_path":"photo.png","replace":true}),
    )
    .await
    .unwrap();
    assert_eq!(
        m.methods(),
        [
            "photos.getUserPhotos",
            "local.upload",
            "photos.uploadProfilePhoto",
            "photos.deletePhotos"
        ]
    );
    assert_eq!(m.sent("photos.deletePhotos")[0]["id"][0]["_"], "inputPhoto");
}
#[tokio::test]
async fn failed_new_profile_photo_never_deletes_old_photos() {
    let m = Mock::new();
    m.reply(
        "photos.getUserPhotos",
        json!({"photos":[{"_":"photo","id":"9","access_hash":"90","file_reference":[]}]}),
    );
    m.fail("photos.uploadProfilePhoto");
    assert!(
        run(
            &m,
            "set_profile_photo",
            json!({"file_path":"photo.png","replace":true})
        )
        .await
        .is_err()
    );
    assert!(m.sent("photos.deletePhotos").is_empty());
}
#[tokio::test]
async fn nonexistent_profile_photo_id_does_not_delete_current_photo() {
    let m = Mock::new();
    m.reply(
        "photos.getUserPhotos",
        json!({"photos":[{"_":"photo","id":"9","access_hash":"90","file_reference":[]}]}),
    );
    assert!(
        run(&m, "delete_profile_photo", json!({"photo_id":"111"}))
            .await
            .is_err()
    );
    assert!(m.sent("photos.deletePhotos").is_empty());
}
