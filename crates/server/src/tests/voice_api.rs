use super::*;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode};
use serde_json::{Value, json};

const SECRET: &str = "a-long-test-secret-value-1234567890";

async fn voice_app() -> (Router, Arc<chat::Chat>) {
    let voice = voice::VoiceConfig { api_key: "devkey".into(), api_secret: SECRET.into(), public_url: None, livekit_port: 7880 };
    let chat = Arc::new(chat::Chat::new(db::open_memory().await.unwrap(), CODE.into()).having(|s| s.voice = Some(voice)));
    (router(Arc::new(AppState { chat: chat.clone() })), chat)
}

async fn channel(app: &Router, token: &str, kind: &str) -> i64 {
    let (_, list) = call(app, "GET", "/api/channels", Some(token), None).await;
    list["channels"].as_array().unwrap().iter().find(|c| c["kind"] == kind).unwrap()["id"].as_i64().unwrap()
}

#[tokio::test]
async fn a_pass_is_for_one_room_and_names_the_account() {
    let (app, _) = voice_app().await;
    let (alice, id) = register(&app, "alice").await;
    let room = channel(&app, &alice, "voice").await;
    // Saying to be someone else changes nothing
    let ask = json!({ "channelId": room, "identity": "99-x", "name": "Someone else" });
    let (status, pass) = call(&app, "POST", "/api/voice/token", Some(&alice), Some(ask)).await;
    assert_eq!(status, StatusCode::OK, "{pass}");
    assert_eq!((&pass["url"], &pass["room"]), (&json!("ws://127.0.0.1:7880"), &json!(format!("voice-{room}"))));
    let mut rules = Validation::new(Algorithm::HS256);
    rules.set_required_spec_claims(&["exp", "nbf", "iss", "sub"]);
    let claims = decode::<Value>(pass["token"].as_str().unwrap(), &DecodingKey::from_secret(SECRET.as_bytes()), &rules).unwrap().claims;
    assert_eq!((&claims["iss"], &claims["name"]), (&json!("devkey"), &json!("alice")));
    assert!(claims["sub"].as_str().unwrap().starts_with(&format!("{id}-")));
    assert_eq!((&claims["video"]["room"], &claims["video"]["roomJoin"]), (&pass["room"], &json!(true)));
    assert_eq!(claims["exp"].as_u64().unwrap() - claims["nbf"].as_u64().unwrap(), 3600);
}

#[tokio::test]
async fn text_channels_and_strangers_get_no_pass() {
    let (app, chat) = voice_app().await;
    let (alice, _) = register(&app, "alice").await;
    let (bob, bob_id) = register(&app, "bob").await;
    let (eve, eve_id) = register(&app, "eve").await;
    let ask = |who: &str, id: i64| {
        let (app, who) = (app.clone(), who.to_owned());
        async move { call(&app, "POST", "/api/voice/token", Some(&who), Some(json!({ "channelId": id }))).await.0 }
    };
    assert_eq!(ask(&alice, channel(&app, &alice, "text").await).await, StatusCode::NOT_FOUND);
    assert_eq!(ask(&alice, 99_999).await, StatusCode::NOT_FOUND);
    // A direct message can be called in by its two people, whoever else is an admin
    let (_, dm) = call(&app, "POST", "/api/dms", Some(&bob), Some(json!({ "userId": eve_id }))).await;
    let dm = dm["id"].as_i64().unwrap();
    assert_eq!((ask(&bob, dm).await, ask(&eve, dm).await, ask(&alice, dm).await), (StatusCode::OK, StatusCode::OK, StatusCode::NOT_FOUND));
    // Ringing works for the other person only, and only from inside the call
    let ring = |target: i64| json!({ "channelId": dm, "userId": target });
    assert_eq!(call(&app, "POST", "/api/voice/ring", Some(&bob), Some(ring(eve_id))).await.0, StatusCode::BAD_REQUEST);
    chat.hub.set_voice(bob_id, Some(chat::VoiceState { channel_id: dm, muted: false, deafened: false, sharing: false }));
    assert_eq!(call(&app, "POST", "/api/voice/ring", Some(&bob), Some(ring(eve_id))).await.0, StatusCode::OK);
    assert_eq!(call(&app, "POST", "/api/voice/ring", Some(&bob), Some(ring(1))).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn someone_timed_out_cannot_join_a_call() {
    let (app, _) = voice_app().await;
    let (alice, _) = register(&app, "alice").await;
    let (bob, bob_id) = register(&app, "bob").await;
    let room = channel(&app, &bob, "voice").await;
    call(&app, "PUT", &format!("/api/users/{bob_id}/timeout"), Some(&alice), Some(json!({ "minutes": 5 }))).await;
    let (status, _) = call(&app, "POST", "/api/voice/token", Some(&bob), Some(json!({ "channelId": room }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}
