use super::*;
use serde_json::json;

#[tokio::test]
async fn pins_are_copies_that_only_admins_can_change_and_outlive_retention() {
    let db = db::open_memory().await.unwrap();
    let chat = Arc::new(chat::Chat::new(db.clone(), CODE.into()).having(|s| s.retention_days = 30));
    let app = router(Arc::new(AppState { chat: chat.clone() }));
    let (admin, _) = register(&app, "pinadmin").await;
    let (bob, _) = register(&app, "pinbob").await;
    let (_, list) = call(&app, "GET", "/api/channels", Some(&bob), None).await;
    let channels = list["channels"].as_array().unwrap();
    let general = channels[0]["id"].as_i64().unwrap();
    let pinned = channels.iter().find(|c| c["pins"] == true).unwrap();
    assert_eq!(pinned["name"], "pinned");
    assert_eq!(pinned["readonly"], true);
    let pinned = pinned["id"].as_i64().unwrap();

    let messages = format!("/api/channels/{general}/messages");
    let pinned_messages = format!("/api/channels/{pinned}/messages");
    let (_, said) = call(
        &app,
        "POST",
        &messages,
        Some(&bob),
        Some(json!({"content":"server ip"})),
    )
    .await;
    let original = said["id"].as_i64().unwrap();
    let pin = format!("/api/messages/{original}/pin");
    assert_eq!(
        call(&app, "POST", &pin, Some(&bob), None).await.0,
        StatusCode::FORBIDDEN
    );
    let (status, copy) = call(&app, "POST", &pin, Some(&admin), None).await;
    assert_eq!(status, StatusCode::OK, "{copy}");
    assert_eq!(copy["channelId"], pinned);
    assert_eq!(copy["content"], "server ip");
    assert_eq!(copy["author"]["username"], "pinbob");
    assert_eq!(
        call(&app, "POST", &pin, Some(&admin), None).await.0,
        StatusCode::CONFLICT
    );

    let copy = format!("/api/messages/{}", copy["id"].as_i64().unwrap());
    for (method, path, body) in [
        ("DELETE", copy.clone(), None),
        ("PATCH", copy.clone(), Some(json!({"content":"changed"}))),
        ("PUT", format!("{copy}/reaction"), Some(json!({"emoji":"👍","on":true}))),
        ("POST", pinned_messages.clone(), Some(json!({"content":"mine"}))),
    ] {
        let (status, body) = call(&app, method, &path, Some(&bob), body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path} {body}");
    }
    let channel = format!("/api/channels/{pinned}");
    assert_eq!(
        call(&app, "DELETE", &channel, Some(&admin), None).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        call(&app, "PATCH", &channel, Some(&admin), Some(json!({"name":"other"})))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        call(
            &app,
            "PATCH",
            &format!("{channel}/access"),
            Some(&admin),
            Some(json!({"readonly":false}))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );

    assert_eq!(
        call(&app, "DELETE", &format!("/api/messages/{original}"), Some(&bob), None)
            .await
            .0,
        StatusCode::OK
    );
    // Purge as of 40 days on by ageing the messages, so sessions stay signed in.
    sqlx::query("UPDATE messages SET created_at = 0")
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(retention::purge(&chat, db::now_ms()).await.unwrap().messages, 1);
    let (_, kept) = call(&app, "GET", &pinned_messages, Some(&bob), None).await;
    assert_eq!(kept["messages"].as_array().unwrap().len(), 1, "{kept}");
    assert_eq!(call(&app, "DELETE", &copy, Some(&admin), None).await.0, StatusCode::OK);
    let (_, gone) = call(&app, "GET", &pinned_messages, Some(&bob), None).await;
    assert_eq!(gone["messages"].as_array().unwrap().len(), 0, "{gone}");
}

#[tokio::test]
async fn polls_take_one_vote_each_unless_they_allow_more() {
    let app = chat_app().await;
    let (admin, admin_id) = register(&app, "polladmin").await;
    let (bob, bob_id) = register(&app, "pollbob").await;
    let (_, list) = call(&app, "GET", "/api/channels", Some(&bob), None).await;
    let general = list["channels"][0]["id"].as_i64().unwrap();
    let messages = format!("/api/channels/{general}/messages");
    let bad = json!({"content":"One?","poll":{"options":["only"]}});
    assert_eq!(
        call(&app, "POST", &messages, Some(&bob), Some(bad)).await.0,
        StatusCode::BAD_REQUEST
    );
    let ask = json!({"content":"Tonight?","poll":{"options":["Cards","Darts"]}});
    let (status, sent) = call(&app, "POST", &messages, Some(&bob), Some(ask)).await;
    assert_eq!(status, StatusCode::OK, "{sent}");
    assert_eq!(sent["poll"]["options"][1]["text"], "Darts");
    let id = sent["id"].as_i64().unwrap();
    let vote = format!("/api/messages/{id}/vote");

    call(&app, "PUT", &vote, Some(&bob), Some(json!({"option":0,"on":true}))).await;
    let (_, moved) = call(&app, "PUT", &vote, Some(&bob), Some(json!({"option":1,"on":true}))).await;
    assert_eq!(moved["poll"]["options"][0]["userIds"], json!([]));
    assert_eq!(moved["poll"]["options"][1]["userIds"], json!([bob_id]));
    assert_eq!(
        call(&app, "PUT", &vote, Some(&bob), Some(json!({"option":2,"on":true})))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let edit = json!({"content":"Changed?"});
    assert_eq!(
        call(&app, "PATCH", &format!("/api/messages/{id}"), Some(&bob), Some(edit))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );

    let (_, copy) = call(&app, "POST", &format!("/api/messages/{id}/pin"), Some(&admin), None).await;
    assert_eq!(copy["poll"]["options"][1]["userIds"], json!([bob_id]), "{copy}");
    let copy = format!("/api/messages/{}/vote", copy["id"].as_i64().unwrap());
    assert_eq!(
        call(&app, "PUT", &copy, Some(&bob), Some(json!({"option":0,"on":true})))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(&app, "PUT", &copy, Some(&admin), Some(json!({"option":0,"on":true})))
            .await
            .0,
        StatusCode::OK
    );

    let many = json!({"content":"Which?","poll":{"options":["a","b"],"multiple":true}});
    let (_, sent) = call(&app, "POST", &messages, Some(&bob), Some(many)).await;
    let vote = format!("/api/messages/{}/vote", sent["id"].as_i64().unwrap());
    call(&app, "PUT", &vote, Some(&admin), Some(json!({"option":0,"on":true}))).await;
    let (_, both) = call(&app, "PUT", &vote, Some(&admin), Some(json!({"option":1,"on":true}))).await;
    assert_eq!(both["poll"]["options"][0]["userIds"], json!([admin_id]));
    assert_eq!(both["poll"]["options"][1]["userIds"], json!([admin_id]));
}
