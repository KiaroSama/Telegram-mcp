use super::common::{Mock, run};
use numera_telegram_mcp::server::access::AccessPolicy;
use serde_json::{Value, json};

const GIFTS: &str = "payments.getSavedStarGifts";
const COLLECTIONS: &str = "payments.getStarGiftCollections";

#[tokio::test]
async fn peer_gifts_projects_visible_fields_and_reuses_peer_for_collections() {
    let api = Mock::new();
    let sticker = json!({"_":"document","id":"9007199254740993","mime_type":"application/x-tgsticker","access_hash":"555","attributes":[{"_":"documentAttributeSticker","alt":"X"}]});
    let offset = "Aa/B=_9";
    api.reply(GIFTS,json!({"_":"payments.savedStarGifts","count":2,"next_offset":offset,
        "users":[{"_":"user","id":"8","first_name":"Visible","username":"fixture","access_hash":"999"}],
        "gifts":[
            {"_":"savedStarGift","from_id":{"_":"peerUser","user_id":"8"},"date":42,"message":{"text":"Visible note"},"msg_id":999,"saved_id":"456","prepaid_upgrade_hash":"private","collection_id":[1],"gift":{"_":"starGift","id":"40","stars":"25","convert_stars":"15","sticker":sticker}},
            {"_":"savedStarGift","name_hidden":true,"from_id":{"_":"peerUser","user_id":"8"},"date":43,"pinned_to_top":true,"gift":{"_":"starGiftUnique","id":"41","gift_id":"40","title":"Model","slug":"Model-7","num":7,"value_amount":"1200","value_currency":"USD","value_usd_amount":"1200","owner_address":"private","attributes":[{"_":"starGiftAttributeModel","document":sticker}]}}
        ]}));
    api.reply(COLLECTIONS,json!({"_":"payments.starGiftCollections","collections":[{"collection_id":1,"title":"Fixtures","gifts_count":1,"icon":sticker,"hash":"private"}]}));
    let result=run(&api,"list_peer_gifts",json!({"peer_id":7,"limit":300,"collection_id":1,"sort_by_value":true,"exclude_hosted":true,"include_collections":true})).await.unwrap();
    let gifts = api.sent(GIFTS);
    assert_eq!(gifts[0]["limit"], 100);
    assert_eq!(gifts[0]["collection_id"], 1);
    assert_eq!(gifts[0]["sort_by_value"], true);
    assert_eq!(gifts[0]["exclude_hosted"], true);
    assert_eq!(
        api.sent(COLLECTIONS),
        vec![json!({"peer":gifts[0]["peer"],"hash":0})]
    );
    assert_eq!(result["next_offset"], offset);
    assert_eq!(
        result["gifts"][0]["sender"],
        json!({"peer_id":"8","name":"Visible","username":"fixture"})
    );
    assert_eq!(result["gifts"][0]["message"], "Visible note");
    assert_eq!(
        result["gifts"][0]["sticker"],
        json!({"document_id":"9007199254740993","mime_type":"application/x-tgsticker","emoji":"X"})
    );
    assert_eq!(result["gifts"][1]["sender"], Value::Null);
    assert_eq!(result["gifts"][1]["collectible_id"], "41");
    assert_eq!(result["gifts"][1]["gift_id"], "40");
    assert_eq!(result["gifts"][1]["number"], 7);
    assert_eq!(result["collections"][0]["gift_count"], 1);
    for private in [
        "private",
        "access_hash",
        "saved_id",
        "msg_id",
        "owner_address",
    ] {
        assert!(!result.to_string().contains(private));
    }
    api.reply(
        GIFTS,
        json!({"_":"payments.savedStarGifts","count":0,"gifts":[]}),
    );
    let next = run(
        &api,
        "list_peer_gifts",
        json!({"peer_id":7,"offset":result["next_offset"]}),
    )
    .await
    .unwrap();
    assert_eq!(api.sent(GIFTS)[1]["offset"], offset);
    assert_eq!(next["next_offset"], Value::Null);
    assert_eq!(next["gifts"], json!([]));
    assert_eq!(api.sent(COLLECTIONS).len(), 1);
}

#[tokio::test]
async fn peer_gifts_collection_failure_keeps_the_page_and_scrubs_the_error() {
    let api = Mock::new();
    api.reply(
        GIFTS,
        json!({"_":"payments.savedStarGifts","count":2,"next_offset":"next","gifts":[]}),
    );
    api.fail_with(COLLECTIONS, "PRIVATE_RPC_DETAILS");
    let out = run(
        &api,
        "list_peer_gifts",
        json!({"peer_id":"me","include_collections":true}),
    )
    .await
    .unwrap();
    assert_eq!(api.sent(GIFTS)[0]["peer"]["_"], "inputPeerSelf");
    assert_eq!(out["next_offset"], "next");
    assert_eq!(out["collections"], Value::Null);
    assert!(out["collections_error"].is_string());
    assert!(!out.to_string().contains("PRIVATE_RPC_DETAILS"));
}

#[tokio::test]
async fn peer_gifts_refuses_basic_chats_and_topic_only_access_before_payment_rpc() {
    let api = Mock::new();
    assert!(
        run(&api, "list_peer_gifts", json!({"peer_id":9}))
            .await
            .is_err()
    );
    for id in [json!(0), json!(-1), json!(2147483648i64)] {
        assert!(
            run(
                &api,
                "list_peer_gifts",
                json!({"peer_id":8,"collection_id":id})
            )
            .await
            .is_err()
        );
    }
    let policy = AccessPolicy::parse(Some("8,-1000000000007:5")).unwrap();
    assert!(
        policy
            .check("list_peer_gifts", &json!({"peer_id":8}), &api)
            .await
            .is_ok()
    );
    assert!(
        policy
            .check("list_peer_gifts", &json!({"peer_id":7,"topic_id":5}), &api)
            .await
            .is_err()
    );
    assert!(api.sent(GIFTS).is_empty());
    assert!(api.sent(COLLECTIONS).is_empty());
}
