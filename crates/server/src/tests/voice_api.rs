use super::*;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode};
use serde_json::{Value, json};
use std::{sync::Mutex, time::Duration};

const SECRET: &str = "a-long-test-secret-value-1234567890";

async fn voice_app() -> (Router, Arc<chat::Chat>) {
    let voice = voice::VoiceConfig {
        api_key: "devkey".into(),
        api_secret: SECRET.into(),
        public_url: None,
        livekit_port: 7880,
    };
    let chat =
        Arc::new(chat::Chat::new(db::open_memory().await.unwrap(), CODE.into()).having(|s| s.voice = Some(voice)));
    (router(Arc::new(AppState { chat: chat.clone() })), chat)
}

async fn channel(app: &Router, token: &str, kind: &str) -> i64 {
    let (_, list) = call(app, "GET", "/api/channels", Some(token), None).await;
    list["channels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["kind"] == kind)
        .unwrap()["id"]
        .as_i64()
        .unwrap()
}

#[tokio::test]
async fn a_pass_is_for_one_room_and_names_the_account() {
    let (app, _) = voice_app().await;
    let (alice, id) = register(&app, "alice").await;
    let room = channel(&app, &alice, "voice").await;
    let ask = json!({ "channelId": room, "identity": "99-x", "name": "Someone else" });
    let (status, pass) = call(&app, "POST", "/api/voice/token", Some(&alice), Some(ask)).await;
    assert_eq!(status, StatusCode::OK, "{pass}");
    assert_eq!(
        (&pass["url"], &pass["room"]),
        (&json!("ws://127.0.0.1:7880"), &json!(format!("voice-{room}")))
    );
    let mut rules = Validation::new(Algorithm::HS256);
    rules.set_required_spec_claims(&["exp", "nbf", "iss", "sub"]);
    let claims = decode::<Value>(
        pass["token"].as_str().unwrap(),
        &DecodingKey::from_secret(SECRET.as_bytes()),
        &rules,
    )
    .unwrap()
    .claims;
    assert_eq!((&claims["iss"], &claims["name"]), (&json!("devkey"), &json!("alice")));
    assert!(claims["sub"].as_str().unwrap().starts_with(&format!("{id}-")));
    assert_eq!(
        (&claims["video"]["room"], &claims["video"]["roomJoin"]),
        (&pass["room"], &json!(true))
    );
    assert_eq!(claims["exp"].as_u64().unwrap() - claims["nbf"].as_u64().unwrap(), 60);
}

#[tokio::test]
async fn text_channels_and_strangers_get_no_pass() {
    let (app, chat) = voice_app().await;
    let (alice, _) = register(&app, "alice").await;
    let (bob, bob_id) = register(&app, "bob").await;
    let (eve, eve_id) = register(&app, "eve").await;
    let ask = |who: &str, id: i64| {
        let (app, who) = (app.clone(), who.to_owned());
        async move {
            call(
                &app,
                "POST",
                "/api/voice/token",
                Some(&who),
                Some(json!({ "channelId": id })),
            )
            .await
            .0
        }
    };
    assert_eq!(
        ask(&alice, channel(&app, &alice, "text").await).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(ask(&alice, 99_999).await, StatusCode::NOT_FOUND);
    let (_, dm) = call(&app, "POST", "/api/dms", Some(&bob), Some(json!({ "userId": eve_id }))).await;
    let dm = dm["id"].as_i64().unwrap();
    assert_eq!(
        (ask(&bob, dm).await, ask(&eve, dm).await, ask(&alice, dm).await),
        (StatusCode::OK, StatusCode::OK, StatusCode::NOT_FOUND)
    );
    let ring = |target: i64| json!({ "channelId": dm, "userId": target });
    assert_eq!(
        call(&app, "POST", "/api/voice/ring", Some(&bob), Some(ring(eve_id)))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    chat.hub.set_voice(
        bob_id,
        Some(hub::VoiceState {
            channel_id: dm,
            muted: false,
            sharing: false,
        }),
    );
    assert_eq!(
        call(&app, "POST", "/api/voice/ring", Some(&bob), Some(ring(eve_id)))
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        call(&app, "POST", "/api/voice/ring", Some(&bob), Some(ring(1))).await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn someone_timed_out_cannot_join_a_call() {
    let (app, _) = voice_app().await;
    let (alice, _) = register(&app, "alice").await;
    let (bob, bob_id) = register(&app, "bob").await;
    let room = channel(&app, &bob, "voice").await;
    call(
        &app,
        "PUT",
        &format!("/api/users/{bob_id}/timeout"),
        Some(&alice),
        Some(json!({ "minutes": 5 })),
    )
    .await;
    let (status, _) = call(
        &app,
        "POST",
        "/api/voice/token",
        Some(&bob),
        Some(json!({ "channelId": room })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn nobody_can_ring_without_end() {
    let (app, chat) = voice_app().await;
    let (ann, ann_id) = register(&app, "ann").await;
    let (_, ben_id) = register(&app, "ben").await;
    let room = channel(&app, &ann, "voice").await;
    chat.hub.set_voice(
        ann_id,
        Some(hub::VoiceState {
            channel_id: room,
            muted: false,
            sharing: false,
        }),
    );
    let mut all = vec![];
    for _ in 0..4 {
        all.push(
            call(
                &app,
                "POST",
                "/api/voice/ring",
                Some(&ann),
                Some(json!({ "channelId": room, "userId": ben_id })),
            )
            .await
            .0,
        );
    }
    assert_eq!(
        all,
        [
            StatusCode::OK,
            StatusCode::OK,
            StatusCode::OK,
            StatusCode::TOO_MANY_REQUESTS
        ]
    );
}

async fn livekit(rooms: Arc<Mutex<Vec<(String, String)>>>) -> u16 {
    let answer = move |axum::extract::Path(what): axum::extract::Path<String>,
                       headers: axum::http::HeaderMap,
                       Json(body): Json<Value>| {
        let rooms = rooms.clone();
        async move {
            let pass = headers["authorization"]
                .to_str()
                .unwrap()
                .strip_prefix("Bearer ")
                .unwrap()
                .to_owned();
            let mut rules = Validation::new(Algorithm::HS256);
            rules.set_required_spec_claims(&["exp", "iss"]);
            let may = decode::<Value>(&pass, &DecodingKey::from_secret(SECRET.as_bytes()), &rules)
                .unwrap()
                .claims["video"]
                .clone();
            let mut all = rooms.lock().unwrap();
            if what == "ListRooms" {
                assert_eq!(may["roomList"], true);
                return Json(json!({ "rooms": all.iter().map(|r| json!({ "name": r.0 })).collect::<Vec<_>>() }));
            }
            assert_eq!((&may["roomAdmin"], &may["room"]), (&json!(true), &body["room"]));
            if what == "RemoveParticipant" {
                all.retain(|r| body["room"] != r.0 || body["identity"] != r.1);
                return Json(json!({}));
            }
            Json(
                json!({ "participants": all.iter().filter(|r| body["room"] == r.0).map(|r| json!({ "identity": r.1 })).collect::<Vec<_>>() }),
            )
        }
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().route("/twirp/livekit.RoomService/{what}", post(answer)),
        )
        .await
    });
    port
}

#[tokio::test]
async fn people_who_may_not_be_in_a_call_are_taken_out_of_it() {
    let (app, chat) = voice_app().await;
    let (alice, alice_id) = register(&app, "alice").await;
    let (_, bob) = register(&app, "bob").await;
    let (_, eve) = register(&app, "eve").await;
    let room = channel(&app, &alice, "voice").await;
    let inside = Arc::new(Mutex::new(vec![]));
    let port = livekit(inside.clone()).await;
    let mut s = (*chat.settings()).clone();
    s.voice.as_mut().unwrap().livekit_port = port;
    chat.set_settings(s);
    let who = |ids: &[String]| {
        ids.iter()
            .map(|id| (format!("voice-{room}"), id.clone()))
            .collect::<Vec<_>>()
    };
    let (a, b1, b2, e) = (
        format!("{alice_id}-a"),
        format!("{bob}-a"),
        format!("{bob}-b"),
        format!("{eve}-a"),
    );
    *inside.lock().unwrap() = who(&[a.clone(), b1.clone(), b2.clone(), e.clone()]);
    let until = |want: Vec<(String, String)>| {
        let inside = inside.clone();
        async move {
            let end = std::time::Instant::now() + Duration::from_secs(5);
            while *inside.lock().unwrap() != want {
                assert!(
                    std::time::Instant::now() < end,
                    "{:?} is not {want:?}",
                    inside.lock().unwrap()
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    };
    tokio::spawn(voice::guard(chat.clone()));
    tokio::time::sleep(Duration::from_millis(100)).await;
    until(who(&[a.clone(), b1, b2, e.clone()])).await;

    chat.hub.set_voice(
        bob,
        Some(hub::VoiceState {
            channel_id: room,
            muted: false,
            sharing: false,
        }),
    );
    let kick = json!({ "action": "kick", "userId": bob });
    assert_eq!(
        call(&app, "POST", "/api/voice/admin", Some(&alice), Some(kick)).await.0,
        StatusCode::OK
    );
    until(who(&[a.clone(), e])).await;
    call(
        &app,
        "PUT",
        &format!("/api/users/{eve}/timeout"),
        Some(&alice),
        Some(json!({ "minutes": 5 })),
    )
    .await;
    until(who(&[a])).await;
    call(&app, "DELETE", &format!("/api/channels/{room}"), Some(&alice), None).await;
    until(vec![]).await;
}
