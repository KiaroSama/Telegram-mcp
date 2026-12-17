fn schema(value: Value) -> serde_json::Map<String, Value> {
    value.as_object().unwrap().clone()
}
fn basic_schema() -> serde_json::Map<String, Value> {
    schema(
        json!({"type":"object","properties":{"name":{"type":"string"},"limit":{"type":"integer","default":20}},"required":["name"],"additionalProperties":false}),
    )
}

#[test]
fn common_chat_gift_and_message_parity_schemas_publish_dispatchable_defaults() {
    let tools = catalogue().unwrap();
    let tool = |name: &str| tools.iter().find(|tool| tool.name.as_ref() == name).unwrap();
    let common = tool("get_common_chats");
    let mut raw = json!({"user_id":8});
    validate_arguments(&mut raw,&common.input_schema).unwrap();
    assert_eq!(raw["format"],"raw");
    assert_eq!(raw["max_id"],0);
    let mut summary = json!({"user_id":8,"format":"summary","max_id":"9223372036854775807"});
    validate_arguments(&mut summary,&common.input_schema).unwrap();
    assert!(validate_arguments(&mut json!({"user_id":8,"max_id":-1}),&common.input_schema).is_err());
    let gifts=tool("list_peer_gifts");
    let hints=gifts.annotations.as_ref().unwrap();
    assert_eq!(hints.read_only_hint,Some(true));
    assert_eq!(hints.idempotent_hint,Some(true));
    assert_eq!(hints.destructive_hint,Some(false));
    assert_eq!(hints.open_world_hint,Some(true));
    let mut args=json!({"peer_id":"me"});
    validate_arguments(&mut args,&gifts.input_schema).unwrap();
    assert_eq!(args["offset"],"");
    assert_eq!(args["limit"],50);
    for key in ["include_collections","sort_by_value","exclude_unsaved","exclude_saved","exclude_unlimited","exclude_unique","exclude_upgradable","exclude_unupgradable","exclude_hosted"] {
        assert_eq!(args[key],false);
    }
    assert!(validate_arguments(&mut json!({"peer_id":"me","collection_id":0}),&gifts.input_schema).is_err());
    for name in ["create_poll","send_contact","send_scheduled_message","forward_messages"] {
        assert!(tool(name).input_schema["properties"].get("topic_id").is_some());
    }
    for name in ["create_poll","send_contact"] {
        assert_eq!(tool(name).input_schema["properties"]["silent"]["default"],false);
    }
    assert!(tool("forward_messages").input_schema["properties"].get("send_as").is_some());
    assert!(tool("send_file").input_schema["properties"].get("file_name").is_some());
    let get = tool("get_messages");
    let mut by_id=json!({"chat_id":8,"message_ids":[1,"2"]});
    validate_arguments(&mut by_id,&get.input_schema).unwrap();
    assert!(by_id.get("page").is_none());
    assert!(by_id.get("page_size").is_none());
    let mut history=json!({"chat_id":8});
    validate_arguments(&mut history,&get.input_schema).unwrap();
    assert_eq!(history["page"],1);
    assert_eq!(history["page_size"],20);
}

#[test]
fn draft_batch_and_public_post_schemas_enforce_bounds_before_dispatch() {
    let tools = catalogue().unwrap();
    let validate = |name: &str, mut args: Value| {
        let tool = tools.iter().find(|t| t.name.as_ref() == name).unwrap();
        validate_arguments(&mut args, &tool.input_schema).map(|()| args)
    };
    let batch = "get_messages_after_batch";
    let args = validate(batch, json!({"checkpoints":[{"chat_id":"me"}],"limit":500})).unwrap();
    assert_eq!(args["limit"], 500);
    assert!(args.get("limit_per_chat").is_none());
    for rows in [
        json!([]),
        json!([{}]),
        json!([{"chat_id":7,"unexpected":true}]),
        json!([{"chat_id":7,"topic_id":0}]),
        json!([{"chat_id":7,"after_id":-1}]),
        json!(vec![json!({"chat_id":7}); 21]),
    ] {
        assert!(validate(batch, json!({"checkpoints":rows})).is_err());
    }
    assert!(validate("get_drafts", json!({})).unwrap()["topic_id"].is_null());
    for topic in [0, 2147483648_i64] {
        assert!(validate("get_drafts", json!({"chat_id":7,"topic_id":topic})).is_err());
    }
    assert!(validate("search_public_posts", json!({"query":""})).is_err());
    for count in [0, 100, 1000, 1001] {
        let ids = vec![1; count];
        assert_eq!(
            validate(
                "delete_messages_bulk",
                json!({"chat_id":7,"message_ids":ids})
            )
            .is_ok(),
            (1..=1000).contains(&count)
        );
        assert_eq!(
            validate(
                "forward_messages",
                json!({"from_chat_id":7,"to_chat_id":8,"message_ids":ids})
            )
            .is_ok(),
            (1..=1000).contains(&count)
        );
    }
}

#[test]
fn gift_result_projection_preserves_opaque_offsets_and_sanitizes_titles() {
    let temp = tempfile::tempdir().unwrap();
    let state = Arc::new(State::at(temp.path().join("state"), vec![]).unwrap());
    let guard = crate::safeguard::Safeguard::new(state);
    let offset = "  Token\nAa==/Bb  ";
    let page = json!({"next_offset":offset,"gifts":[{"title":"first\nsecond"}]});
    let clean = crate::server::results::project_tool_result(&guard, "default", false, page);
    assert_eq!(clean["next_offset"], offset);
    assert!(!clean["gifts"][0]["title"].as_str().unwrap().contains('\n'));
}

#[test]
fn all_catalogue_tools_have_native_implementations() {
    let tools = catalogue().unwrap();
    let actual: std::collections::BTreeSet<_> = tools.iter().map(|t| t.name.to_string()).collect();
    assert_eq!(actual.len(), 406);
    assert_eq!(actual.len() - crate::tools::secret::TOOL_NAMES.len(), 371);
    assert_eq!(actual.len(), tools.len());
    assert!(actual.contains("send_message"));
    assert!(actual.contains("get_history"));
    assert!(actual.contains("get_poll_results"));
    assert!(actual.contains("get_user_saved_music"));
    assert!(actual.contains("download_user_saved_music"));
    assert!(actual.contains("get_paid_message_requirement"));
    assert!(actual.contains("inspect_paid_media"));
    assert!(actual.contains("buy_paid_media"));
    let ro_names: std::collections::BTreeSet<_> =
        crate::server::catalogue::catalogue_for_mode("read-only")
            .unwrap()
            .into_iter()
            .map(|t| t.name.to_string())
            .collect();
    assert!(ro_names.contains("get_user_saved_music"));
    assert!(ro_names.contains("get_paid_message_requirement"));
    assert!(ro_names.contains("inspect_paid_media"));
    assert!(ro_names.contains("get_post_comments"));
    assert!(ro_names.contains("list_stories"));
    assert!(ro_names.contains("get_stories_feed"));
    assert!(!ro_names.contains("download_user_saved_music"));
    assert!(!ro_names.contains("buy_paid_media"));
    assert!(!ro_names.contains("send_scheduled_messages_now"));
    assert!(!ro_names.contains("set_chat_username"));
    // The same catalogue serves cloud and secret chats.
    for secret_tool in [
        "create_secret_chat",
        "send_secret_message",
        "send_secret_media",
        "delete_secret_chat",
    ] {
        assert!(actual.contains(secret_tool));
    }
    for tool in tools {
        assert!(
            tool.annotations.is_some(),
            "{} is missing capability annotations",
            tool.name
        );
        assert!(
            tool.input_schema.get("properties").is_some(),
            "{} has no argument schema",
            tool.name
        );
    }
}
#[test]
fn schema_defaults_are_applied_before_dispatch() {
    let mut args = json!({"name":"Test"});
    validate_arguments(&mut args, &basic_schema()).unwrap();
    assert_eq!(args["limit"], 20);
}
#[test]
fn schema_explicit_values_are_not_overwritten_by_defaults() {
    let mut args = json!({"name":"Test","limit":7});
    validate_arguments(&mut args, &basic_schema()).unwrap();
    assert_eq!(args["limit"], 7);
}
#[test]
fn schema_requires_object_arguments() {
    let mut args = json!([]);
    assert!(validate_arguments(&mut args, &basic_schema()).is_err());
}
#[test]
fn schema_rejects_missing_required_argument() {
    let mut args = json!({});
    assert!(validate_arguments(&mut args, &basic_schema()).is_err());
}
#[test]
fn schema_rejects_unknown_arguments() {
    let mut args = json!({"name":"Test","typo":true});
    assert!(validate_arguments(&mut args, &basic_schema()).is_err());
}
#[test]
fn schema_rejects_booleans_as_integers() {
    let mut args = json!({"name":"Test","limit":true});
    assert!(validate_arguments(&mut args, &basic_schema()).is_err());
}
#[test]
fn schema_rejects_string_for_strict_integer_field() {
    let mut args = json!({"name":"Test","limit":"20"});
    assert!(validate_arguments(&mut args, &basic_schema()).is_err());
}
#[test]
fn schema_accepts_explicit_optional_null() {
    let s = schema(
        json!({"properties":{"account":{"anyOf":[{"type":"string"},{"type":"null"}]}},"additionalProperties":false}),
    );
    let mut args = json!({"account":null});
    validate_arguments(&mut args, &s).unwrap();
}
#[test]
fn schema_anyof_rejects_nonmatching_type() {
    let s = schema(
        json!({"properties":{"id":{"anyOf":[{"type":"string"},{"type":"integer"}]}},"additionalProperties":false}),
    );
    let mut args = json!({"id":false});
    assert!(validate_arguments(&mut args, &s).is_err());
}
#[test]
fn schema_numeric_bounds_are_enforced() {
    let s = schema(json!({"properties":{"limit":{"type":"integer","minimum":1,"maximum":200}}}));
    for n in [0, 201] {
        let mut args = json!({"limit":n});
        assert!(validate_arguments(&mut args, &s).is_err());
    }
    let mut args = json!({"limit":200});
    validate_arguments(&mut args, &s).unwrap();
}
#[test]
fn schema_array_items_are_checked_recursively() {
    let s = schema(json!({"properties":{"ids":{"type":"array","items":{"type":"integer"}}}}));
    let mut args = json!({"ids":[1,"2"]});
    assert!(validate_arguments(&mut args, &s).is_err());
}
#[test]
fn schema_rejects_oversized_argument_arrays() {
    let s = schema(json!({"properties":{"ids":{"type":"array"}}}));
    let mut args = json!({"ids":vec![0;100001]});
    assert!(validate_arguments(&mut args, &s).is_err());
}
#[test]
fn content_preserves_image_block_payload_and_metadata() {
    let result = content(
        json!({"content":[{"type":"image","data":"AAECAw==","mimeType":"image/png"}],"metadata":{"source":"native"}}),
    );
    let value = serde_json::to_value(result).unwrap();
    assert_eq!(value["content"][0]["type"], "image");
    assert_eq!(value["content"][0]["data"], "AAECAw==");
    assert_eq!(value["content"][0]["mimeType"], "image/png");
    assert!(
        value["content"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["text"].as_str().is_some_and(|s| s.contains("native")))
    );
}
#[test]
fn invalid_native_content_is_returned_as_error() {
    let result = content(json!({"content":[{"type":"unknown"}]}));
    let value = serde_json::to_value(result).unwrap();
    assert_eq!(value["isError"], true);
}
#[test]
fn scalar_content_is_returned_as_text() {
    let result = content(json!({"ok":true,"id":"9223372036854775807"}));
    let value = serde_json::to_value(result).unwrap();
    assert_eq!(value["content"][0]["type"], "text");
    assert!(
        value["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("9223372036854775807")
    );
}
#[test]
fn redaction_removes_internal_credentials_recursively() {
    let mut value = json!({"access_hash":"a","rows":[{"id":"7","auth_key":"b","file_reference":[1],"nested":{"api_hash":"c","phone_code_hash":"d","text":"Visible text"}}]});
    redact_internal(&mut value);
    assert!(value.get("access_hash").is_none());
    assert!(value["rows"][0].get("auth_key").is_none());
    assert!(value["rows"][0].get("file_reference").is_none());
    assert!(value["rows"][0]["nested"].get("api_hash").is_none());
    assert_eq!(value["rows"][0]["id"], "7");
    assert_eq!(value["rows"][0]["nested"]["text"], "Visible text");
}

#[test]
fn selector_none_exposes_only_explicitly_named_tools() {
    let tools = super::catalogue::catalogue_for_mode(" NONE+ send_message ,GET_ME,send_message ")
        .unwrap();
    let names: Vec<&str> = tools.iter().map(|tool| tool.name.as_ref()).collect();
    assert_eq!(names, ["get_me", "send_message"]);
    let write = super::catalogue::catalogue_for_mode("none+save_draft").unwrap();
    assert_eq!(write.len(), 1);
    assert_eq!(write[0].name, "save_draft");
    assert_eq!(write[0].annotations.as_ref().unwrap().read_only_hint, Some(false));
}

#[test]
fn selector_none_requires_a_valid_allowlist_without_exclusions() {
    for mode in [
        "none", "none-get_me", "none+", "none+ , ", "none+,get_me", "none+get_me,",
        "none+get_me,,send_message", "none+unknown", "none+get_me,unknown",
        "none+get_me-send_message", "none+get_me-get_me", "none+get_me+send_message",
        "none++get_me", "none+get-me", "all+get_me",
    ] {
        assert!(super::catalogue::catalogue_for_mode(mode).is_err(), "{mode}");
    }
}

#[test]
fn selector_read_only_uses_annotation_values() {
    let tools = super::catalogue::catalogue_for_mode("read-only").unwrap();
    assert_eq!(tools.len(), 157);
    assert!(tools.iter().any(|t| t.name == "get_history"));
    assert!(
        tools
            .iter()
            .all(|t| t.annotations.as_ref().and_then(|a| a.read_only_hint) == Some(true))
    );
    assert!(!tools.iter().any(|t| t.name == "send_message"));
}
#[test]
fn selector_combined_inclusion_and_exclusion_preserves_read_policy() {
    let tools = super::catalogue::catalogue_for_mode("read-only+send_message-get_me").unwrap();
    assert!(tools.iter().any(|t| t.name == "send_message"));
    assert!(!tools.iter().any(|t| t.name == "get_me"));
    assert!(tools.iter().all(|t| t.name == "send_message"
        || t.annotations.as_ref().and_then(|a| a.read_only_hint) == Some(true)));
}
#[test]
fn selector_exclusion_wins_over_explicit_inclusion() {
    let tools =
        super::catalogue::catalogue_for_mode("read-only+send_message-send_message").unwrap();
    assert!(!tools.iter().any(|t| t.name == "send_message"));
}
#[test]
fn selector_trims_outer_whitespace_and_normalizes_case() {
    let tools = super::catalogue::catalogue_for_mode("  READ-ONLY+SEND_MESSAGE-GET_ME  ").unwrap();
    assert!(tools.iter().any(|t| t.name == "send_message"));
    assert!(!tools.iter().any(|t| t.name == "get_me"));
}
#[test]
fn selector_all_mode_can_exclude_writes() {
    let tools = super::catalogue::catalogue_for_mode("all-delete_message").unwrap();
    assert!(!tools.iter().any(|t| t.name == "delete_message"));
    assert!(tools.iter().any(|t| t.name == "send_message"));
}
#[test]
fn selector_all_mode_rejects_additive_syntax() {
    assert!(super::catalogue::catalogue_for_mode("all+send_message").is_err());
}
#[test]
fn selector_unknown_names_are_not_silently_ignored() {
    for mode in [
        "read-only+unknown_tool",
        "all-unknown_tool",
        "read-only+send_message-unknown_tool",
    ] {
        assert!(
            super::catalogue::catalogue_for_mode(mode).is_err(),
            "Accepted {mode}"
        );
    }
}
#[test]
fn selector_malformed_or_empty_lists_are_rejected() {
    for mode in [
        "read-only+",
        "all-",
        "read-only+send_message,",
        "read-only+send_message,,get_me",
        "read-only+send message",
        "read-only+send_message-",
        "read-only-get_me+send_message",
        "allover",
        "",
    ] {
        assert!(
            super::catalogue::catalogue_for_mode(mode).is_err(),
            "Accepted {mode}"
        );
    }
}
#[test]
fn selector_duplicate_inclusions_do_not_duplicate_tool_descriptors() {
    let tools =
        super::catalogue::catalogue_for_mode("read-only+send_message,send_message").unwrap();
    assert_eq!(tools.iter().filter(|t| t.name == "send_message").count(), 1);
}
#[test]
fn all_nullable_defaults_match_declared_argument_types() {
    for tool in super::catalogue::catalogue_for_mode("all").unwrap() {
        for (key, spec) in tool.input_schema["properties"].as_object().unwrap() {
            if spec.get("default") == Some(&Value::Null) {
                let s = schema(json!({"properties":{key:spec},"additionalProperties":false}));
                let mut args = json!({key:null});
                assert!(
                    validate_arguments(&mut args, &s).is_ok(),
                    "{} default null contradicts argument type for {key}",
                    tool.name
                );
            }
        }
    }
}
