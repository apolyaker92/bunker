use super::*;
use serde_json::{Value, json};

#[tokio::test]
async fn an_admin_sets_a_forgotten_password() {
    let pool = db::open_memory().await.unwrap();
    let chat = Arc::new(chat::Chat::new(pool, CODE.into()));
    let app = router(Arc::new(AppState { chat: chat.clone() }));
    let (alice, alice_id) = register(&app, "alice").await; // admin
    let (bob, bob_id) = register(&app, "bob").await;
    let set = |token: String, target: i64, password: &'static str| {
        let app = app.clone();
        async move {
            call(
                &app,
                "PUT",
                &format!("/api/admin/users/{target}/password"),
                Some(&token),
                Some(serde_json::json!({ "newPassword": password })),
            )
            .await
            .0
        }
    };
    assert_eq!(
        set(bob.clone(), alice_id, "a brand new one").await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        set(alice.clone(), alice_id, "a brand new one").await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(set(alice.clone(), bob_id, "short").await, StatusCode::BAD_REQUEST);
    assert_eq!(set(alice.clone(), 9999, "a brand new one").await, StatusCode::NOT_FOUND);
    // Bob can't sign in with a new password until it is set, and his old session ends with it.
    let login = |password: &'static str| {
        let app = app.clone();
        async move {
            call(
                &app,
                "POST",
                "/api/auth/login",
                None,
                Some(serde_json::json!({ "username": "bob", "password": password })),
            )
            .await
            .0
        }
    };
    assert_eq!(login("a brand new one").await, StatusCode::UNAUTHORIZED);
    assert_eq!(set(alice.clone(), bob_id, "a brand new one").await, StatusCode::OK);
    assert_eq!(login("a brand new one").await, StatusCode::OK);
    assert_eq!(
        call(&app, "GET", "/api/auth/me", Some(&bob), None).await.0,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn an_admin_changes_a_display_name() {
    let pool = db::open_memory().await.unwrap();
    let chat = Arc::new(chat::Chat::new(pool, CODE.into()).with_owners(vec!["alice".into()]));
    let app = router(Arc::new(AppState { chat: chat.clone() }));
    let (alice, alice_id) = register(&app, "alice").await; // owner
    let (bob, bob_id) = register(&app, "bob").await;
    let (_carol, carol_id) = register(&app, "carol").await;
    moderation::apply_owners(&chat).await;
    let rename = |token: String, target: i64, name: &'static str| {
        let app = app.clone();
        async move {
            call(
                &app,
                "PUT",
                &format!("/api/admin/users/{target}/display-name"),
                Some(&token),
                Some(serde_json::json!({ "displayName": name })),
            )
            .await
            .0
        }
    };
    let name_of = |id: i64| {
        let app = app.clone();
        let token = alice.clone();
        async move {
            let (_, users) = call(&app, "GET", "/api/users", Some(&token), None).await;
            users["users"]
                .as_array()
                .or(users.as_array())
                .unwrap()
                .iter()
                .find(|u| u["id"] == id)
                .unwrap()["displayName"]
                .as_str()
                .unwrap()
                .to_owned()
        }
    };
    assert_eq!(rename(bob.clone(), carol_id, "Caz").await, StatusCode::FORBIDDEN);
    assert_eq!(rename(alice.clone(), carol_id, "   ").await, StatusCode::BAD_REQUEST);
    assert_eq!(rename(alice.clone(), 9999, "Nobody").await, StatusCode::NOT_FOUND);
    assert_eq!(rename(alice.clone(), carol_id, "  Caz  ").await, StatusCode::OK);
    assert_eq!(name_of(carol_id).await, "Caz");
    call(
        &app,
        "PUT",
        &format!("/api/users/{bob_id}/role"),
        Some(&alice),
        Some(serde_json::json!({ "role": "admin" })),
    )
    .await;
    assert_eq!(rename(bob.clone(), carol_id, "Carol").await, StatusCode::OK);
    assert_eq!(rename(bob.clone(), alice_id, "Al").await, StatusCode::FORBIDDEN);
    assert_eq!(name_of(alice_id).await, "alice");
    assert_eq!(rename(alice.clone(), bob_id, "Bobby").await, StatusCode::OK);
    assert_eq!(name_of(bob_id).await, "Bobby");
}

#[tokio::test]
async fn statuses_timeouts_and_the_admin_log() {
    let pool = db::open_memory().await.unwrap();
    let chat = Arc::new(chat::Chat::new(pool, CODE.into()));
    let app = router(Arc::new(AppState { chat: chat.clone() }));
    let (alice, alice_id) = register(&app, "alice").await; // admin
    let (bob, bob_id) = register(&app, "bob").await;
    let (carol, _) = register(&app, "carol").await;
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

    let mut events = chat.hub.subscribe();
    let put_status = |token: String, status: &'static str| {
        let app = app.clone();
        async move {
            call(
                &app,
                "PUT",
                "/api/users/me/status",
                Some(&token),
                Some(serde_json::json!({ "status": status })),
            )
            .await
            .0
        }
    };
    assert_eq!(put_status(bob.clone(), "dnd").await, StatusCode::OK);
    let event: serde_json::Value = serde_json::from_str(events.try_recv().unwrap().text.as_str()).unwrap();
    assert_eq!(event["type"], "status");
    assert_eq!(event["status"], "dnd");
    assert_eq!(put_status(bob.clone(), "invisible").await, StatusCode::BAD_REQUEST);
    let (_, users) = call(&app, "GET", "/api/users", Some(&carol), None).await;
    let bob_row = users["users"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["id"] == bob_id)
        .unwrap()
        .clone();
    assert_eq!(bob_row["status"], "dnd");
    assert_eq!(put_status(bob.clone(), "online").await, StatusCode::OK);
    assert_eq!(chat.hub.status_of(bob_id), "online");

    let timeout = |token: String, target: i64, minutes: i64| {
        let app = app.clone();
        async move {
            call(
                &app,
                "PUT",
                &format!("/api/users/{target}/timeout"),
                Some(&token),
                Some(serde_json::json!({ "minutes": minutes })),
            )
            .await
        }
    };
    assert_eq!(timeout(bob.clone(), bob_id, 10).await.0, StatusCode::FORBIDDEN);
    assert_eq!(timeout(alice.clone(), alice_id, 10).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(timeout(alice.clone(), bob_id, 99999).await.0, StatusCode::BAD_REQUEST);
    let (status, done) = timeout(alice.clone(), bob_id, 10).await;
    assert_eq!(status, StatusCode::OK);
    assert!(done["timeoutUntil"].as_i64().unwrap() > db::now_ms());

    let say = |token: String| {
        let app = app.clone();
        let path = path.clone();
        async move {
            call(
                &app,
                "POST",
                &path,
                Some(&token),
                Some(serde_json::json!({ "content": "hello" })),
            )
            .await
            .0
        }
    };
    assert_eq!(say(bob.clone()).await, StatusCode::FORBIDDEN);
    assert_eq!(call(&app, "GET", &path, Some(&bob), None).await.0, StatusCode::OK);
    assert_eq!(
        raw(&app, "POST", "/api/media?name=a.bin", Some(&bob), vec![1, 2, 3])
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(say(carol.clone()).await, StatusCode::OK, "other people are unaffected");
    let (_, me) = call(&app, "GET", "/api/auth/me", Some(&bob), None).await;
    assert!(me["user"]["timeoutUntil"].as_i64().is_some());
    let (_, as_admin) = call(&app, "GET", "/api/users", Some(&alice), None).await;
    assert!(
        as_admin["users"]
            .as_array()
            .unwrap()
            .iter()
            .find(|u| u["id"] == bob_id)
            .unwrap()["timeoutUntil"]
            .as_i64()
            .is_some()
    );
    let (_, as_member) = call(&app, "GET", "/api/users", Some(&carol), None).await;
    assert!(
        as_member["users"]
            .as_array()
            .unwrap()
            .iter()
            .find(|u| u["id"] == bob_id)
            .unwrap()["timeoutUntil"]
            .is_null()
    );

    assert_eq!(timeout(alice.clone(), bob_id, 0).await.0, StatusCode::OK);
    assert_eq!(say(bob.clone()).await, StatusCode::OK);
    sqlx::query("UPDATE users SET timeout_until = ? WHERE id = ?")
        .bind(db::now_ms() - 1)
        .bind(bob_id)
        .execute(&chat.db)
        .await
        .unwrap();
    assert_eq!(say(bob.clone()).await, StatusCode::OK);

    call(
        &app,
        "PUT",
        &format!("/api/users/{bob_id}/role"),
        Some(&alice),
        Some(serde_json::json!({ "role": "admin" })),
    )
    .await;
    call(
        &app,
        "PUT",
        &format!("/api/users/{bob_id}/role"),
        Some(&alice),
        Some(serde_json::json!({ "role": "member" })),
    )
    .await;
    let (status, log) = call(&app, "GET", "/api/admin/audit", Some(&alice), None).await;
    assert_eq!(status, StatusCode::OK);
    let entries = log["entries"].as_array().unwrap();
    let actions: Vec<_> = entries.iter().map(|e| e["action"].as_str().unwrap()).collect();
    assert_eq!(&actions[..2], ["role", "role"]);
    assert!(actions.contains(&"timeout") && actions.contains(&"timeout_end"));
    assert_eq!(entries[0]["actor"], "alice");
    assert_eq!(entries[0]["target"], "bob");
    assert_eq!(entries[0]["detail"], "member");
    assert_eq!(
        call(&app, "GET", "/api/admin/audit", Some(&bob), None).await.0,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn the_owner_keeps_admin_whatever_other_admins_do() {
    let pool = db::open_memory().await.unwrap();
    let app = router(Arc::new(AppState {
        chat: Arc::new(chat::Chat::new(pool.clone(), CODE.into())),
    }));
    let (alice, alice_id) = register(&app, "alice").await; // the first account: an ordinary admin
    let (bob, bob_id) = register(&app, "bob").await;
    let (carol, carol_id) = register(&app, "carol").await;
    let chat = Arc::new(chat::Chat::new(pool, CODE.into()).with_owners(vec!["Carol".into(), "Zed".into()]));
    moderation::apply_owners(&chat).await;
    let app = router(Arc::new(AppState { chat: chat.clone() }));
    let new = json!({ "username": "zed", "password": "correct horse", "inviteCode": CODE });
    assert_eq!(
        call(&app, "POST", "/api/auth/register", None, Some(new)).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            &app,
            "PATCH",
            "/api/users/me",
            Some(&bob),
            Some(json!({ "username": "ZED" }))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let (_, me) = call(&app, "GET", "/api/auth/me", Some(&carol), None).await;
    assert_eq!(me["user"]["owner"], true);
    assert_eq!(me["user"]["role"], "admin");
    let (_, users) = call(&app, "GET", "/api/users", Some(&bob), None).await;
    let row = |id: i64| {
        users["users"]
            .as_array()
            .unwrap()
            .iter()
            .find(|u| u["id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(row(carol_id)["owner"], true);
    assert_eq!(row(alice_id)["owner"], false);

    let role = |token: String, target: i64, role: &'static str| {
        let app = app.clone();
        async move {
            call(
                &app,
                "PUT",
                &format!("/api/users/{target}/role"),
                Some(&token),
                Some(serde_json::json!({ "role": role })),
            )
            .await
            .0
        }
    };
    assert_eq!(role(alice.clone(), carol_id, "member").await, StatusCode::FORBIDDEN);
    assert_eq!(
        call(
            &app,
            "PUT",
            &format!("/api/users/{carol_id}/disabled"),
            Some(&alice),
            Some(serde_json::json!({ "disabled": true }))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            &app,
            "PUT",
            &format!("/api/users/{carol_id}/timeout"),
            Some(&alice),
            Some(serde_json::json!({ "minutes": 5 }))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(role(carol.clone(), carol_id, "member").await, StatusCode::FORBIDDEN);
    assert_eq!(role(carol.clone(), bob_id, "admin").await, StatusCode::OK);
    assert_eq!(
        role(bob.clone(), carol_id, "member").await,
        StatusCode::FORBIDDEN,
        "a new admin cannot touch the owner"
    );
    assert_eq!(role(carol.clone(), alice_id, "member").await, StatusCode::OK);

    // Owners are decided by the server's setting alone: with it gone, nobody is one.
    sqlx::query("UPDATE users SET role = 'member' WHERE id = ?")
        .bind(carol_id)
        .execute(&chat.db)
        .await
        .unwrap();
    moderation::apply_owners(&chat).await;
    let (_, me) = call(&app, "GET", "/api/auth/me", Some(&carol), None).await;
    assert_eq!(me["user"]["role"], "admin", "the setting restores the owner's admin");
    let bare = chat::Chat::new(chat.db.clone(), CODE.into());
    moderation::apply_owners(&bare).await;
    let (_, me) = call(&app, "GET", "/api/auth/me", Some(&carol), None).await;
    assert_eq!(me["user"]["owner"], false);
}

#[tokio::test]
async fn a_new_server_is_set_up_once_with_the_code_from_its_window() {
    let state = chat_state().await;
    let app = router(state.clone());
    let setup = |code: &str, name: &str| {
        let body =
            json!({"code": code, "name": "Friends", "username": name, "password": "correct horse", "others": true});
        let app = app.clone();
        async move { call(&app, "POST", "/api/setup", None, Some(body)).await }
    };
    // Without a code from the window nobody can, not even with an empty one
    assert_eq!(setup("", "eve").await.0, StatusCode::FORBIDDEN);
    let code = setup::offer(&state.chat).await.unwrap();
    let first = json!({ "username": "eve", "password": "correct horse", "inviteCode": CODE });
    assert_eq!(
        call(&app, "POST", "/api/auth/register", None, Some(first.clone()))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(call(&app, "GET", "/api/setup", None, None).await.1["needed"], true);
    assert_eq!(setup("AAAA-AAAA-AAAA-AAAA", "eve").await.0, StatusCode::FORBIDDEN);
    assert_eq!(setup(&code, "x").await.0, StatusCode::BAD_REQUEST);
    let (one, two) = tokio::join!(setup(&code, "ann"), setup(&code.to_lowercase(), "eve"));
    assert_eq!([one.0, two.0].iter().filter(|s| **s == StatusCode::OK).count(), 1);
    let ann = if one.0 == StatusCode::OK { one.1 } else { two.1 };
    let token = ann["token"].as_str().unwrap().to_owned();
    assert_eq!((&ann["user"]["role"], &ann["problem"]), (&"admin".into(), &Value::Null));
    assert_eq!(call(&app, "GET", "/api/setup", None, None).await.1["needed"], false);
    assert_eq!(setup(&code, "eve").await.0, StatusCode::FORBIDDEN);
    assert!(setup::offer(&state.chat).await.is_none());
    assert_ne!(
        call(&app, "POST", "/api/auth/register", None, Some(first)).await.0,
        StatusCode::FORBIDDEN
    );

    let (_, health) = call(&app, "GET", "/health", None, None).await;
    assert_eq!(health["name"], "Friends");
    assert!(state.chat.settings().other_computers());
    // Whoever set it up stays the owner after a restart
    moderation::apply_owners(&state.chat).await;
    let (_, users) = call(&app, "GET", "/api/users", Some(&token), None).await;
    assert_eq!(users["users"][0]["owner"], true);
}

#[tokio::test]
async fn admins_change_settings_and_invites_and_secrets_stay_inside() {
    let state = chat_state().await;
    let app = router(state.clone());
    let (admin, _) = register(&app, "alice").await;
    let (bob, _) = register(&app, "bob").await;
    for (method, path) in [
        ("GET", "overview"),
        ("GET", "settings"),
        ("PATCH", "settings"),
        ("POST", "calls"),
        ("POST", "invite-code"),
        ("POST", "invites"),
        ("DELETE", "invites"),
    ] {
        let body = (method == "PATCH").then(|| json!({"name": "Mine"}));
        assert_eq!(
            call(&app, method, &format!("/api/admin/{path}"), Some(&bob), body)
                .await
                .0,
            StatusCode::FORBIDDEN,
            "{method} {path}"
        );
    }
    let set = |body: Value| {
        let (app, admin) = (app.clone(), admin.clone());
        async move { call(&app, "PATCH", "/api/admin/settings", Some(&admin), Some(body)).await }
    };
    let (status, shown) = set(json!({"name": "Night shift", "maxUploadMb": 1, "giphyKeys": "giphy-secret", "livekitKeys": "key: livekit-secret"})).await;
    assert_eq!(status, StatusCode::OK, "{shown}");
    assert!(!shown.to_string().contains("secret"), "{shown}");
    assert_eq!((&shown["calls"], &shown["giphyKeys"]), (&true.into(), &1.into()));
    assert_eq!(
        call(&app, "GET", "/api/gifs/config", Some(&bob), None).await.1["search"],
        true
    );
    assert_eq!(call(&app, "GET", "/health", None, None).await.1["voice"], true);
    assert_eq!(
        raw(&app, "POST", "/api/media", Some(&bob), vec![0; 1 << 21]).await.0,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(set(json!({"retentionDays": "soon"})).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(set(json!({"founder": 1})).await.0, StatusCode::BAD_REQUEST);
    // A port that another program has is refused, and nothing is kept
    let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let before = state.chat.settings().addr;
    assert_eq!(
        set(json!({"addr": other.local_addr().unwrap().to_string()})).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        (
            state.chat.settings().addr,
            settings::load(&state.chat.db, |_| None).await.unwrap().addr
        ),
        (before, before)
    );
    let (_, log) = call(&app, "GET", "/api/admin/audit", Some(&admin), None).await;
    assert!(
        log.to_string().contains("giphyKeys") && !log.to_string().contains("secret"),
        "{log}"
    );

    let join = |name: &'static str, code: String| {
        let app = app.clone();
        async move {
            call(
                &app,
                "POST",
                "/api/auth/register",
                None,
                Some(json!({"username": name, "password": "correct horse", "inviteCode": code})),
            )
            .await
            .0
        }
    };
    let code = || async {
        call(&app, "POST", "/api/admin/invites", Some(&admin), None).await.1["code"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let (used, cancelled) = (code().await, code().await);
    assert_eq!(join("carol", used.clone()).await, StatusCode::OK);
    assert_eq!(join("dave", used).await, StatusCode::FORBIDDEN);
    assert_eq!(
        call(&app, "GET", "/api/admin/overview", Some(&admin), None).await.1["openInvites"],
        1
    );
    assert_eq!(
        call(&app, "DELETE", "/api/admin/invites", Some(&admin), None).await.0,
        StatusCode::OK
    );
    assert_eq!(join("dave", cancelled).await, StatusCode::FORBIDDEN);
    assert_eq!(set(json!({"inviteCode": "a-brand-new-code"})).await.0, StatusCode::OK);
    assert_eq!(join("dave", CODE.into()).await, StatusCode::FORBIDDEN);
    assert_eq!(join("dave", "a-brand-new-code".into()).await, StatusCode::OK);
}

#[tokio::test]
async fn only_an_owner_takes_away_an_admins_rights() {
    let pool = db::open_memory().await.unwrap();
    let chat = Arc::new(chat::Chat::new(pool, CODE.into()));
    let app = router(Arc::new(AppState { chat: chat.clone() }));
    let (owner, owner_id) = register(&app, "olga").await;
    let (bob, bob_id) = register(&app, "bob").await;
    let (_, carol_id) = register(&app, "carol").await;
    sqlx::query("UPDATE users SET role = 'admin', owner = (id = ?)")
        .bind(owner_id)
        .execute(&chat.db)
        .await
        .unwrap();
    let put = |who: &str, id: i64, what: &'static str, body: serde_json::Value| {
        let (app, who) = (app.clone(), who.to_owned());
        async move {
            call(&app, "PUT", &format!("/api/users/{id}/{what}"), Some(&who), Some(body))
                .await
                .0
        }
    };
    let member = serde_json::json!({ "role": "member" });
    let off = serde_json::json!({ "disabled": true });
    assert_eq!(put(&bob, carol_id, "role", member.clone()).await, StatusCode::FORBIDDEN);
    assert_eq!(
        put(&bob, carol_id, "disabled", off.clone()).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(put(&owner, carol_id, "role", member.clone()).await, StatusCode::OK);
    assert_eq!(
        put(&bob, carol_id, "disabled", off).await,
        StatusCode::OK,
        "she is a member now"
    );
    assert_eq!(
        put(&bob, bob_id, "role", member).await,
        StatusCode::OK,
        "anyone may step down"
    );
}
