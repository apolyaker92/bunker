use super::*;

/// A stand-in for Giphy's API on a local port.
async fn fake_giphy() -> String {
    use axum::{Json as J, extract::Query as Q, response::IntoResponse, routing::get as g};
    let app = axum::Router::new()
        .route(
            "/v1/gifs/search",
            g(|Q(q): Q<std::collections::HashMap<String, String>>| async move {
                assert_eq!(q["api_key"], "test-key");
                assert_eq!(q["q"], "cats");
                J(serde_json::json!({ "data": [
                    { "id": "a1", "title": "cat jumps", "images": {
                        "fixed_height_small": { "url": "https://media1.giphy.com/media/a1/100.gif" },
                        "downsized": { "url": "https://media1.giphy.com/media/a1/giphy.gif" } } },
                    { "id": "bad", "title": "elsewhere", "images": {
                        "fixed_height_small": { "url": "https://evil.example/x.gif" },
                        "downsized": { "url": "https://evil.example/y.gif" } } },
                    { "id": "plain", "title": "http only", "images": {
                        "fixed_height_small": { "url": "http://media.giphy.com/x.gif" },
                        "downsized": { "url": "http://media.giphy.com/y.gif" } } }
                ]}))
            }),
        )
        .route(
            "/v1/gifs/trending",
            g(|Q(q): Q<std::collections::HashMap<String, String>>| async move {
                // A key named "limited-key" is over its hourly limit.
                if q["api_key"] == "limited-key" {
                    return (axum::http::StatusCode::TOO_MANY_REQUESTS, "slow down")
                        .into_response();
                }
                // Otherwise one GIF whose id says which key was used.
                J(serde_json::json!({ "data": [
                    { "id": q["api_key"], "title": "t", "images": {
                        "fixed_height_small": { "url": "https://media1.giphy.com/media/a/100.gif" },
                        "downsized": { "url": "https://media1.giphy.com/media/a/giphy.gif" } } }
                ]}))
                .into_response()
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{address}")
}

#[tokio::test]
async fn gif_reactions_use_a_gif_already_on_the_server() {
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
    let (_, message) = call(
        &app,
        "POST",
        &format!("/api/channels/{general}/messages"),
        Some(&alice),
        Some(serde_json::json!({ "content": "hello" })),
    )
    .await;
    let id = message["id"].as_i64().unwrap();
    let path = format!("/api/messages/{id}/reaction");
    let react = |token: String, emoji: String, on: bool| {
        let app = app.clone();
        let path = path.clone();
        async move {
            call(
                &app,
                "PUT",
                &path,
                Some(&token),
                Some(serde_json::json!({ "emoji": emoji, "on": on })),
            )
            .await
            .0
        }
    };

    let (_, up) = raw(&app, "POST", "/api/media", Some(&alice), gif()).await;
    let media = up["id"].as_str().unwrap().to_string();
    let reaction = format!("gif:{media}");
    // The one who uploaded it can react with it.
    assert_eq!(
        react(alice.clone(), reaction.clone(), true).await,
        StatusCode::OK
    );
    // Once it is a reaction, anyone can add theirs.
    assert_eq!(
        react(bob.clone(), reaction.clone(), true).await,
        StatusCode::OK
    );
    // Made-up ids, other names and pictures that are not GIFs are refused.
    for bad in [
        "gif:".to_string(),
        "gif:zz".to_string(),
        format!("gif:{}", "0".repeat(32)),
        format!("gif:{}", "A".repeat(32)),
    ] {
        assert_eq!(react(bob.clone(), bad, true).await, StatusCode::BAD_REQUEST);
    }
    let (_, history) = call(
        &app,
        "GET",
        &format!("/api/channels/{general}/messages"),
        Some(&alice),
        None,
    )
    .await;
    let reactions = history["messages"][0]["reactions"].as_array().unwrap();
    assert_eq!(reactions.len(), 1);
    assert_eq!(reactions[0]["emoji"], reaction);
    assert_eq!(reactions[0]["userIds"].as_array().unwrap().len(), 2);
    // Taking it back works without checking the GIF again.
    assert_eq!(react(bob.clone(), reaction, false).await, StatusCode::OK);
}

#[tokio::test]
async fn stickers_can_be_reactions_and_stay_when_the_sticker_is_deleted() {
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
    let (_, message) = call(
        &app,
        "POST",
        &format!("/api/channels/{general}/messages"),
        Some(&alice),
        Some(serde_json::json!({ "content": "hello" })),
    )
    .await;
    let id = message["id"].as_i64().unwrap();
    let (_, sticker) = raw(
        &app,
        "POST",
        "/api/stickers?name=wave",
        Some(&alice),
        png(10),
    )
    .await;
    let sticker_id = sticker["id"].as_i64().unwrap();
    let reaction = format!("stk:{}", sticker["mediaId"].as_str().unwrap());
    let react = |token: String, emoji: String, on: bool| {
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
    assert_eq!(
        react(bob.clone(), reaction.clone(), true).await,
        StatusCode::OK
    );
    for bad in [
        "stk:".to_string(),
        "stk:zz".to_string(),
        format!("stk:{}", "0".repeat(32)),
    ] {
        assert_eq!(react(bob.clone(), bad, true).await, StatusCode::BAD_REQUEST);
    }
    // A picture that is not a sticker cannot be used as one.
    let (_, up) = raw(&app, "POST", "/api/media", Some(&alice), png(10)).await;
    let plain = format!("stk:{}", up["id"].as_str().unwrap());
    assert_eq!(
        react(bob.clone(), plain, true).await,
        StatusCode::BAD_REQUEST
    );
    // Deleting the sticker stops new reactions but keeps the existing one.
    let (status, _) = call(
        &app,
        "DELETE",
        &format!("/api/stickers/{sticker_id}"),
        Some(&alice),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        react(alice.clone(), reaction.clone(), true).await,
        StatusCode::BAD_REQUEST
    );
    let (_, history) = call(
        &app,
        "GET",
        &format!("/api/channels/{general}/messages"),
        Some(&alice),
        None,
    )
    .await;
    assert_eq!(history["messages"][0]["reactions"][0]["emoji"], reaction);
    assert_eq!(react(bob.clone(), reaction, false).await, StatusCode::OK);
}

#[tokio::test]
async fn pictures_and_gifs_attach_to_messages_and_only_to_their_sender() {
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

    // Anything can be uploaded (it is just a file), but only when signed in
    // and not empty.
    assert_eq!(
        raw(&app, "POST", "/api/media", Some(&alice), Vec::new())
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        raw(&app, "POST", "/api/media", None, png(10)).await.0,
        StatusCode::UNAUTHORIZED
    );
    // There is no size limit: a 12 MB picture goes through.
    assert_eq!(
        raw(
            &app,
            "POST",
            "/api/media",
            Some(&alice),
            png(12 * 1024 * 1024)
        )
        .await
        .0,
        StatusCode::OK
    );
    let (status, up) = raw(&app, "POST", "/api/media", Some(&alice), gif()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(up["mime"], "image/gif");
    let media_id = up["id"].as_str().unwrap().to_owned();

    // Before it is sent, only its sender can open it. It is served with its real type.
    assert_eq!(call(&app, "GET", &format!("/api/media/{media_id}"), Some(&bob), None).await.0, StatusCode::NOT_FOUND);
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/media/{media_id}"))
                .header("authorization", format!("Bearer {alice}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "image/gif");
    assert_eq!(response.headers()["x-content-type-options"], "nosniff");
    assert_eq!(
        call(&app, "GET", &format!("/api/media/{media_id}"), None, None)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );

    // Someone else cannot attach it; the sender can, with or without text.
    let (status, _) = call(
        &app,
        "POST",
        &path,
        Some(&bob),
        Some(serde_json::json!({ "attachmentId": media_id })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, message) = call(
        &app,
        "POST",
        &path,
        Some(&alice),
        Some(serde_json::json!({ "content": "look", "attachmentId": media_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(message["attachment"]["mime"], "image/gif");
    assert_eq!(message["content"], "look");
    let (status, _) = call(
        &app,
        "POST",
        &path,
        Some(&alice),
        Some(serde_json::json!({ "attachmentId": "0".repeat(32) })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (_, history) = call(&app, "GET", &path, Some(&bob), None).await;
    assert_eq!(history["messages"][0]["attachment"]["id"], media_id);
    assert!(history["messages"][0]["sticker"].is_null());
}

#[tokio::test]
async fn housekeeping_runs_even_when_chat_is_kept_forever() {
    let pool = db::open_memory().await.unwrap();
    // retention_days stays 0: messages are kept, the rest is not.
    let chat = Arc::new(chat::Chat::new(pool, CODE.into()));
    let now = db::now_ms();
    sqlx::query(
        "INSERT INTO users (username, display_name, password_hash, created_at) \
         VALUES ('keeper', 'Keeper', 'x', ?)",
    )
    .bind(now)
    .execute(&chat.db)
    .await
    .unwrap();
    let user: i64 = sqlx::query_scalar("SELECT id FROM users WHERE username = 'keeper'")
        .fetch_one(&chat.db)
        .await
        .unwrap();
    for (hash, expires) in [("expired", now - 1), ("live", now + 60_000)] {
        sqlx::query(
            "INSERT INTO sessions (token_hash, user_id, created_at, expires_at) \
             VALUES (?, ?, ?, ?)",
        )
        .bind(hash)
        .bind(user)
        .bind(now)
        .bind(expires)
        .execute(&chat.db)
        .await
        .unwrap();
    }
    retention::purge(&chat, now).await.unwrap();
    let kept: Vec<String> = sqlx::query_scalar("SELECT token_hash FROM sessions")
        .fetch_all(&chat.db)
        .await
        .unwrap();
    assert_eq!(kept, ["live"], "only the expired session is deleted");
}

#[tokio::test]
async fn any_file_of_any_size_can_be_attached_and_is_downloaded_not_opened() {
    let pool = db::open_memory().await.unwrap();
    let chat = Arc::new(chat::Chat::new(pool, CODE.into()));
    let app = router(Arc::new(AppState {
        chat: chat.clone(),
    }));
    let (alice, _) = register(&app, "alice").await;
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

    // A 30 MB "zip", with a name that tries to walk out of the folder.
    let mut zip = b"PK\x03\x04".to_vec();
    zip.extend(std::iter::repeat_n(9u8, 30 * 1024 * 1024));
    let (status, up) = raw(
        &app,
        "POST",
        "/api/media?name=..%2F..%2Fevil%22%3A.zip",
        Some(&alice),
        zip.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(up["mime"], "application/octet-stream");
    assert_eq!(up["size"], zip.len());
    assert_eq!(
        up["name"], "evil.zip",
        "path parts and awkward characters are dropped"
    );
    let id = up["id"].as_str().unwrap().to_owned();
    assert!(
        chat.media_dir.join(&id).exists(),
        "it is stored on disk, not in the database"
    );
    let in_db: i64 = sqlx::query_scalar("SELECT LENGTH(data) FROM media WHERE id = ?")
        .bind(&id)
        .fetch_one(&chat.db)
        .await
        .unwrap();
    assert_eq!(in_db, 0);

    // Sent as a message, it carries its name and size.
    let (status, message) = call(
        &app,
        "POST",
        &path,
        Some(&alice),
        Some(serde_json::json!({ "content": "here", "attachmentId": id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(message["attachment"]["name"], "evil.zip");
    assert_eq!(message["attachment"]["size"], zip.len());

    // Downloaded: the whole file, always as a download, never inline.
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/media/{id}"))
                .header("authorization", format!("Bearer {alice}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()["content-type"],
        "application/octet-stream"
    );
    assert!(
        response.headers()["content-disposition"]
            .to_str()
            .unwrap()
            .starts_with("attachment; filename=\"evil.zip\"")
    );
    assert_eq!(response.headers()["x-content-type-options"], "nosniff");
    let body = to_bytes(response.into_body(), 64 * 1024 * 1024)
        .await
        .unwrap();
    assert_eq!(body.len(), zip.len());

    // A script or page cannot masquerade as a picture or be shown by the app.
    let (_, page) = raw(
        &app,
        "POST",
        "/api/media?name=a.html",
        Some(&alice),
        b"<script>alert(1)</script>".to_vec(),
    )
    .await;
    assert_eq!(page["mime"], "application/octet-stream");
    // An optional ceiling can be set for a server that wants one.
    let mut limited = (*chat.settings()).clone();
    limited.max_upload = 1024 * 1024;
    chat.set_settings(limited);
    let capped = raw(
        &app,
        "POST",
        "/api/media",
        Some(&alice),
        vec![7u8; 2 * 1024 * 1024],
    )
    .await
    .0;
    assert_eq!(capped, StatusCode::PAYLOAD_TOO_LARGE);
    let leftovers = std::fs::read_dir(&chat.media_dir)
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".part")
        })
        .count();
    assert_eq!(leftovers, 0, "a refused upload leaves nothing behind");
}

#[tokio::test]
async fn very_large_files_need_an_admins_approval_first() {
    let pool = db::open_memory().await.unwrap();
    // For the test, "very large" is 1 MB.
    let chat = Arc::new(chat::Chat::new(pool, CODE.into()).having(|s| s.approval_bytes = 1024 * 1024));
    let app = router(Arc::new(AppState {
        chat: chat.clone(),
    }));
    let (admin, _) = register(&app, "alex").await;
    let (member, member_id) = register(&app, "brother").await;
    let (other, _) = register(&app, "carol").await;
    let big = || vec![7u8; 2 * 1024 * 1024];
    let small = || vec![7u8; 100 * 1024];

    // Small files are fine; a big one without approval is refused part-way,
    // and nothing is left behind.
    assert_eq!(
        raw(&app, "POST", "/api/media", Some(&member), small())
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        raw(&app, "POST", "/api/media", Some(&member), big())
            .await
            .0,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let leftovers = std::fs::read_dir(&chat.media_dir)
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".part")
        })
        .count();
    assert_eq!(leftovers, 0);
    // Admins never need approval.
    assert_eq!(
        raw(&app, "POST", "/api/media", Some(&admin), big()).await.0,
        StatusCode::OK
    );

    // Asking: only for files over the size, and the health endpoint says what it is.
    let ask = |token: String, size: i64| {
        let app = app.clone();
        async move {
            call(
                &app,
                "POST",
                "/api/uploads/requests",
                Some(&token),
                Some(serde_json::json!({ "name": "../holiday.mkv", "size": size })),
            )
            .await
        }
    };
    assert_eq!(ask(member.clone(), 500).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(
        ask(admin.clone(), 5_000_000).await.0,
        StatusCode::BAD_REQUEST,
        "admins need no approval"
    );
    let (status, request) = ask(member.clone(), 2 * 1024 * 1024).await;
    assert_eq!(status, StatusCode::OK);
    let id = request["id"].as_i64().unwrap();
    assert_eq!(request["status"], "pending");

    // Only admins see the queue or decide; the sender can see their own request.
    assert_eq!(
        call(&app, "GET", "/api/uploads/requests", Some(&member), None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let (_, queue) = call(&app, "GET", "/api/uploads/requests", Some(&admin), None).await;
    assert_eq!(queue["requests"][0]["name"], "holiday.mkv");
    assert_eq!(queue["requests"][0]["userId"], member_id);
    assert_eq!(
        call(
            &app,
            "GET",
            &format!("/api/uploads/requests/{id}"),
            Some(&member),
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        call(
            &app,
            "GET",
            &format!("/api/uploads/requests/{id}"),
            Some(&other),
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    let decide = |token: String, approve: bool| {
        let app = app.clone();
        async move {
            call(
                &app,
                "POST",
                &format!("/api/uploads/requests/{id}/decision"),
                Some(&token),
                Some(serde_json::json!({ "approve": approve })),
            )
            .await
            .0
        }
    };
    assert_eq!(
        decide(member.clone(), true).await,
        StatusCode::FORBIDDEN,
        "a member cannot approve their own"
    );

    // Not approved yet: the id does not unlock the upload.
    let with = |token: String, bytes: Vec<u8>| {
        let app = app.clone();
        async move {
            raw(
                &app,
                "POST",
                &format!("/api/media?approval={id}"),
                Some(&token),
                bytes,
            )
            .await
            .0
        }
    };
    assert_eq!(
        with(member.clone(), big()).await,
        StatusCode::PAYLOAD_TOO_LARGE
    );

    // Approved: it works for the sender, once, and not for anyone else.
    let mut events = chat.hub.subscribe();
    assert_eq!(decide(admin.clone(), true).await, StatusCode::OK);
    assert!(events.try_recv().unwrap().contains("upload_decision"));
    assert_eq!(
        decide(admin.clone(), false).await,
        StatusCode::CONFLICT,
        "decided only once"
    );
    assert_eq!(
        with(other.clone(), big()).await,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(
        with(member.clone(), vec![7u8; 5 * 1024 * 1024]).await,
        StatusCode::PAYLOAD_TOO_LARGE,
        "not much bigger than approved"
    );
    assert_eq!(with(member.clone(), big()).await, StatusCode::OK);
    assert_eq!(
        with(member.clone(), big()).await,
        StatusCode::PAYLOAD_TOO_LARGE,
        "an approval is for one upload"
    );

    // A denied request unlocks nothing; an old approval expires.
    let (_, second) = ask(member.clone(), 2 * 1024 * 1024).await;
    let second_id = second["id"].as_i64().unwrap();
    let (status, _) = call(
        &app,
        "POST",
        &format!("/api/uploads/requests/{second_id}/decision"),
        Some(&admin),
        Some(serde_json::json!({ "approve": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let denied = raw(
        &app,
        "POST",
        &format!("/api/media?approval={second_id}"),
        Some(&member),
        big(),
    )
    .await
    .0;
    assert_eq!(denied, StatusCode::PAYLOAD_TOO_LARGE);
    let (_, third) = ask(member.clone(), 2 * 1024 * 1024).await;
    let third_id = third["id"].as_i64().unwrap();
    call(
        &app,
        "POST",
        &format!("/api/uploads/requests/{third_id}/decision"),
        Some(&admin),
        Some(serde_json::json!({ "approve": true })),
    )
    .await;
    sqlx::query("UPDATE upload_requests SET decided_at = decided_at - ? WHERE id = ?")
        .bind(2 * 24 * 3600 * 1000i64)
        .bind(third_id)
        .execute(&chat.db)
        .await
        .unwrap();
    let expired = raw(
        &app,
        "POST",
        &format!("/api/media?approval={third_id}"),
        Some(&member),
        big(),
    )
    .await
    .0;
    assert_eq!(expired, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn one_approval_cannot_be_spent_by_parallel_uploads() {
    let pool = db::open_memory().await.unwrap();
    let chat = Arc::new(chat::Chat::new(pool, CODE.into()).having(|s| s.approval_bytes = 1024 * 1024));
    let app = router(Arc::new(AppState {
        chat,
    }));
    let (admin, _) = register(&app, "alex").await;
    let (member, _) = register(&app, "brother").await;
    let (_, request) = call(
        &app,
        "POST",
        "/api/uploads/requests",
        Some(&member),
        Some(serde_json::json!({ "name": "holiday.mkv", "size": 2 * 1024 * 1024 })),
    )
    .await;
    let id = request["id"].as_i64().unwrap();
    call(
        &app,
        "POST",
        &format!("/api/uploads/requests/{id}/decision"),
        Some(&admin),
        Some(serde_json::json!({ "approve": true })),
    )
    .await;
    let upload = |app: Router| {
        let member = member.clone();
        async move {
            raw(
                &app,
                "POST",
                &format!("/api/media?approval={id}"),
                Some(&member),
                vec![7u8; 2 * 1024 * 1024],
            )
            .await
            .0
        }
    };
    // Both start before either finishes: exactly one may use the approval.
    let (first, second) = tokio::join!(upload(app.clone()), upload(app.clone()));
    let mut results = [first, second];
    results.sort();
    assert_eq!(
        results,
        [StatusCode::OK, StatusCode::PAYLOAD_TOO_LARGE],
        "one approval, one big upload"
    );
}

#[tokio::test]
async fn audio_and_video_play_in_place_with_seeking_and_links_are_not_fetched_from_home() {
    let app = chat_app().await;
    let (alice, _) = register(&app, "alice").await;
    // A tiny MP4-shaped file: its type comes from the first bytes.
    let mut mp4 = vec![0, 0, 0, 24, b'f', b't', b'y', b'p', b'i', b's', b'o', b'm'];
    mp4.extend((0..200u8).collect::<Vec<_>>());
    let (status, up) = raw(
        &app,
        "POST",
        "/api/media?name=clip.mp4",
        Some(&alice),
        mp4.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(up["mime"], "video/mp4");
    let id = up["id"].as_str().unwrap();
    let get = |range: Option<&'static str>| {
        let app = app.clone();
        let token = alice.clone();
        let uri = format!("/api/media/{id}");
        async move {
            let mut request = axum::http::Request::builder()
                .method("GET")
                .uri(uri)
                .header("authorization", format!("Bearer {token}"));
            if let Some(range) = range {
                request = request.header("range", range);
            }
            let response = tower::ServiceExt::oneshot(
                app,
                request.body(axum::body::Body::empty()).unwrap(),
            )
            .await
            .unwrap();
            let status = response.status();
            let headers = response.headers().clone();
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            (status, headers, body)
        }
    };
    let (status, headers, body) = get(None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "video/mp4");
    assert_eq!(headers["content-disposition"], "inline");
    assert_eq!(headers["accept-ranges"], "bytes");
    assert_eq!(body.len(), mp4.len());
    // Seeking: a piece, the tail, and a request past the end.
    let (status, headers, body) = get(Some("bytes=10-19")).await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(&body[..], &mp4[10..20]);
    assert_eq!(
        headers["content-range"],
        format!("bytes 10-19/{}", mp4.len())
    );
    let (_, _, tail) = get(Some("bytes=-5")).await;
    assert_eq!(&tail[..], &mp4[mp4.len() - 5..]);
    let (status, _, _) = get(Some("bytes=9999-")).await;
    assert_eq!(status, StatusCode::RANGE_NOT_SATISFIABLE);
    // Anything that is not recognised audio, video or a picture stays a download.
    let (_, other) = raw(
        &app,
        "POST",
        "/api/media?name=run.exe",
        Some(&alice),
        b"MZ\x90\x00 not media".to_vec(),
    )
    .await;
    let (_, headers, _) = {
        let app = app.clone();
        let token = alice.clone();
        let request = axum::http::Request::builder()
            .uri(format!("/api/media/{}", other["id"].as_str().unwrap()))
            .header("authorization", format!("Bearer {token}"))
            .body(axum::body::Body::empty())
            .unwrap();
        let response = tower::ServiceExt::oneshot(app, request).await.unwrap();
        (response.status(), response.headers().clone(), ())
    };
    assert!(
        headers["content-disposition"]
            .to_str()
            .unwrap()
            .starts_with("attachment")
    );

    // The server never fetches addresses inside the home network.
    for target in [
        "http://127.0.0.1:1/",
        "http://192.168.1.1/",
        "http://localhost/",
        "ftp://example.com/",
        "http://[::1]/",
    ] {
        let (status, _) = call(
            &app,
            "GET",
            &format!(
                "/api/preview?url={}",
                target.replace(':', "%3A").replace('/', "%2F")
            ),
            Some(&alice),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{target}");
    }
    assert_eq!(
        call(
            &app,
            "GET",
            "/api/preview?url=http%3A%2F%2Fexample.com",
            None,
            None
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn a_surge_of_uploads_stops_everyone_until_an_admin_resumes() {
    let pool = db::open_memory().await.unwrap();
    // For the test: 3 MB within an hour is a surge.
    let chat = Arc::new(chat::Chat::new(pool, CODE.into()).having(|s| s.burst_bytes = 3 * 1024 * 1024));
    let app = router(Arc::new(AppState {
        chat: chat.clone(),
    }));
    let (admin, _) = register(&app, "alex").await;
    let (member, _) = register(&app, "brother").await;
    let (other, _) = register(&app, "carol").await;
    let mb = |n: usize| vec![7u8; n * 1024 * 1024];
    let state = |token: String| {
        let app = app.clone();
        async move {
            call(&app, "GET", "/api/uploads/state", Some(&token), None)
                .await
                .1
        }
    };

    // Admins can upload freely (and it does not count), small files are fine.
    assert_eq!(
        raw(&app, "POST", "/api/media?name=a.bin", Some(&admin), mb(5))
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        raw(
            &app,
            "POST",
            "/api/media?name=one.bin",
            Some(&member),
            mb(2)
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(state(member.clone()).await["paused"], false);

    // The upload that tips the total over is stopped part-way, and everyone is paused.
    let mut events = chat.hub.subscribe();
    assert_eq!(
        raw(
            &app,
            "POST",
            "/api/media?name=two.bin",
            Some(&member),
            mb(2)
        )
        .await
        .0,
        StatusCode::LOCKED
    );
    assert!(events.try_recv().unwrap().contains("uploads_state"));
    let leftovers = std::fs::read_dir(&chat.media_dir)
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".part")
        })
        .count();
    assert_eq!(leftovers, 0, "the stopped upload leaves nothing behind");
    assert_eq!(state(member.clone()).await["paused"], true);
    // While paused nobody can upload, not even an admin or someone else.
    for token in [&member, &other, &admin] {
        assert_eq!(
            raw(&app, "POST", "/api/media", Some(token), mb(1)).await.0,
            StatusCode::LOCKED
        );
    }

    // Members see only that it is paused; admins see why and the history.
    assert!(state(member.clone()).await.get("reason").is_none());
    let admin_view = state(admin.clone()).await;
    assert!(admin_view["reason"].as_str().unwrap().contains("minutes"));
    assert_eq!(
        call(&app, "GET", "/api/uploads/history", Some(&member), None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let (_, history) = call(&app, "GET", "/api/uploads/history", Some(&admin), None).await;
    let uploads = history["uploads"].as_array().unwrap();
    assert_eq!(
        uploads.len(),
        2,
        "the admin's file and the member's first file"
    );
    assert_eq!(uploads[0]["name"], "one.bin");
    assert_eq!(uploads[0]["counted"], true);
    assert_eq!(uploads[1]["byAdmin"], true);
    assert_eq!(uploads[1]["counted"], false);
    assert_eq!(
        history["byPerson"][0]["by"], "alex",
        "largest sender first"
    );

    // Only an admin can switch it back on, and what was counted does not count again.
    assert_eq!(
        call(&app, "POST", "/api/uploads/resume", Some(&member), None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(&app, "POST", "/api/uploads/resume", Some(&admin), None)
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(state(member.clone()).await["paused"], false);
    assert_eq!(
        raw(
            &app,
            "POST",
            "/api/media?name=three.bin",
            Some(&member),
            mb(2)
        )
        .await
        .0,
        StatusCode::OK
    );

    // An admin can also pause by hand.
    assert_eq!(
        call(&app, "POST", "/api/uploads/pause", Some(&admin), None)
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        raw(&app, "POST", "/api/media", Some(&other), mb(1)).await.0,
        StatusCode::LOCKED
    );
}

#[tokio::test]
async fn old_messages_and_the_files_only_they_used_are_deleted_after_the_retention_period() {
    let pool = db::open_memory().await.unwrap();
    let chat = Arc::new(chat::Chat::new(pool.clone(), CODE.into()).having(|s| s.retention_days = 30));
    let app = router(Arc::new(AppState {
        chat: chat.clone(),
    }));
    let (alice, _) = register(&app, "alice").await;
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
    let day = 24 * 60 * 60 * 1000i64;

    // Four messages: old text with a reaction, old with a file only it uses,
    // old with a GIF that was sent again recently, and a recent one.
    let (_, old_text) = call(
        &app,
        "POST",
        &path,
        Some(&alice),
        Some(serde_json::json!({ "content": "ancient" })),
    )
    .await;
    let (status, _) = call(
        &app,
        "PUT",
        &format!("/api/messages/{}/reaction", old_text["id"]),
        Some(&alice),
        Some(serde_json::json!({ "emoji": "👍", "on": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, file) = raw(
        &app,
        "POST",
        "/api/media?name=old.zip",
        Some(&alice),
        vec![5u8; 1000],
    )
    .await;
    let file_id = file["id"].as_str().unwrap().to_owned();
    let (_, old_file) = call(
        &app,
        "POST",
        &path,
        Some(&alice),
        Some(serde_json::json!({ "attachmentId": file_id })),
    )
    .await;
    let (_, shared) = raw(&app, "POST", "/api/media?name=cat.gif", Some(&alice), gif()).await;
    let gif_id = shared["id"].as_str().unwrap().to_owned();
    let (_, old_gif) = call(
        &app,
        "POST",
        &path,
        Some(&alice),
        Some(serde_json::json!({ "attachmentId": gif_id })),
    )
    .await;
    // Make those three (and their uploads) 40 days old.
    for id in [&old_text["id"], &old_file["id"], &old_gif["id"]] {
        sqlx::query("UPDATE messages SET created_at = created_at - ? WHERE id = ?")
            .bind(40 * day)
            .bind(id.as_i64().unwrap())
            .execute(&pool)
            .await
            .unwrap();
    }
    sqlx::query("UPDATE media SET created_at = created_at - ?")
        .bind(40 * day)
        .execute(&pool)
        .await
        .unwrap();
    // The GIF is sent again now, so it is still in use.
    let (status, _) = call(
        &app,
        "POST",
        &path,
        Some(&alice),
        Some(serde_json::json!({ "attachmentId": gif_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // A sticker made long ago must survive.
    let (_, sticker) = raw(
        &app,
        "POST",
        "/api/stickers?name=keep",
        Some(&alice),
        png(40),
    )
    .await;
    sqlx::query("UPDATE media SET created_at = created_at - ? WHERE kind = 'sticker'")
        .bind(90 * day)
        .execute(&pool)
        .await
        .unwrap();
    let _ = sticker;
    // An unfinished upload from a while ago.
    std::fs::create_dir_all(&chat.media_dir).unwrap();
    let stale = chat.media_dir.join("deadbeef.part");
    std::fs::write(&stale, b"half").unwrap();
    let two_days_ago =
        std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 24 * 3600);
    std::fs::File::options()
        .write(true)
        .open(&stale)
        .unwrap()
        .set_modified(two_days_ago)
        .unwrap();

    let mut events = chat.hub.subscribe();
    let done = retention::purge(&chat, db::now_ms()).await.unwrap();
    assert_eq!(done.messages, 3);
    assert_eq!(
        done.files, 1,
        "only the old zip is unused; the GIF is in use again"
    );

    let (_, history) = call(&app, "GET", &path, Some(&alice), None).await;
    let remaining = history["messages"].as_array().unwrap();
    assert_eq!(remaining.len(), 1, "only the recent GIF message is left");
    assert_eq!(remaining[0]["attachment"]["id"], gif_id);
    assert!(
        !chat.media_dir.join(&file_id).exists(),
        "the old file is gone from disk"
    );
    assert!(
        chat.media_dir.join(&gif_id).exists(),
        "the GIF still in use stays"
    );
    assert!(!stale.exists(), "an abandoned partial upload is cleaned up");
    let reactions: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM reactions")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(reactions, 0, "reactions went with their message");
    let (_, stickers) = call(&app, "GET", "/api/stickers", Some(&alice), None).await;
    assert_eq!(
        stickers["stickers"].as_array().unwrap().len(),
        1,
        "stickers are kept"
    );
    // Open apps are told.
    let event = events.try_recv().expect("a purge event");
    assert!(event.contains("\"purge\""));
    // Running it again finds nothing; a period of 0 keeps everything.
    assert_eq!(
        retention::purge(&chat, db::now_ms()).await.unwrap(),
        retention::Purged::default()
    );
    let forever = chat::Chat::new(pool.clone(), CODE.into());
    assert_eq!(
        retention::purge(&forever, db::now_ms() + 400 * day)
            .await
            .unwrap(),
        retention::Purged::default()
    );
}

#[test]
fn only_giphys_own_https_hosts_are_trusted() {
    use crate::gifs::allowed_host;
    assert!(allowed_host("https://media0.giphy.com/media/x/giphy.gif"));
    assert!(allowed_host("https://media.giphy.com/media/x/giphy.gif"));
    assert!(allowed_host("https://i.giphy.com/x.gif"));
    assert!(!allowed_host("http://media.giphy.com/x.gif"));
    assert!(!allowed_host("https://evil.example/media.giphy.com/x.gif"));
    assert!(!allowed_host("https://media.giphy.com.evil.example/x.gif"));
    assert!(!allowed_host("https://mediaX.evil.giphy.com.example/x.gif"));
    assert!(!allowed_host(
        "https://user@media.giphy.com@evil.example/x.gif"
    ));
    assert!(!allowed_host("not a url"));
}

#[tokio::test]
async fn the_gif_browser_lists_shared_gifs_and_searches_giphy_when_a_key_is_set() {
    let state = chat_state().await;
    let app = router(state.clone());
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

    // Alice shares a GIF and a PNG; only the GIF is in the browser.
    let (_, up) = raw(&app, "POST", "/api/media", Some(&alice), gif()).await;
    let gif_id = up["id"].as_str().unwrap().to_owned();
    let (_, pic) = raw(&app, "POST", "/api/media", Some(&alice), png(20)).await;
    for id in [&gif_id, pic["id"].as_str().unwrap()] {
        let (status, _) = call(
            &app,
            "POST",
            &path,
            Some(&alice),
            Some(serde_json::json!({ "attachmentId": id })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
    let (status, shared) = call(&app, "GET", "/api/gifs/shared", Some(&bob), None).await;
    assert_eq!(status, StatusCode::OK);
    let gifs = shared["gifs"].as_array().unwrap();
    assert_eq!(gifs.len(), 1);
    assert_eq!(gifs[0]["mediaId"], gif_id);
    assert_eq!(gifs[0]["by"], "alice");
    assert_eq!(
        call(&app, "GET", "/api/gifs/shared", None, None).await.0,
        StatusCode::UNAUTHORIZED
    );

    // Bob can send Alice's GIF himself (it is already shared)...
    let (status, message) = call(
        &app,
        "POST",
        &path,
        Some(&bob),
        Some(serde_json::json!({ "attachmentId": gif_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(message["attachment"]["id"], gif_id);
    // ...but not a picture that was only uploaded and never posted.
    let (_, private) = raw(&app, "POST", "/api/media", Some(&alice), gif()).await;
    let (status, _) = call(
        &app,
        "POST",
        &path,
        Some(&bob),
        Some(serde_json::json!({ "attachmentId": private["id"] })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Favoriting puts a GIF in everyone's "Shared here" list.
    let favorite = |token: String, id: String| {
        let app = app.clone();
        async move {
            call(
                &app,
                "POST",
                "/api/gifs/favorites",
                Some(&token),
                Some(serde_json::json!({ "mediaId": id })),
            )
            .await
            .0
        }
    };
    // Alice's unposted upload is private to her.
    assert_eq!(
        favorite(bob.clone(), private["id"].as_str().unwrap().into()).await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        favorite(alice.clone(), private["id"].as_str().unwrap().into()).await,
        StatusCode::OK
    );
    let (_, shared) = call(&app, "GET", "/api/gifs/shared", Some(&bob), None).await;
    let listed = shared["gifs"].as_array().unwrap();
    assert_eq!(listed.len(), 2, "the favorite joins the shared GIF");
    assert_eq!(listed[0]["mediaId"], private["id"]);
    assert_eq!(listed[0]["favorite"], true);
    assert_eq!(listed[1]["favorite"], false);
    // Bob can favorite what is already shared, but not take away Alice's favorite.
    assert_eq!(favorite(bob.clone(), gif_id.clone()).await, StatusCode::OK);
    let remove = |token: String, id: String| {
        let app = app.clone();
        async move {
            call(
                &app,
                "DELETE",
                &format!("/api/gifs/favorites/{id}"),
                Some(&token),
                None,
            )
            .await
            .0
        }
    };
    assert_eq!(
        remove(bob.clone(), private["id"].as_str().unwrap().into()).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        remove(alice.clone(), private["id"].as_str().unwrap().into()).await,
        StatusCode::OK
    );
    assert_eq!(
        remove(alice.clone(), private["id"].as_str().unwrap().into()).await,
        StatusCode::NOT_FOUND
    );
    let (_, shared) = call(&app, "GET", "/api/gifs/shared", Some(&bob), None).await;
    assert_eq!(shared["gifs"].as_array().unwrap().len(), 1);

    // Search is off without a key...
    let (_, config) = call(&app, "GET", "/api/gifs/config", Some(&bob), None).await;
    assert_eq!(config["search"], false);
    assert_eq!(
        call(&app, "GET", "/api/gifs/search?q=cats", Some(&bob), None)
            .await
            .0,
        StatusCode::SERVICE_UNAVAILABLE
    );

    // ...and on with one, returning only results on Giphy's own https hosts.
    let base = fake_giphy().await;
    let with_keys = |keys: &[&str]| {
        crate::build_router(state.clone(), RouterConfig {
            giphy: Arc::new(gifs::GiphyConfig::new(
                base.clone(),
                keys.iter().map(|key| (*key).to_owned()).collect(),
            )),
            ..Default::default()
        })
    };
    let app = with_keys(&["test-key"]);
    let (_, config) = call(&app, "GET", "/api/gifs/config", Some(&bob), None).await;
    assert_eq!(config["search"], true);
    let (status, found) = call(&app, "GET", "/api/gifs/search?q=cats", Some(&bob), None).await;
    assert_eq!(status, StatusCode::OK, "{found}");
    let results = found["gifs"].as_array().unwrap();
    assert_eq!(results.len(), 1, "other hosts and plain http are dropped");
    assert_eq!(results[0]["id"], "a1");
    assert_eq!(
        results[0]["url"],
        "https://media1.giphy.com/media/a1/giphy.gif"
    );
    assert_eq!(results[0]["title"], "cat jumps");
    // No words: trending.
    let (status, trending) = call(&app, "GET", "/api/gifs/search", Some(&bob), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(trending["gifs"][0]["id"], "test-key");

    // Two keys: when the first is over its limit the next one is used, and the
    // first rests instead of being asked again.
    let app = with_keys(&["limited-key", "good-key"]);
    let (status, rotated) = call(&app, "GET", "/api/gifs/search", Some(&bob), None).await;
    assert_eq!(status, StatusCode::OK, "{rotated}");
    assert_eq!(rotated["gifs"][0]["id"], "good-key");
    let (_, again) = call(&app, "GET", "/api/gifs/search", Some(&bob), None).await;
    assert_eq!(again["gifs"][0]["id"], "good-key");
    let app = with_keys(&["limited-key"]);
    for _ in 0..2 {
        let (status, _) = call(&app, "GET", "/api/gifs/search", Some(&bob), None).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    }
}

#[tokio::test]
async fn anyone_can_make_stickers_and_send_them() {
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

    // A member (not just the admin) makes one; it is checked like any picture.
    assert_eq!(
        raw(
            &app,
            "POST",
            "/api/stickers?name=big",
            Some(&bob),
            png(600 * 1024)
        )
        .await
        .0,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(
        raw(
            &app,
            "POST",
            "/api/stickers?name=junk",
            Some(&bob),
            b"nope".to_vec()
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        raw(&app, "POST", "/api/stickers?name=", Some(&bob), png(10))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let (status, sticker) = raw(
        &app,
        "POST",
        "/api/stickers?name=wave",
        Some(&bob),
        png(100),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(sticker["name"], "wave");
    let id = sticker["id"].as_i64().unwrap();

    // Everyone sees it in the list.
    let (_, stickers) = call(&app, "GET", "/api/stickers", Some(&alice), None).await;
    assert_eq!(stickers["stickers"].as_array().unwrap().len(), 1);

    // Sent on its own, not with text or a picture.
    let (status, message) = call(
        &app,
        "POST",
        &path,
        Some(&alice),
        Some(serde_json::json!({ "stickerId": id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(message["sticker"]["name"], "wave");
    assert_eq!(message["sticker"]["mediaId"], sticker["mediaId"]);
    let (status, _) = call(
        &app,
        "POST",
        &path,
        Some(&alice),
        Some(serde_json::json!({ "stickerId": id, "content": "hi" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(
        &app,
        "POST",
        &path,
        Some(&alice),
        Some(serde_json::json!({ "stickerId": 9999 })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Only the maker or an admin deletes it. Old messages keep showing it.
    let (_, other) = raw(
        &app,
        "POST",
        "/api/stickers?name=mine",
        Some(&alice),
        png(50),
    )
    .await;
    let other_id = other["id"].as_i64().unwrap();
    let (carol, _) = register(&app, "carol").await;
    assert_eq!(
        call(
            &app,
            "DELETE",
            &format!("/api/stickers/{id}"),
            Some(&carol),
            None
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            &app,
            "DELETE",
            &format!("/api/stickers/{id}"),
            Some(&bob),
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        call(
            &app,
            "DELETE",
            &format!("/api/stickers/{other_id}"),
            Some(&alice),
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, stickers) = call(&app, "GET", "/api/stickers", Some(&alice), None).await;
    assert!(stickers["stickers"].as_array().unwrap().is_empty());
    let (status, _) = call(
        &app,
        "POST",
        &path,
        Some(&alice),
        Some(serde_json::json!({ "stickerId": id })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "a deleted sticker cannot be sent"
    );
    let (_, history) = call(&app, "GET", &path, Some(&alice), None).await;
    assert_eq!(history["messages"][0]["sticker"]["name"], "wave");
}

#[tokio::test]
async fn anyone_can_star_a_sticker_for_the_whole_server() {
    let app = chat_app().await;
    let (alice, _) = register(&app, "alice").await;
    let (bob, _) = register(&app, "bob").await;
    let (_, sticker) = raw(
        &app,
        "POST",
        "/api/stickers?name=wave",
        Some(&alice),
        png(10),
    )
    .await;
    let id = sticker["id"].as_i64().unwrap();
    assert_eq!(sticker["favorite"], false);
    let star = |token: String, id: i64, on: bool| {
        let app = app.clone();
        async move {
            call(
                &app,
                "PUT",
                &format!("/api/stickers/{id}/favorite"),
                Some(&token),
                Some(serde_json::json!({ "on": on })),
            )
            .await
            .0
        }
    };
    assert_eq!(star(bob.clone(), id, true).await, StatusCode::OK);
    assert_eq!(star(bob.clone(), id, true).await, StatusCode::OK);
    let (_, list) = call(&app, "GET", "/api/stickers", Some(&alice), None).await;
    assert_eq!(list["stickers"][0]["favorite"], true, "everyone sees it");
    assert_eq!(star(alice.clone(), id, false).await, StatusCode::OK);
    let (_, list) = call(&app, "GET", "/api/stickers", Some(&bob), None).await;
    assert_eq!(list["stickers"][0]["favorite"], false);
    assert_eq!(star(bob.clone(), 9999, true).await, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn favorite_gifs_have_their_own_list() {
    let app = chat_app().await;
    let (alice, _) = register(&app, "alice").await;
    let (bob, _) = register(&app, "bob").await;
    let (_, up) = raw(&app, "POST", "/api/media", Some(&alice), gif()).await;
    let media = up["id"].as_str().unwrap().to_string();
    let (_, none) = call(&app, "GET", "/api/gifs/favorites", Some(&bob), None).await;
    assert!(none["gifs"].as_array().unwrap().is_empty());
    let (status, _) = call(
        &app,
        "POST",
        "/api/gifs/favorites",
        Some(&alice),
        Some(serde_json::json!({ "mediaId": media })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, list) = call(&app, "GET", "/api/gifs/favorites", Some(&bob), None).await;
    let gifs = list["gifs"].as_array().unwrap();
    assert_eq!(gifs.len(), 1, "everyone sees a favorite");
    assert_eq!(gifs[0]["mediaId"], media);
    assert_eq!(gifs[0]["favorite"], true);
    assert_eq!(gifs[0]["by"], "alice");
}

#[tokio::test]
async fn emoji_have_one_name_each_and_only_their_maker_or_an_admin_removes_them() {
    let app = chat_app().await;
    let (admin, _) = register(&app, "admin").await;
    let (bob, _) = register(&app, "bob").await;
    let (eve, _) = register(&app, "eve").await;
    let make = |who: String, name: &str, picture: Vec<u8>| {
        let (app, uri) = (app.clone(), format!("/api/emojis?name={name}"));
        async move { raw(&app, "POST", &uri, Some(&who), picture).await }
    };
    let (status, made) = make(bob.clone(), "Party_1", png(10)).await;
    assert_eq!((status, made["name"].as_str()), (StatusCode::OK, Some("party_1")));
    assert_eq!(make(eve.clone(), "party_1", png(10)).await.0, StatusCode::CONFLICT);
    for bad in ["x", "two%20words", "caf%C3%A9", "a:b", &"a".repeat(33)] {
        assert_eq!(make(eve.clone(), bad, png(10)).await.0, StatusCode::BAD_REQUEST, "{bad}");
    }
    assert_eq!(make(eve.clone(), "text", b"hello".to_vec()).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(make(eve.clone(), "big", png(crate::emojis::MAX_BYTES + 1)).await.0, StatusCode::PAYLOAD_TOO_LARGE);

    let (_, list) = call(&app, "GET", "/api/channels", Some(&bob), None).await;
    let general = list["channels"].as_array().unwrap().iter().find(|c| c["kind"] == "text").unwrap()["id"].as_i64().unwrap();
    let say = Some(serde_json::json!({ "content": ":party_1:" }));
    let (_, message) = call(&app, "POST", &format!("/api/channels/{general}/messages"), Some(&bob), say).await;
    let reaction = format!("/api/messages/{}/reaction", message["id"]);
    let with = format!("emo:{}", made["mediaId"].as_str().unwrap());
    let react = |on: bool| Some(serde_json::json!({ "emoji": with, "on": on }));
    assert_eq!(call(&app, "PUT", &reaction, Some(&eve), react(true)).await.0, StatusCode::OK);

    let uri = format!("/api/emojis/{}", made["id"]);
    assert_eq!(call(&app, "DELETE", &uri, Some(&eve), None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(call(&app, "DELETE", &uri, Some(&admin), None).await.0, StatusCode::OK);
    assert_eq!(call(&app, "DELETE", &uri, Some(&admin), None).await.0, StatusCode::NOT_FOUND);
    // The reaction stays and can be taken back, but nobody can add it now
    assert_eq!(call(&app, "PUT", &reaction, Some(&bob), react(true)).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(call(&app, "PUT", &reaction, Some(&eve), react(false)).await.0, StatusCode::OK);
    assert_eq!(make(eve, "party_1", png(10)).await.0, StatusCode::OK, "the name is free again");
    let (_, list) = call(&app, "GET", "/api/emojis", Some(&bob), None).await;
    assert_eq!(list["emojis"].as_array().unwrap().len(), 1);
}

/// Knowing a file's id is not enough to open it, post it again, react with it or make it a favorite.
#[tokio::test]
async fn files_open_only_for_those_who_can_see_where_they_are() {
    use serde_json::{Value, json};
    let app = chat_app().await;
    let (admin, _) = register(&app, "alice").await;
    let (bob, bob_id) = register(&app, "bob").await;
    let (cat, cat_id) = register(&app, "cat").await;
    let (eve, eve_id) = register(&app, "eve").await;
    let ask = |method: &'static str, uri: String, who: &str, body: Value| {
        let (app, who) = (app.clone(), who.to_owned());
        async move { call(&app, method, &uri, Some(&who), (!body.is_null()).then_some(body)).await }
    };
    let gif = || async {
        let (status, made) = raw(&app, "POST", "/api/media?name=a.gif", Some(&bob), [&b"GIF89a"[..], &[0; 40]].concat()).await;
        assert_eq!(status, StatusCode::OK, "{made}");
        made["id"].as_str().unwrap().to_owned()
    };
    // Who of the admin, Bob, Cat and Eve can open it
    let open = |id: String| {
        let who = [&admin, &bob, &cat, &eve].map(Clone::clone);
        let ask = &ask;
        async move {
            let mut can = vec![];
            for w in &who {
                can.push(match ask("GET", format!("/api/media/{id}"), w, Value::Null).await.0 {
                    StatusCode::OK => true,
                    StatusCode::NOT_FOUND => false,
                    other => panic!("{other}"),
                });
            }
            can
        }
    };
    let post = |channel: i64, who: &str, id: &str| ask("POST", format!("/api/channels/{channel}/messages"), who, json!({ "attachmentId": id }));

    let secret = gif().await;
    assert_eq!(open(secret.clone()).await, [false, true, false, false], "only its owner before it is sent");
    let (_, dm) = ask("POST", "/api/dms".into(), &bob, json!({ "userId": cat_id })).await;
    let dm = dm["id"].as_i64().unwrap();
    let (status, sent) = post(dm, &bob, &secret).await;
    assert_eq!(status, StatusCode::OK, "{sent}");
    assert_eq!(open(secret.clone()).await, [false, true, true, false], "not even admins read direct messages");

    // Eve knows the id. No other way of using it gets her in.
    let (_, list) = ask("GET", "/api/channels".into(), &eve, Value::Null).await;
    let general = list["channels"].as_array().unwrap().iter().find(|c| c["kind"] == "text").unwrap()["id"].as_i64().unwrap();
    assert_eq!(post(general, &eve, &secret).await.0, StatusCode::BAD_REQUEST);
    let (_, hers) = ask("POST", format!("/api/channels/{general}/messages"), &eve, json!({ "content": "hi" })).await;
    let react = |who: &str, message: &Value, id: &str| ask("PUT", format!("/api/messages/{message}/reaction"), who, json!({ "emoji": format!("gif:{id}"), "on": true }));
    assert_eq!(react(&eve, &hers["id"], &secret).await.0, StatusCode::BAD_REQUEST);
    for who in [&eve, &cat] {
        // Cat can see it, but that would show it to everyone by accident
        assert_eq!(ask("POST", "/api/gifs/favorites".into(), who, json!({ "mediaId": secret })).await.0, StatusCode::BAD_REQUEST);
    }
    assert_eq!(open(secret.clone()).await, [false, true, true, false]);

    // Deleting the message closes it again, and showing it to everyone opens it to everyone
    assert_eq!(ask("DELETE", format!("/api/messages/{}", sent["id"]), &bob, Value::Null).await.0, StatusCode::OK);
    assert_eq!(open(secret.clone()).await, [false, true, false, false]);
    assert_eq!(react(&bob, &hers["id"], &secret).await.0, StatusCode::OK);
    assert_eq!(open(secret).await, [true; 4]);
    let public = gif().await;
    post(general, &bob, &public).await;
    assert_eq!(open(public.clone()).await, [true; 4]);
    assert_eq!(post(general, &eve, &public).await.0, StatusCode::OK, "a shared GIF can be sent again");

    // A private channel: its people and admins, for as long as they are in it
    let (_, room) = ask("POST", "/api/channels".into(), &admin, json!({ "name": "planning" })).await;
    let room = room["id"].as_i64().unwrap();
    let members = |ids: Value| ask("PATCH", format!("/api/channels/{room}/access"), &admin, json!({ "private": true, "members": ids }));
    assert_eq!(members(json!([bob_id, cat_id])).await.0, StatusCode::OK);
    let planned = gif().await;
    assert_eq!(post(room, &bob, &planned).await.0, StatusCode::OK);
    assert_eq!(open(planned.clone()).await, [true, true, true, false]);
    assert_eq!(members(json!([bob_id, eve_id])).await.0, StatusCode::OK);
    assert_eq!(open(planned).await, [true, true, false, true]);

    // A private server: its people, and not admins
    let (_, server) = ask("POST", "/api/servers".into(), &bob, json!({ "name": "Cabin", "members": [cat_id] })).await;
    let server = server["server"]["id"].as_i64().unwrap();
    let (status, den) = ask("POST", format!("/api/servers/{server}/channels"), &bob, json!({ "name": "den", "kind": "text" })).await;
    assert_eq!(status, StatusCode::OK, "{den}");
    let (_, list) = ask("GET", "/api/channels".into(), &bob, Value::Null).await;
    let den = list["channels"].as_array().unwrap().iter().find(|c| c["name"] == "den").unwrap()["id"].as_i64().unwrap();
    let cabin = gif().await;
    assert_eq!(post(den, &bob, &cabin).await.0, StatusCode::OK);
    assert_eq!(open(cabin.clone()).await, [false, true, true, false]);
    assert_eq!(ask("DELETE", format!("/api/servers/{server}/members/{cat_id}"), &bob, Value::Null).await.0, StatusCode::OK);
    assert_eq!(open(cabin).await, [false, true, false, false]);
}
