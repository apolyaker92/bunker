use super::*;

#[tokio::test]
async fn server_owners_can_add_members_after_creation() {
    use serde_json::json;
    let app = chat_app().await;
    let (outsider, _) = register(&app, "addadmin").await;
    let (owner, owner_id) = register(&app, "addowner").await;
    let (guest, guest_id) = register(&app, "addguest").await;
    let (_, created) = call(
        &app,
        "POST",
        "/api/servers",
        Some(&owner),
        Some(json!({"name":"Members","members":[]})),
    )
    .await;
    let id = created["server"]["id"].as_i64().unwrap();
    let channels = format!("/api/servers/{id}/channels");
    let (_, made) = call(
        &app,
        "POST",
        &channels,
        Some(&owner),
        Some(json!({"name":"history","kind":"text"})),
    )
    .await;
    let channel = made["channel"]["id"].as_i64().unwrap();
    let messages = format!("/api/channels/{channel}/messages");
    assert_eq!(
        call(
            &app,
            "POST",
            &messages,
            Some(&owner),
            Some(json!({"content":"Before you joined"}))
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        call(&app, "GET", &messages, Some(&guest), None).await.0,
        StatusCode::NOT_FOUND
    );
    let path = format!("/api/servers/{id}/members");
    for token in [&outsider, &guest] {
        assert_eq!(
            call(&app, "POST", &path, Some(token), Some(json!({"members":[guest_id]})))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        call(
            &app,
            "POST",
            &path,
            Some(&owner),
            Some(json!({"members":[guest_id,999999]}))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let (_, list) = call(&app, "GET", "/api/servers", Some(&guest), None).await;
    assert!(list["servers"].as_array().unwrap().is_empty());
    let (status, added) = call(
        &app,
        "POST",
        &path,
        Some(&owner),
        Some(json!({"members":[guest_id,guest_id]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{added}");
    assert_eq!(added["memberIds"].as_array().unwrap().len(), 2);
    let (_, history) = call(&app, "GET", &messages, Some(&guest), None).await;
    assert_eq!(history["messages"][0]["content"], "Before you joined");
    assert_eq!(
        call(
            &app,
            "POST",
            &messages,
            Some(&guest),
            Some(json!({"content":"I am here"}))
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        call(&app, "POST", &path, Some(&owner), Some(json!({"members":[]})))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        call(&app, "POST", &path, Some(&owner), Some(json!({"members":[guest_id]})))
            .await
            .0,
        StatusCode::OK
    );
    let (_, list) = call(&app, "GET", "/api/servers", Some(&owner), None).await;
    assert_eq!(list["servers"][0]["memberIds"].as_array().unwrap().len(), 2);
    let remove = format!("/api/servers/{id}/members/{guest_id}");
    for token in [&guest, &outsider] {
        assert_eq!(
            call(&app, "DELETE", &remove, Some(token), None).await.0,
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        call(
            &app,
            "DELETE",
            &format!("/api/servers/{id}/members/{owner_id}"),
            Some(&owner),
            None
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        call(&app, "DELETE", &remove, Some(&owner), None).await.0,
        StatusCode::OK
    );
    assert_eq!(
        call(&app, "GET", &messages, Some(&guest), None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(
            &app,
            "POST",
            &messages,
            Some(&guest),
            Some(json!({"content":"not allowed"}))
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    let (_, list) = call(&app, "GET", "/api/servers", Some(&guest), None).await;
    assert!(list["servers"].as_array().unwrap().is_empty());
    let (_, list) = call(&app, "GET", "/api/channels", Some(&guest), None).await;
    assert!(
        !list["channels"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["serverId"] == id)
    );
    assert_eq!(call(&app, "GET", &messages, Some(&owner), None).await.0, StatusCode::OK);
    assert_eq!(
        call(&app, "POST", &path, Some(&owner), Some(json!({"members":[guest_id]})))
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(call(&app, "GET", &messages, Some(&guest), None).await.0, StatusCode::OK);
}

#[tokio::test]
async fn private_servers_scope_channels_and_enforce_membership() {
    use serde_json::json;
    let app = chat_app().await;
    // First registered account is a global admin, deliberately outside the group.
    let (outsider, _) = register(&app, "serveroutsider").await;
    let (owner, _) = register(&app, "serverowner").await;
    let (member, member_id) = register(&app, "servermember").await;
    let (status, made) = call(
        &app,
        "POST",
        "/api/servers",
        Some(&owner),
        Some(json!({"name":"Friends","members":[member_id]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{made}");
    let id = made["server"]["id"].as_i64().unwrap();
    assert_eq!(
        call(&app, "DELETE", "/api/servers/home", Some(&owner), None).await.0,
        StatusCode::BAD_REQUEST
    );
    let path = format!("/api/servers/{id}/channels");
    let (_, list) = call(&app, "GET", "/api/servers", Some(&outsider), None).await;
    assert!(list["servers"].as_array().unwrap().is_empty());
    let (_, list) = call(&app, "GET", "/api/servers", Some(&member), None).await;
    assert_eq!(list["servers"][0]["id"], id);
    for token in [&member, &outsider] {
        assert_eq!(
            call(
                &app,
                "POST",
                &path,
                Some(token),
                Some(json!({"name":"general","kind":"text"}))
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
    }
    let (status, made) = call(
        &app,
        "POST",
        &path,
        Some(&owner),
        Some(json!({"name":"general","kind":"text"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{made}");
    let channel = made["channel"]["id"].as_i64().unwrap();
    assert_eq!(made["channel"]["serverId"], id);
    let messages = format!("/api/channels/{channel}/messages");
    assert_eq!(
        call(
            &app,
            "POST",
            &messages,
            Some(&member),
            Some(json!({"content":"private-secret-phrase"}))
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        call(&app, "GET", &messages, Some(&outsider), None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(&app, "POST", &messages, Some(&outsider), Some(json!({"content":"no"})))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    for token in [&owner, &member] {
        let (_, list) = call(&app, "GET", "/api/channels", Some(token), None).await;
        assert!(
            list["channels"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["id"] == channel && c["name"] == "general")
        );
        let (_, found) = call(&app, "GET", "/api/search?q=private-secret-phrase", Some(token), None).await;
        assert_eq!(found["messages"].as_array().unwrap().len(), 1, "{found}");
    }
    let (_, list) = call(&app, "GET", "/api/channels", Some(&outsider), None).await;
    assert!(!list["channels"].as_array().unwrap().iter().any(|c| c["id"] == channel));
    let (_, found) = call(
        &app,
        "GET",
        "/api/search?q=private-secret-phrase",
        Some(&outsider),
        None,
    )
    .await;
    assert!(found["messages"].as_array().unwrap().is_empty(), "{found}");
    assert_eq!(
        call(
            &app,
            "PATCH",
            &format!("/api/channels/{channel}/access"),
            Some(&outsider),
            Some(json!({"private":false}))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        call(
            &app,
            "PATCH",
            &format!("/api/channels/{channel}"),
            Some(&outsider),
            Some(json!({"name":"stolen"}))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            &app,
            "PATCH",
            &format!("/api/channels/{channel}"),
            Some(&owner),
            Some(json!({"name":"renamed"}))
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        call(
            &app,
            "POST",
            &path,
            Some(&owner),
            Some(json!({"name":"renamed","kind":"text"}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let (status, voice) = call(
        &app,
        "POST",
        &path,
        Some(&owner),
        Some(json!({"name":"lounge","kind":"voice"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{voice}");
    // Another server can reuse channel names, independently of Home.
    let (_, another) = call(
        &app,
        "POST",
        "/api/servers",
        Some(&owner),
        Some(json!({"name":"Other","members":[]})),
    )
    .await;
    let other = another["server"]["id"].as_i64().unwrap();
    assert_eq!(
        call(
            &app,
            "POST",
            &format!("/api/servers/{other}/channels"),
            Some(&owner),
            Some(json!({"name":"renamed","kind":"text"}))
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        call(
            &app,
            "POST",
            "/api/servers",
            Some(&owner),
            Some(json!({"name":"Invalid","members":[999999]}))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let (_, list) = call(&app, "GET", "/api/servers", Some(&owner), None).await;
    assert_eq!(list["servers"].as_array().unwrap().len(), 2);
    assert_eq!(
        call(
            &app,
            "DELETE",
            &format!("/api/channels/{channel}"),
            Some(&outsider),
            None
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(&app, "DELETE", &format!("/api/channels/{channel}"), Some(&owner), None)
            .await
            .0,
        StatusCode::OK
    );
    let server_path = format!("/api/servers/{id}");
    for token in [&member, &outsider] {
        assert_eq!(
            call(&app, "DELETE", &server_path, Some(token), None).await.0,
            StatusCode::FORBIDDEN
        );
    }
    let voice_id = voice["channel"]["id"].as_i64().unwrap();
    assert_eq!(
        call(&app, "DELETE", &server_path, Some(&owner), None).await.0,
        StatusCode::OK
    );
    let (_, listed) = call(&app, "GET", "/api/servers", Some(&member), None).await;
    assert!(listed["servers"].as_array().unwrap().is_empty());
    let (_, listed) = call(&app, "GET", "/api/channels", Some(&owner), None).await;
    assert!(
        !listed["channels"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == voice_id || c["serverId"] == id)
    );
    assert!(
        listed["channels"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == "general" && c["serverId"].is_null())
    );
    assert_eq!(
        call(
            &app,
            "POST",
            &path,
            Some(&owner),
            Some(json!({"name":"gone","kind":"text"}))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(&app, "DELETE", "/api/servers/0", Some(&owner), None).await.0,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn only_admins_manage_channels_and_voice_channels_hold_no_messages() {
    let app = chat_app().await;
    let (admin, _) = register(&app, "alex").await;
    let (member, _) = register(&app, "brother").await;
    let make = |token: String, name: &'static str, kind: &'static str| {
        let app = app.clone();
        async move {
            call(
                &app,
                "POST",
                "/api/channels",
                Some(&token),
                Some(serde_json::json!({ "name": name, "kind": kind })),
            )
            .await
        }
    };
    assert_eq!(make(member.clone(), "games", "text").await.0, StatusCode::FORBIDDEN);
    assert_eq!(make(member.clone(), "games", "voice").await.0, StatusCode::FORBIDDEN);
    let (status, voice) = make(admin.clone(), "games", "voice").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(voice["kind"], "voice");
    assert_eq!(make(admin.clone(), "other", "video").await.0, StatusCode::BAD_REQUEST);

    let (_, list) = call(&app, "GET", "/api/channels", Some(&member), None).await;
    let kinds: Vec<_> = list["channels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["kind"].as_str().unwrap())
        .collect();
    assert!(kinds.contains(&"text") && kinds.contains(&"voice"));
    let voice_id = voice["id"].as_i64().unwrap();
    let path = format!("/api/channels/{voice_id}/messages");
    let (status, _) = call(
        &app,
        "POST",
        &path,
        Some(&admin),
        Some(serde_json::json!({ "content": "hi" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(&app, "GET", &path, Some(&admin), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let rename = |token: String, id: i64, name: &'static str| {
        let app = app.clone();
        async move {
            call(
                &app,
                "PATCH",
                &format!("/api/channels/{id}"),
                Some(&token),
                Some(serde_json::json!({ "name": name })),
            )
            .await
            .0
        }
    };
    assert_eq!(rename(member.clone(), voice_id, "arcade").await, StatusCode::FORBIDDEN);
    assert_eq!(rename(admin.clone(), voice_id, "arcade").await, StatusCode::OK);
    assert_eq!(
        rename(admin.clone(), voice_id, "Bad Name").await,
        StatusCode::BAD_REQUEST
    );
    let (status, _) = call(
        &app,
        "DELETE",
        &format!("/api/channels/{voice_id}"),
        Some(&member),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = call(&app, "DELETE", &format!("/api/channels/{voice_id}"), Some(&admin), None).await;
    assert_eq!(status, StatusCode::OK);
    let general = list["channels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["kind"] == "text")
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let (status, _) = call(&app, "DELETE", &format!("/api/channels/{general}"), Some(&admin), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn voice_presence_is_tracked_and_cleared() {
    let pool = db::open_memory().await.unwrap();
    let chat = Arc::new(chat::Chat::new(pool, CODE.into()));
    let state = hub::VoiceState {
        channel_id: 3,
        muted: true,
        sharing: false,
    };
    assert!(chat.hub.set_voice(7, Some(state)));
    assert!(!chat.hub.set_voice(7, Some(state)), "no change is not a change");
    assert_eq!(chat.hub.voice_members(3), vec![7]);
    assert_eq!(chat.hub.voice_snapshot().len(), 1);
    assert!(chat.hub.set_voice(7, None));
    assert!(chat.hub.voice_members(3).is_empty());
}

#[tokio::test]
async fn direct_messages_private_and_read_only_channels() {
    let pool = db::open_memory().await.unwrap();
    let chat = Arc::new(chat::Chat::new(pool, CODE.into()));
    let app = router(Arc::new(AppState { chat: chat.clone() }));
    let (alice, alice_id) = register(&app, "alice").await; // admin
    let (bob, bob_id) = register(&app, "bob").await;
    let (carol, carol_id) = register(&app, "carol").await;
    let channels = |token: String| {
        let app = app.clone();
        async move {
            let (_, list) = call(&app, "GET", "/api/channels", Some(&token), None).await;
            list["channels"].as_array().unwrap().clone()
        }
    };
    let general = channels(alice.clone())
        .await
        .iter()
        .find(|c| c["kind"] == "text")
        .unwrap()["id"]
        .as_i64()
        .unwrap();

    let (status, dm) = call(
        &app,
        "POST",
        "/api/dms",
        Some(&bob),
        Some(serde_json::json!({ "userId": carol_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(dm["dm"], true);
    assert_eq!(dm["peerId"], carol_id);
    let dm_id = dm["id"].as_i64().unwrap();
    let (_, again) = call(
        &app,
        "POST",
        "/api/dms",
        Some(&carol),
        Some(serde_json::json!({ "userId": bob_id })),
    )
    .await;
    assert_eq!(again["id"], dm_id);
    assert_eq!(again["peerId"], bob_id);
    let mut events = chat.hub.subscribe();
    let path = format!("/api/channels/{dm_id}/messages");
    let (status, sent) = call(
        &app,
        "POST",
        &path,
        Some(&bob),
        Some(serde_json::json!({ "content": "secret plans" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let heard = events.try_recv().unwrap();
    assert_eq!(heard.event["audience"], serde_json::json!([bob_id, carol_id]));
    assert!(
        !heard.text.contains("audience"),
        "who else gets it is nobody's business"
    );

    let (status, history) = call(&app, "GET", &path, Some(&carol), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(history["messages"][0]["content"], "secret plans");
    assert_eq!(
        call(&app, "GET", &path, Some(&alice), None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(
            &app,
            "POST",
            &path,
            Some(&alice),
            Some(serde_json::json!({ "content": "hi" }))
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(
            &app,
            "DELETE",
            &format!("/api/messages/{}", sent["id"]),
            Some(&alice),
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert!(!channels(alice.clone()).await.iter().any(|c| c["id"] == dm_id));
    assert!(
        channels(carol.clone())
            .await
            .iter()
            .any(|c| c["id"] == dm_id && c["peerId"] == bob_id)
    );
    let (_, found) = call(&app, "GET", "/api/search?q=secret", Some(&alice), None).await;
    assert!(found["messages"].as_array().unwrap().is_empty());
    let (_, found) = call(&app, "GET", "/api/search?q=secret", Some(&carol), None).await;
    assert_eq!(found["messages"].as_array().unwrap().len(), 1);
    assert_eq!(
        call(&app, "DELETE", &format!("/api/channels/{dm_id}"), Some(&alice), None)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );

    let (_, secret) = call(
        &app,
        "POST",
        "/api/channels",
        Some(&alice),
        Some(serde_json::json!({ "name": "secret" })),
    )
    .await;
    let secret_id = secret["id"].as_i64().unwrap();
    let access = format!("/api/channels/{secret_id}/access");
    assert_eq!(
        call(
            &app,
            "PATCH",
            &access,
            Some(&bob),
            Some(serde_json::json!({ "private": true }))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let (status, _) = call(
        &app,
        "PATCH",
        &access,
        Some(&alice),
        Some(serde_json::json!({ "private": true, "members": [bob_id] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(channels(bob.clone()).await.iter().any(|c| c["id"] == secret_id));
    assert!(!channels(carol.clone()).await.iter().any(|c| c["id"] == secret_id));
    assert!(channels(alice.clone()).await.iter().any(|c| c["id"] == secret_id));
    let spath = format!("/api/channels/{secret_id}/messages");
    assert_eq!(
        call(
            &app,
            "POST",
            &spath,
            Some(&bob),
            Some(serde_json::json!({ "content": "hi" }))
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        call(&app, "GET", &spath, Some(&carol), None).await.0,
        StatusCode::NOT_FOUND
    );
    let (_, members) = call(&app, "GET", &access, Some(&alice), None).await;
    assert_eq!(members["members"], serde_json::json!([bob_id]));

    let (status, _) = call(
        &app,
        "PATCH",
        &format!("/api/channels/{general}/access"),
        Some(&alice),
        Some(serde_json::json!({ "readonly": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let gpath = format!("/api/channels/{general}/messages");
    assert_eq!(
        call(
            &app,
            "POST",
            &gpath,
            Some(&bob),
            Some(serde_json::json!({ "content": "hi" }))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            &app,
            "POST",
            &gpath,
            Some(&alice),
            Some(serde_json::json!({ "content": "announcement" }))
        )
        .await
        .0,
        StatusCode::OK
    );
    let _ = alice_id;

    let (status, _) = call(
        &app,
        "PATCH",
        &format!("/api/channels/{general}"),
        Some(&alice),
        Some(serde_json::json!({ "topic": "Be kind" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let list = channels(bob.clone()).await;
    assert_eq!(list.iter().find(|c| c["id"] == general).unwrap()["topic"], "Be kind");
}

#[tokio::test]
async fn searching_too_fast_is_refused() {
    let app = chat_app().await;
    let (alice, _) = register(&app, "alice").await;
    let mut last = StatusCode::OK;
    for _ in 0..31 {
        last = call(&app, "GET", "/api/search?q=hello", Some(&alice), None).await.0;
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn messages_can_be_replied_to_edited_searched_and_seen() {
    let app = chat_app().await;
    let (alice, _) = register(&app, "alice").await;
    let (bob, _) = register(&app, "bob").await;
    let (_, list) = call(&app, "GET", "/api/channels", Some(&alice), None).await;
    let general = list["channels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["kind"] == "text")
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let path = format!("/api/channels/{general}/messages");
    let say = |token: String, body: serde_json::Value| {
        let app = app.clone();
        let path = path.clone();
        async move { call(&app, "POST", &path, Some(&token), Some(body)).await }
    };
    let (_, first) = say(alice.clone(), serde_json::json!({ "content": "hello world" })).await;
    let id = first["id"].as_i64().unwrap();

    let (status, reply) = say(bob.clone(), serde_json::json!({ "content": "hi back", "replyTo": id })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reply["replyTo"]["id"], id);
    assert_eq!(reply["replyTo"]["content"], "hello world");
    assert_eq!(reply["replyTo"]["author"], "alice");
    let (status, _) = say(bob.clone(), serde_json::json!({ "content": "x", "replyTo": 9999 })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let edit = |token: String, text: &'static str| {
        let app = app.clone();
        async move {
            call(
                &app,
                "PATCH",
                &format!("/api/messages/{id}"),
                Some(&token),
                Some(serde_json::json!({ "content": text })),
            )
            .await
        }
    };
    assert_eq!(edit(bob.clone(), "hacked").await.0, StatusCode::FORBIDDEN);
    assert_eq!(edit(alice.clone(), "   ").await.0, StatusCode::BAD_REQUEST);
    assert_eq!(edit(alice.clone(), "hello brave new world").await.0, StatusCode::OK);
    let (_, history) = call(&app, "GET", &path, Some(&bob), None).await;
    let shown = history["messages"].as_array().unwrap();
    assert_eq!(shown[0]["content"], "hello brave new world");
    assert!(shown[0]["editedAt"].is_i64());
    assert_eq!(shown[1]["replyTo"]["content"], "hello brave new world");

    let (_, found) = call(&app, "GET", "/api/search?q=brave%20world", Some(&bob), None).await;
    assert_eq!(found["messages"].as_array().unwrap().len(), 1);
    let (_, none) = call(&app, "GET", "/api/search?q=%25", Some(&bob), None).await;
    assert_eq!(none["messages"].as_array().unwrap().len(), 0);

    call(&app, "DELETE", &format!("/api/messages/{id}"), Some(&alice), None).await;
    let (_, history) = call(&app, "GET", &path, Some(&bob), None).await;
    assert_eq!(history["messages"][0]["replyTo"]["deleted"], true);
}

#[tokio::test]
async fn emoji_reactions_toggle_and_show_in_history() {
    let app = chat_app().await;
    let (alice, alice_id) = register(&app, "alice").await;
    let (bob, bob_id) = register(&app, "bob").await;
    let (_, list) = call(&app, "GET", "/api/channels", Some(&alice), None).await;
    let general = list["channels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["kind"] == "text")
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let path = format!("/api/channels/{general}/messages");
    let (_, message) = call(
        &app,
        "POST",
        &path,
        Some(&alice),
        Some(serde_json::json!({ "content": "hello" })),
    )
    .await;
    let id = message["id"].as_i64().unwrap();
    let react = |token: String, emoji: &'static str, on: bool| {
        let app = app.clone();
        async move {
            call(
                &app,
                "PUT",
                &format!("/api/messages/{id}/reaction"),
                Some(&token),
                Some(serde_json::json!({ "emoji": emoji, "on": on })),
            )
            .await
            .0
        }
    };

    assert_eq!(react(alice.clone(), "👍", true).await, StatusCode::OK);
    assert_eq!(
        react(alice.clone(), "👍", true).await,
        StatusCode::OK,
        "again is harmless"
    );
    assert_eq!(react(bob.clone(), "👍", true).await, StatusCode::OK);
    assert_eq!(react(bob.clone(), "🎉", true).await, StatusCode::OK);
    assert_eq!(react(bob.clone(), "a", true).await, StatusCode::BAD_REQUEST);
    assert_eq!(react(bob.clone(), "<b>", true).await, StatusCode::BAD_REQUEST);
    assert_eq!(react(bob.clone(), "", true).await, StatusCode::BAD_REQUEST);

    let (_, history) = call(&app, "GET", &path, Some(&alice), None).await;
    let reactions = history["messages"][0]["reactions"].as_array().unwrap();
    assert_eq!(reactions.len(), 2);
    assert_eq!(reactions[0]["emoji"], "👍");
    assert_eq!(reactions[0]["userIds"], serde_json::json!([alice_id, bob_id]));
    assert_eq!(reactions[1]["emoji"], "🎉");

    assert_eq!(react(alice.clone(), "👍", false).await, StatusCode::OK);
    assert_eq!(react(bob.clone(), "🎉", false).await, StatusCode::OK);
    let (_, history) = call(&app, "GET", &path, Some(&alice), None).await;
    let reactions = history["messages"][0]["reactions"].as_array().unwrap();
    assert_eq!(reactions.len(), 1);
    assert_eq!(reactions[0]["userIds"], serde_json::json!([bob_id]));

    let (status, _) = call(
        &app,
        "PUT",
        "/api/messages/9999/reaction",
        Some(&alice),
        Some(serde_json::json!({ "emoji": "👍", "on": true })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        &app,
        "PUT",
        &format!("/api/messages/{id}/reaction"),
        None,
        Some(serde_json::json!({ "emoji": "👍", "on": true })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        call(&app, "DELETE", &format!("/api/messages/{id}"), Some(&alice), None)
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(react(alice, "👍", true).await, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn messages_history_unread_and_delete() {
    let app = chat_app().await;
    let (admin, _) = register(&app, "alex").await;
    let (member, member_id) = register(&app, "brother").await;

    let (_, channels) = call(&app, "GET", "/api/channels", Some(&member), None).await;
    let general = channels["channels"][0]["id"].as_i64().unwrap();
    assert_eq!(channels["channels"][0]["name"], "general");
    let path = format!("/api/channels/{general}/messages");

    for text in ["one", "two", "three"] {
        let (status, _) = call(
            &app,
            "POST",
            &path,
            Some(&admin),
            Some(serde_json::json!({ "content": text })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
    let (status, _) = call(
        &app,
        "POST",
        &path,
        Some(&admin),
        Some(serde_json::json!({ "content": "   " })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (_, channels) = call(&app, "GET", "/api/channels", Some(&member), None).await;
    assert_eq!(channels["channels"][0]["unread"], 3);
    let last = channels["channels"][0]["lastMessageId"].as_i64().unwrap();
    let (status, _) = call(
        &app,
        "POST",
        &format!("/api/channels/{general}/read"),
        Some(&member),
        Some(serde_json::json!({ "messageId": last })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, channels) = call(&app, "GET", "/api/channels", Some(&member), None).await;
    assert_eq!(channels["channels"][0]["unread"], 0);

    let (_, page) = call(&app, "GET", &format!("{path}?limit=2"), Some(&member), None).await;
    let texts: Vec<_> = page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["content"].as_str().unwrap())
        .collect();
    assert_eq!(texts, ["two", "three"]);
    assert_eq!(page["hasMore"], true);
    let oldest = page["messages"][0]["id"].as_i64().unwrap();
    let (_, page) = call(
        &app,
        "GET",
        &format!("{path}?limit=2&before={oldest}"),
        Some(&member),
        None,
    )
    .await;
    assert_eq!(page["messages"][0]["content"], "one");
    assert_eq!(page["hasMore"], false);

    let target = last;
    let (status, _) = call(&app, "DELETE", &format!("/api/messages/{target}"), Some(&member), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = call(&app, "DELETE", &format!("/api/messages/{target}"), Some(&admin), None).await;
    assert_eq!(status, StatusCode::OK);
    let (_, page) = call(&app, "GET", &path, Some(&member), None).await;
    assert_eq!(page["messages"].as_array().unwrap().len(), 2);

    let make = |token: &'static str, name: &'static str| {
        let app = app.clone();
        async move {
            call(
                &app,
                "POST",
                "/api/channels",
                Some(token),
                Some(serde_json::json!({ "name": name })),
            )
            .await
            .0
        }
    };
    let _ = member_id;
    assert_eq!(
        make(Box::leak(member.clone().into_boxed_str()), "games").await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        make(Box::leak(admin.clone().into_boxed_str()), "games").await,
        StatusCode::OK
    );
    assert_eq!(
        make(Box::leak(admin.clone().into_boxed_str()), "Bad Name!").await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        make(Box::leak(admin.clone().into_boxed_str()), "games").await,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn an_event_goes_to_nobody_when_its_audience_is_unknown() {
    let state = chat_state().await;
    let app = router(state.clone());
    let (ann, _) = register(&app, "ann").await;
    let (_, ben) = register(&app, "ben").await;
    let dm = call(
        &app,
        "POST",
        "/api/dms",
        Some(&ann),
        Some(serde_json::json!({ "userId": ben })),
    )
    .await
    .1["id"]
        .as_i64()
        .unwrap();
    let mut events = state.chat.hub.subscribe();
    let secret = serde_json::json!({ "type": "message", "text": "secret" });
    access::publish(&state.chat, dm, secret.clone()).await;
    assert!(events.try_recv().unwrap().event["audience"].is_array());
    access::publish(&state.chat, 99_999, secret.clone()).await;
    state.chat.db.close().await;
    access::publish(&state.chat, dm, secret).await;
    assert!(events.try_recv().is_err());
}

#[tokio::test]
async fn nobody_reads_what_is_not_written_yet() {
    let app = chat_app().await;
    let (ann, _) = register(&app, "ann").await;
    let (ben, _) = register(&app, "ben").await;
    let general = || async {
        let (_, list) = call(&app, "GET", "/api/channels", Some(&ann), None).await;
        list["channels"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["kind"] == "text")
            .unwrap()
            .clone()
    };
    let id = general().await["id"].clone();
    let say = |text: &'static str| {
        call(
            &app,
            "POST",
            Box::leak(format!("/api/channels/{id}/messages").into_boxed_str()),
            Some(&ben),
            Some(serde_json::json!({ "content": text })),
        )
    };
    say("one").await;
    for upto in [1_000_000, 0] {
        assert_eq!(
            call(
                &app,
                "POST",
                &format!("/api/channels/{id}/read"),
                Some(&ann),
                Some(serde_json::json!({ "messageId": upto }))
            )
            .await
            .0,
            StatusCode::OK
        );
        assert_eq!(general().await["unread"], 0);
    }
    say("two").await;
    assert_eq!(general().await["unread"], 1);
}

#[tokio::test]
async fn a_message_sent_again_is_there_once() {
    let app = chat_app().await;
    let (alice, _) = register(&app, "alice").await;
    let (bob, _) = register(&app, "bob").await;
    let path = "/api/channels/1/messages";
    let say = |token: String, body: serde_json::Value| {
        let app = app.clone();
        async move { call(&app, "POST", path, Some(&token), Some(body)).await }
    };
    let poll = serde_json::json!({ "content": "Lunch?", "nonce": "n1", "poll": { "options": ["Yes", "No"] } });
    let (status, first) = say(alice.clone(), poll.clone()).await;
    assert_eq!(status, StatusCode::OK);
    let (status, again) = say(alice.clone(), poll).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first["id"], again["id"]);
    assert_eq!(again["poll"]["options"][1]["text"], "No");
    let same = serde_json::json!({ "content": "hi", "nonce": "n1" });
    assert_ne!(say(bob, same).await.1["id"], first["id"], "everyone has their own");
    let (a, b) = tokio::join!(
        say(alice.clone(), serde_json::json!({ "content": "x", "nonce": "n2" })),
        say(alice.clone(), serde_json::json!({ "content": "x", "nonce": "n2" }))
    );
    assert_eq!(a.1["id"], b.1["id"]);
    let (_, all) = call(&app, "GET", path, Some(&alice), None).await;
    assert_eq!(all["messages"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn what_was_said_before_someone_came_is_not_unread() {
    let app = chat_app().await;
    let (alice, _) = register(&app, "alice").await;
    let say = |text: &'static str| {
        let (app, alice) = (app.clone(), alice.clone());
        async move {
            let body = serde_json::json!({ "content": text });
            call(&app, "POST", "/api/channels/1/messages", Some(&alice), Some(body)).await
        }
    };
    say("before").await;
    let (bob, _) = register(&app, "bob").await;
    let unread = || async {
        let (_, all) = call(&app, "GET", "/api/channels", Some(&bob), None).await;
        all["channels"][0]["unread"].clone()
    };
    assert_eq!(unread().await, 0);
    say("after").await;
    assert_eq!(unread().await, 1);
}

#[tokio::test]
async fn a_channel_change_that_is_refused_changes_nothing() {
    let app = chat_app().await;
    let (admin, _) = register(&app, "alice").await;
    let change = |name: &'static str, topic: String| {
        let (app, admin) = (app.clone(), admin.clone());
        async move {
            let body = serde_json::json!({ "name": name, "topic": topic });
            let status = call(&app, "PATCH", "/api/channels/1", Some(&admin), Some(body)).await.0;
            let (_, all) = call(&app, "GET", "/api/channels", Some(&admin), None).await;
            let c = &all["channels"][0];
            (status, c["name"].clone(), c["topic"].clone())
        }
    };
    let before = "Everyone is welcome";
    assert_eq!(
        change("new", "x".repeat(121)).await,
        (StatusCode::BAD_REQUEST, "general".into(), before.into())
    );
    assert_eq!(
        change("lounge", "x".into()).await,
        (StatusCode::CONFLICT, "general".into(), before.into())
    );
    assert_eq!(
        change("new", "x".into()).await,
        (StatusCode::OK, "new".into(), "x".into())
    );
}
