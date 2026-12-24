use super::*;

#[tokio::test]
async fn profile_pictures_are_checked_stored_and_served() {
    use axum::http::header;
    let app = chat_app().await;
    let (token, id) = register(&app, "alex").await;
    let put = |bytes: Vec<u8>| {
        let app = app.clone();
        let token = token.clone();
        async move {
            app.oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/users/me/avatar")
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::from(bytes))
                    .unwrap(),
            )
            .await
            .unwrap()
            .status()
        }
    };
    assert_eq!(put(b"not an image at all".to_vec()).await, StatusCode::BAD_REQUEST);
    let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    png.extend(std::iter::repeat_n(7u8, 120 * 1024));
    assert_eq!(put(png.clone()).await, StatusCode::OK);
    let mut big = png.clone();
    big.extend(std::iter::repeat_n(7u8, 100 * 1024));
    assert_eq!(put(big).await, StatusCode::PAYLOAD_TOO_LARGE);

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/users/{id}/avatar"))
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "image/png");
    let (_, users) = call(&app, "GET", "/api/users", Some(&token), None).await;
    assert!(users["users"][0]["avatarAt"].is_i64());

    let (status, _) = call(&app, "DELETE", "/api/users/me/avatar", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(&app, "GET", &format!("/api/users/{id}/avatar"), Some(&token), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(&app, "GET", &format!("/api/users/{id}/avatar"), None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn roles_can_change_but_there_is_always_an_admin_and_disabled_accounts_are_out() {
    let app = chat_app().await;
    let (admin, admin_id) = register(&app, "alex").await;
    let (member, member_id) = register(&app, "brother").await;
    let put = |token: String, path: String, body: serde_json::Value| {
        let app = app.clone();
        async move { call(&app, "PUT", &path, Some(&token), Some(body)).await.0 }
    };
    let role = serde_json::json!({ "role": "admin" });
    assert_eq!(
        put(member.clone(), format!("/api/users/{member_id}/role"), role.clone()).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        put(
            admin.clone(),
            format!("/api/users/{admin_id}/role"),
            serde_json::json!({ "role": "member" })
        )
        .await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        put(admin.clone(), format!("/api/users/{member_id}/role"), role).await,
        StatusCode::OK
    );
    let (status, _) = call(
        &app,
        "POST",
        "/api/channels",
        Some(&member),
        Some(serde_json::json!({ "name": "games" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        put(
            admin.clone(),
            format!("/api/users/{admin_id}/role"),
            serde_json::json!({ "role": "member" })
        )
        .await,
        StatusCode::OK
    );
    let (status, _) = call(
        &app,
        "POST",
        "/api/channels",
        Some(&admin),
        Some(serde_json::json!({ "name": "nope" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    assert_eq!(
        put(
            member.clone(),
            format!("/api/users/{member_id}/disabled"),
            serde_json::json!({ "disabled": true })
        )
        .await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        put(
            member.clone(),
            format!("/api/users/{admin_id}/disabled"),
            serde_json::json!({ "disabled": true })
        )
        .await,
        StatusCode::OK
    );
    let (status, _) = call(&app, "GET", "/api/auth/me", Some(&admin), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = call(
        &app,
        "POST",
        "/api/auth/login",
        None,
        Some(serde_json::json!({ "username": "alex", "password": "correct horse" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        put(
            member.clone(),
            format!("/api/users/{admin_id}/disabled"),
            serde_json::json!({ "disabled": false })
        )
        .await,
        StatusCode::OK
    );
    let (status, _) = call(
        &app,
        "POST",
        "/api/auth/login",
        None,
        Some(serde_json::json!({ "username": "alex", "password": "correct horse" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn people_can_change_their_username_and_display_name() {
    let app = chat_app().await;
    let (alice, alice_id) = register(&app, "alice").await;
    let (_bob, _) = register(&app, "bob").await;
    let change = |token: String, body: serde_json::Value| {
        let app = app.clone();
        async move { call(&app, "PATCH", "/api/users/me", Some(&token), Some(body)).await }
    };
    let login = |name: &'static str| {
        let app = app.clone();
        async move {
            call(
                &app,
                "POST",
                "/api/auth/login",
                None,
                Some(serde_json::json!({ "username": name, "password": "correct horse" })),
            )
            .await
            .0
        }
    };

    assert_eq!(
        change(alice.clone(), serde_json::json!({})).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        change(alice.clone(), serde_json::json!({ "username": "x" })).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        change(alice.clone(), serde_json::json!({ "username": "has space" }))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        change(alice.clone(), serde_json::json!({ "displayName": "  " }))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        change(alice.clone(), serde_json::json!({ "username": "BOB" })).await.0,
        StatusCode::CONFLICT
    );

    let (status, done) = change(
        alice.clone(),
        serde_json::json!({ "username": "alice.new", "displayName": "Alice N" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(done["user"]["username"], "alice.new");
    assert_eq!(done["user"]["displayName"], "Alice N");
    assert_eq!(login("alice.new").await, StatusCode::OK);
    assert_eq!(login("alice").await, StatusCode::UNAUTHORIZED);
    let (status, me) = call(&app, "GET", "/api/auth/me", Some(&alice), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(me["user"]["username"], "alice.new");
    let (_, users) = call(&app, "GET", "/api/users", Some(&alice), None).await;
    let me_in_list = users["users"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["id"] == alice_id)
        .unwrap()
        .clone();
    assert_eq!(me_in_list["displayName"], "Alice N");

    assert_eq!(
        change(alice.clone(), serde_json::json!({ "displayName": "Ali" }))
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        change(alice.clone(), serde_json::json!({ "username": "Alice.New" }))
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        call(
            &app,
            "PATCH",
            "/api/users/me",
            None,
            Some(serde_json::json!({ "displayName": "x" }))
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn login_logout_and_lockout() {
    let app = chat_app().await;
    let (token, _) = register(&app, "alex").await;
    let login = |password: &'static str| {
        call(
            &app,
            "POST",
            "/api/auth/login",
            None,
            Some(serde_json::json!({ "username": "Alex", "password": password })),
        )
    };
    let (status, body) = login("correct horse").await;
    assert_eq!(status, StatusCode::OK);
    let second = body["token"].as_str().unwrap().to_owned();
    assert_ne!(second, token);

    let (status, _) = call(&app, "POST", "/api/auth/logout", Some(&second), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(&app, "GET", "/api/auth/me", Some(&second), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = call(&app, "GET", "/api/auth/me", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);

    for _ in 0..8 {
        assert_eq!(login("wrong password").await.0, StatusCode::UNAUTHORIZED);
    }
    // After 8 failures even the right password waits.
    assert_eq!(login("correct horse").await.0, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn chat_requires_a_session() {
    let app = chat_app().await;
    let (status, _) = call(&app, "GET", "/api/channels", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = call(&app, "GET", "/api/channels", Some("nonsense"), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn changing_your_password_needs_the_old_one_and_signs_out_other_devices() {
    let app = chat_app().await;
    let (first, _) = register(&app, "alice").await;
    let (_, login) = {
        let (status, body) = call(
            &app,
            "POST",
            "/api/auth/login",
            None,
            Some(serde_json::json!({ "username": "alice", "password": "correct horse" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        (status, body)
    };
    let other = login["token"].as_str().unwrap().to_owned();
    let change = |token: String, current: &str, new: &str| {
        let app = app.clone();
        let body = serde_json::json!({ "currentPassword": current, "newPassword": new });
        async move {
            call(&app, "POST", "/api/auth/password", Some(&token), Some(body))
                .await
                .0
        }
    };

    assert_eq!(
        change(first.clone(), "wrong password", "a brand new one").await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        change(first.clone(), "correct horse", "short").await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        change(first.clone(), "correct horse", "correct horse").await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        call(
            &app,
            "POST",
            "/api/auth/password",
            None,
            Some(serde_json::json!({ "currentPassword": "a", "newPassword": "bcdefghij" })),
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        change(first.clone(), "correct horse", "a brand new one").await,
        StatusCode::OK
    );

    assert_eq!(
        call(&app, "GET", "/api/auth/me", Some(&first), None).await.0,
        StatusCode::OK
    );
    assert_eq!(
        call(&app, "GET", "/api/auth/me", Some(&other), None).await.0,
        StatusCode::UNAUTHORIZED
    );
    let login = |password: &str| {
        let app = app.clone();
        let body = serde_json::json!({ "username": "alice", "password": password });
        async move { call(&app, "POST", "/api/auth/login", None, Some(body)).await.0 }
    };
    assert_eq!(login("correct horse").await, StatusCode::UNAUTHORIZED);
    assert_eq!(login("a brand new one").await, StatusCode::OK);

    for _ in 0..5 {
        change(first.clone(), "nope nope nope", "another new one").await;
    }
    assert_eq!(
        change(first.clone(), "a brand new one", "another new one").await,
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[tokio::test]
async fn one_time_invites_work_once_and_are_not_used_up_by_a_bad_signup() {
    let pool = db::open_memory().await.unwrap();
    let chat = Arc::new(chat::Chat::new(pool, CODE.into()));
    sqlx::query("INSERT INTO invites (code_hash, created_at) VALUES (?, 0)")
        .bind(accounts::invite_hash("ABCD-EFGH-IJKL-MNOP"))
        .execute(&chat.db)
        .await
        .unwrap();
    let app = router(Arc::new(AppState { chat }));
    let attempt = |name: &'static str, password: &'static str, code: &'static str| {
        let app = app.clone();
        async move {
            call(
                &app,
                "POST",
                "/api/auth/register",
                None,
                Some(serde_json::json!({ "username": name, "password": password, "inviteCode": code })),
            )
            .await
            .0
        }
    };
    // A weak password fails before the code is spent.
    assert_eq!(
        attempt("dana", "short", "abcd efgh-ijkl-mnop").await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        attempt("dana", "long enough pw", "abcd efgh-ijkl-mnop").await,
        StatusCode::OK
    );
    assert_eq!(
        attempt("eli", "long enough pw", "ABCD-EFGH-IJKL-MNOP").await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        attempt("eli", "long enough pw", "WXYZ-WXYZ-WXYZ-WXYZ").await,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn accounts_need_the_invite_code_and_the_first_is_admin() {
    let app = chat_app().await;
    let (status, _) = call(
        &app,
        "POST",
        "/api/auth/register",
        None,
        Some(serde_json::json!({ "username": "alex", "password": "correct horse", "inviteCode": "wrong" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (first, _) = register(&app, "alex").await;
    let (second, _) = register(&app, "brother").await;
    let (_, me) = call(&app, "GET", "/api/auth/me", Some(&first), None).await;
    assert_eq!(me["user"]["role"], "admin");
    let (_, me) = call(&app, "GET", "/api/auth/me", Some(&second), None).await;
    assert_eq!(me["user"]["role"], "member");

    let (status, _) = call(
        &app,
        "POST",
        "/api/auth/register",
        None,
        Some(serde_json::json!({ "username": "ALEX", "password": "correct horse", "inviteCode": CODE })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, _) = call(
        &app,
        "POST",
        "/api/auth/register",
        None,
        Some(serde_json::json!({ "username": "x", "password": "correct horse", "inviteCode": CODE })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(
        &app,
        "POST",
        "/api/auth/register",
        None,
        Some(serde_json::json!({ "username": "carol", "password": "short", "inviteCode": CODE })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn guesses_sent_all_at_once_are_counted_too() {
    let app = chat_app().await;
    register(&app, "ann").await;
    let guess = |password: String| {
        let app = app.clone();
        async move {
            call(
                &app,
                "POST",
                "/api/auth/login",
                None,
                Some(serde_json::json!({ "username": "ann", "password": password })),
            )
            .await
            .0
        }
    };
    // Being right leaves the tries as they were
    for _ in 0..10 {
        assert_eq!(guess("correct horse".into()).await, StatusCode::OK);
    }
    let all = futures_util::future::join_all((0..20).map(|n| guess(format!("a wrong one {n}")))).await;
    assert_eq!(all.iter().filter(|s| **s == StatusCode::UNAUTHORIZED).count(), 8);
    assert_eq!(all.iter().filter(|s| **s == StatusCode::TOO_MANY_REQUESTS).count(), 12);
}

#[tokio::test]
async fn a_stranger_cannot_lock_someone_out() {
    let app = chat_app().await;
    register(&app, "alice").await;
    let try_from = |address: &'static str, password: &'static str| {
        let app = app.clone();
        async move {
            let from: std::net::SocketAddr = address.parse().unwrap();
            let body = serde_json::json!({ "username": "alice", "password": password }).to_string();
            let request = axum::http::Request::post("/api/auth/login")
                .header("content-type", "application/json")
                .extension(axum::extract::ConnectInfo(from))
                .body(axum::body::Body::from(body))
                .unwrap();
            tower::ServiceExt::oneshot(app, request).await.unwrap().status()
        }
    };
    for _ in 0..8 {
        assert_eq!(try_from("192.0.2.1:1", "wrong wrong").await, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(
        try_from("192.0.2.1:1", "correct horse battery").await,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(try_from("192.0.2.2:1", "correct horse").await, StatusCode::OK);
}
