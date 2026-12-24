//! The first start, the pages for it and for the dashboard, and what the dashboard asks for that nothing else does.

use std::{sync::Arc, time::Duration};

use axum::{
    Extension, Json,
    extract::State,
    http::{StatusCode, header},
    response::{IntoResponse, Redirect},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    AppState,
    accounts::{self, AuthUser, ClientAddress, RegisterRequest},
    chat::{ApiError, ApiResult, Chat, chat, internal},
    db::now_ms,
    settings,
};

// The pages. Nothing in them comes from other sites, and scripts only run from the file below.

const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; font-src 'self'; connect-src 'self'; img-src data:; form-action 'none'; base-uri 'none'; frame-ancestors 'none'";

fn file(kind: &'static str, body: &'static [u8]) -> impl IntoResponse {
    let headers = [
        (header::CONTENT_TYPE, kind),
        (header::CONTENT_SECURITY_POLICY, POLICY),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::CACHE_CONTROL, "no-cache"),
    ];
    (headers, body)
}

pub async fn root() -> Redirect {
    Redirect::temporary("/admin")
}
pub async fn page() -> impl IntoResponse {
    file("text/html; charset=utf-8", include_bytes!("web/admin.html"))
}
pub async fn script() -> impl IntoResponse {
    file("text/javascript; charset=utf-8", include_bytes!("web/admin.js"))
}
pub async fn style() -> impl IntoResponse {
    file("text/css; charset=utf-8", include_bytes!("web/admin.css"))
}
pub async fn wide_font() -> impl IntoResponse {
    file("font/ttf", include_bytes!("../../app/fonts/wide.ttf"))
}
pub async fn bold_font() -> impl IntoResponse {
    file("font/ttf", include_bytes!("../../app/fonts/text-bold.ttf"))
}
pub async fn text_font() -> impl IntoResponse {
    file("font/ttf", include_bytes!("../../app/fonts/text.ttf"))
}

// The first start

async fn anyone(chat: &Chat) -> Result<bool, ApiError> {
    sqlx::query_scalar::<_, i64>("SELECT EXISTS (SELECT 1 FROM users)").fetch_one(&chat.db).await.map(|n| n != 0).map_err(internal)
}

/// On a server without accounts, makes the code that lets whoever started it set it up.
pub async fn offer(chat: &Chat) -> Option<String> {
    if anyone(chat).await.unwrap_or(true) {
        return None;
    }
    let code = settings::new_code();
    *chat.setup_code.lock().ok()? = Some(code.clone());
    Some(code)
}

/// `GET /api/setup`: whether this server still has to be set up.
pub async fn needed(State(state): State<Arc<AppState>>) -> ApiResult<Value> {
    let chat = chat(&state);
    let code = chat.setup_code.lock().is_ok_and(|c| c.is_some());
    Ok(Json(json!({ "needed": code && !anyone(chat).await? })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Setup {
    /// From the server's own window, so that a stranger who finds the page first can't take the server.
    code: String,
    name: String,
    username: String,
    password: String,
    /// Answer other computers too.
    others: bool,
}

/// `POST /api/setup`: names the server and makes the first account, its owner.
pub async fn finish(State(state): State<Arc<AppState>>, address: ClientAddress, Json(request): Json<Setup>) -> ApiResult<Value> {
    let chat = chat(&state);
    if !chat.allow("setup", 20, Duration::from_secs(600)) {
        return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "Too many attempts. Try again in ten minutes."));
    }
    // One at a time, so that two people can't both be first
    let _one = chat.setting_up.lock().await;
    let code = chat.setup_code.lock().ok().and_then(|c| c.clone());
    let typed = request.code.trim().to_ascii_uppercase();
    if !code.is_some_and(|code| accounts::secrets_match(&typed, &code)) {
        return Err(ApiError(StatusCode::FORBIDDEN, "That setup code is not right. It is in the window the server runs in."));
    }
    if anyone(chat).await? {
        return Err(ApiError(StatusCode::CONFLICT, "This server is already set up."));
    }
    let mut new = std::collections::HashMap::from([("name", request.name)]);
    let port = chat.settings().addr.port();
    // What the environment decides stays, and must not stop the rest from being kept
    new.retain(|key, _| !chat.settings().is_fixed(key));
    if request.others != chat.settings().other_computers() && !chat.settings().is_fixed("addr") {
        new.insert("addr", format!("{}:{port}", if request.others { "0.0.0.0" } else { "127.0.0.1" }));
    }
    let account = RegisterRequest::new(request.username, request.password, chat.settings().invite_code.clone());
    let made = accounts::register(State(state.clone()), address, Json(account)).await?;
    let id = made.0["user"]["id"].as_i64().unwrap_or_default();
    sqlx::query("UPDATE users SET founder = 1, owner = 1 WHERE id = ?").bind(id).execute(&chat.db).await.map_err(internal)?;
    if let Ok(mut code) = chat.setup_code.lock() {
        *code = None;
    }
    // The account is there now. Settings that did not work can be changed in the dashboard.
    let problem = settings::change(chat, new).await.err().map(|e| e.1);
    let mut answer = made.0;
    answer["problem"] = json!(problem);
    Ok(Json(answer))
}

// The dashboard

fn require_admin(user: &AuthUser) -> Result<(), ApiError> {
    if user.role == "admin" { Ok(()) } else { Err(ApiError(StatusCode::FORBIDDEN, "Only an admin can do that.")) }
}

/// This computer's address on its own network. Nothing is sent to find it out.
pub fn network_address() -> Option<std::net::IpAddr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    socket.local_addr().ok().map(|a| a.ip()).filter(|ip| !ip.is_loopback() && !ip.is_unspecified())
}

/// `GET /api/admin/overview` (admin): how the server is doing.
pub async fn overview(State(state): State<Arc<AppState>>, user: AuthUser, Extension(crate::Started(started)): Extension<crate::Started>) -> ApiResult<Value> {
    require_admin(&user)?;
    let chat = chat(&state);
    let count = |sql: &'static str| async move { sqlx::query_scalar::<_, i64>(sql).fetch_one(&chat.db).await.map_err(internal) };
    let settings = chat.settings();
    let port = settings.addr.port();
    let ip = if settings.addr.ip().is_unspecified() { network_address() } else { Some(settings.addr.ip()) };
    Ok(Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "upSeconds": started.elapsed().as_secs(),
        "online": chat.hub.online_ids().len(),
        "people": count("SELECT COUNT(*) FROM users WHERE disabled_at IS NULL").await?,
        "messages": count("SELECT COUNT(*) FROM messages WHERE deleted_at IS NULL").await?,
        "files": count("SELECT COUNT(*) FROM media WHERE kind = 'attachment'").await?,
        "fileBytes": count("SELECT COALESCE(SUM(size), 0) FROM media WHERE kind = 'attachment'").await?,
        "openInvites": count("SELECT COUNT(*) FROM invites WHERE used_at IS NULL").await?,
        // What to type in the app
        "address": ip.map(|ip| std::net::SocketAddr::new(ip, port).to_string()),
        "otherComputers": settings.other_computers(),
        "calls": settings.voice.is_some(),
        "callsAnswer": crate::calls::answers(&settings).await,
        "callsProgram": crate::calls::program(chat).is_some(),
        "callsFolder": std::env::current_exe().ok().and_then(|p| Some(p.parent()?.display().to_string())),
    })))
}

/// `POST /api/admin/invites` (admin): a code that makes one account. Only its hash is kept.
pub async fn invite(State(state): State<Arc<AppState>>, user: AuthUser) -> ApiResult<Value> {
    require_admin(&user)?;
    let chat = chat(&state);
    let code = settings::new_code();
    sqlx::query("INSERT INTO invites (code_hash, created_at) VALUES (?, ?)")
        .bind(accounts::invite_hash(&code))
        .bind(now_ms())
        .execute(&chat.db)
        .await
        .map_err(internal)?;
    crate::moderation::audit(chat, user.id, "invite", None, "").await;
    Ok(Json(json!({ "code": code })))
}

/// `DELETE /api/admin/invites` (admin): the codes that nobody used stop working.
pub async fn cancel_invites(State(state): State<Arc<AppState>>, user: AuthUser) -> ApiResult<Value> {
    require_admin(&user)?;
    let chat = chat(&state);
    sqlx::query("DELETE FROM invites WHERE used_at IS NULL").execute(&chat.db).await.map_err(internal)?;
    crate::moderation::audit(chat, user.id, "invites_cancel", None, "").await;
    Ok(Json(json!({ "ok": true })))
}

/// Opens the setup page for whoever just started the server on their own computer.
pub fn open_browser(url: &str) {
    // The address is made by this program and has no characters a command line would misread
    let (program, args): (&str, &[&str]) = if cfg!(windows) {
        ("rundll32", &["url.dll,FileProtocolHandler"])
    } else if cfg!(target_os = "macos") {
        ("open", &[])
    } else {
        ("xdg-open", &[])
    };
    let quiet = std::process::Stdio::null;
    let _ = std::process::Command::new(program).args(args).arg(url).stdout(quiet()).stderr(quiet()).spawn();
}
