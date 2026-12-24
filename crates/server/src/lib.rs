//! The chat server: accounts, servers and channels, messages, files and call passes.

mod access;
mod accounts;
mod admin;
mod approvals;
mod burst;
mod chat;
mod db;
mod gifs;
mod media;
mod moderation;
mod pins;
mod polls;
mod presence;
mod preview;
mod retention;
mod servers;
pub mod voice;
mod ws;
#[cfg(test)]
mod tests;

use std::{net::SocketAddr, path::PathBuf, sync::Arc};

use axum::{
    Extension, Json, Router,
    extract::{ConnectInfo, DefaultBodyLimit, Request, State},
    http::HeaderMap,
    middleware::{self, Next},
    response::Response,
    routing::{delete, get, patch, post, put},
    serve::ListenerExt,
};
use serde_json::{Value, json};

/// Loopback by default. Answering other computers must be a deliberate choice.
const DEFAULT_ADDR: &str = "127.0.0.1:3001";
const MIN_INVITE_CODE: usize = 12;

pub struct AppState {
    pub chat: Arc<chat::Chat>,
    /// `None` when LiveKit is not set up: calls are then off.
    pub voice: Option<voice::VoiceConfig>,
}

async fn health(State(state): State<Arc<AppState>>, Extension(Name(name)): Extension<Name>) -> Json<Value> {
    Json(json!({
        "status": "ok",
        // What this community is called, for the sign-in screen
        "name": &*name,
        "version": env!("CARGO_PKG_VERSION"),
        "voice": state.voice.is_some(),
        // Days chat is kept before it is deleted (0: forever), and the size that needs an admin's approval.
        "retentionDays": state.chat.retention_days,
        "approvalBytes": state.chat.approval_bytes,
    }))
}

#[derive(Clone)]
struct Name(Arc<str>);

impl Default for Name {
    fn default() -> Self {
        Self("Chat".into())
    }
}

#[derive(Clone, Default)]
struct RouterConfig {
    name: Name,
    max_upload: Option<u64>,
    giphy: Arc<gifs::GiphyConfig>,
    trust_proxy: bool,
}

#[cfg(test)]
fn router(state: Arc<AppState>) -> Router {
    build_router(state, RouterConfig::default())
}

fn build_router(state: Arc<AppState>, config: RouterConfig) -> Router {
    let router = Router::new()
        .route("/health", get(health))
        .route("/api/voice/token", post(voice::issue_token))
        .route("/api/auth/register", post(accounts::register))
        .route("/api/auth/login", post(accounts::login))
        .route("/api/auth/logout", post(accounts::logout))
        .route("/api/auth/password", post(accounts::change_password))
        .route("/api/auth/me", get(accounts::me))
        .route("/api/users", get(chat::users))
        .route("/api/users/me", patch(accounts::update_me))
        .route(
            "/api/users/me/avatar",
            put(chat::set_avatar)
                .delete(chat::delete_avatar)
                .layer(DefaultBodyLimit::max(chat::AVATAR_BODY_LIMIT)),
        )
        .route("/api/users/{id}/avatar", get(chat::get_avatar))
        .route("/api/users/{id}/role", put(admin::set_role))
        .route("/api/users/{id}/timeout", put(moderation::set_timeout))
        .route("/api/admin/users/{id}/password", put(moderation::set_password))
        .route("/api/admin/users/{id}/display-name", put(moderation::set_display_name))
        .route("/api/users/me/status", put(presence::set_status))
        .route("/api/admin/audit", get(moderation::audit_list))
        .route("/api/users/{id}/disabled", put(admin::set_disabled))
        .route("/api/voice/admin", post(admin::voice_admin))
        .route("/api/voice/ring", post(servers::ring))
        .route(
            "/api/media",
            // Any size: the file is streamed to disk, never held in memory.
            post(media::upload).layer(DefaultBodyLimit::disable()),
        )
        .route("/api/media/{id}", get(media::fetch))
        .route("/api/preview", get(preview::preview))
        .route(
            "/api/stickers",
            get(media::list_stickers)
                .post(media::create_sticker)
                .layer(DefaultBodyLimit::max(media::STICKER_BODY_LIMIT)),
        )
        .route("/api/stickers/{id}", delete(media::delete_sticker))
        .route("/api/stickers/{id}/favorite", put(media::favorite_sticker))
        .route("/api/messages/{id}/reaction", put(media::react))
        .route("/api/messages/{id}/vote", put(polls::vote))
        .route("/api/messages/{id}/pin", post(pins::pin))
        .route("/api/gifs/config", get(gifs::config))
        .route(
            "/api/uploads/requests",
            get(approvals::list_requests).post(approvals::request_upload),
        )
        .route("/api/uploads/requests/{id}", get(approvals::get_request))
        .route("/api/uploads/state", get(burst::get_state))
        .route("/api/uploads/history", get(burst::history))
        .route("/api/uploads/resume", post(burst::resume))
        .route("/api/uploads/pause", post(burst::pause))
        .route(
            "/api/uploads/requests/{id}/decision",
            post(approvals::decide),
        )
        .route("/api/gifs/shared", get(gifs::shared))
        .route(
            "/api/gifs/favorites",
            get(gifs::favorites).post(gifs::add_favorite),
        )
        .route("/api/gifs/favorites/{id}", delete(gifs::remove_favorite))
        .route("/api/gifs/search", get(gifs::search))
        .route(
            "/api/channels/{id}",
            patch(admin::rename_channel).delete(admin::delete_channel),
        )
        .route("/api/servers", get(servers::list).post(servers::create))
        .route("/api/servers/{id}/channels", post(servers::create_channel))
        .route("/api/servers/{id}/icon", put(servers::set_icon))
        .route("/api/servers/{id}/members", post(servers::add_members))
        .route("/api/servers/{id}/members/{userId}", delete(servers::remove_member))
        .route("/api/servers/{id}", delete(servers::delete))
        .route(
            "/api/channels",
            get(chat::channels).post(chat::create_channel),
        )
        .route(
            "/api/channels/{id}/messages",
            get(chat::history).post(chat::send),
        )
        .route("/api/channels/{id}/read", post(chat::mark_read))
        .route(
            "/api/messages/{id}",
            delete(chat::delete_message).patch(chat::edit_message),
        )
        .route("/api/channels/{id}/reads", get(chat::reads))
        .route("/api/dms", post(access::open_dm))
        .route(
            "/api/channels/{id}/access",
            get(access::get_access).patch(access::set_access),
        )
        .route("/api/search", get(chat::search))
        .route("/api/ws", get(ws::upgrade))
        // Nothing else takes a large body; a small cap keeps a flood out.
        .layer(DefaultBodyLimit::max(64 * 1024))
        .with_state(state)
        .layer(Extension(config.name))
        .layer(Extension(config.giphy))
        .layer(Extension(media::UploadLimit(config.max_upload)));
    if config.trust_proxy { router.layer(middleware::from_fn(behind_proxy)) } else { router }
}

/// The visitor's address, as added by the proxy. A proxy appends the address it saw, so only the last
/// entry can be trusted: anything before it, the visitor could have sent.
fn visitor(headers: &HeaderMap) -> Option<std::net::IpAddr> {
    let all = headers.get_all("x-forwarded-for").iter().next_back()?;
    all.to_str().ok()?.rsplit(',').next()?.trim().parse().ok()
}

/// Behind a proxy every request comes from the proxy, so without this one person's failed sign-ins
/// would count against everybody.
async fn behind_proxy(mut request: Request, next: Next) -> Response {
    if let Some(address) = visitor(request.headers()) {
        request.extensions_mut().insert(ConnectInfo(SocketAddr::new(address, 0)));
    }
    next.run(request).await
}

/// A number from the environment, or what to use without one. A typo stops the server instead of
/// quietly turning a limit into something else.
fn number(name: &str, default: u64) -> Result<u64, String> {
    match std::env::var(name) {
        Ok(value) if !value.trim().is_empty() => value.trim().parse().map_err(|_| format!("{name} must be a whole number")),
        _ => Ok(default),
    }
}

async fn open_chat() -> Result<chat::Chat, Box<dyn std::error::Error>> {
    const GB: u64 = 1 << 30;
    let invite = std::env::var("CHAT_INVITE_CODE").unwrap_or_default();
    if invite.len() < MIN_INVITE_CODE {
        return Err(format!("Set CHAT_INVITE_CODE to {MIN_INVITE_CODE} or more characters. People need it to make an account.").into());
    }
    let dir = PathBuf::from(std::env::var("CHAT_DATA_DIR").unwrap_or_else(|_| "data".into()));
    let pool = db::open(&dir.join("chat.db")).await.map_err(|e| format!("could not open the database in {}: {e}", dir.display()))?;
    let owners = std::env::var("CHAT_OWNERS").unwrap_or_default();
    let chat = chat::Chat::new(pool, invite)
        .with_media_dir(dir.join("media"))
        .with_retention_days(number("CHAT_RETENTION_DAYS", 0)? as i64)
        .with_approval_bytes(number("CHAT_APPROVAL_GB", 10)? * GB)
        .with_burst(number("CHAT_UPLOAD_BURST_GB", 10)? * GB, number("CHAT_UPLOAD_BURST_MINUTES", 60)? as i64)
        .with_owners(owners.split(|c: char| c == ',' || c.is_whitespace()).map(str::to_owned).collect());
    moderation::apply_owners(&chat).await;
    if let Ok(text) = std::fs::read_to_string(dir.join("invites.txt")) {
        println!("{} new invite codes from invites.txt", accounts::import_invites(&chat, &text).await);
    }
    Ok(chat)
}

/// Answers on `listener` with an empty database that is forgotten afterwards, for tests of the apps.
pub async fn serve_in_memory(listener: tokio::net::TcpListener, invite: &str, voice: Option<voice::VoiceConfig>, files: std::path::PathBuf) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let chat = Arc::new(chat::Chat::new(db::open_memory().await?, invite.into()).with_media_dir(files));
    let router = build_router(Arc::new(AppState { chat, voice }), RouterConfig::default());
    Ok(axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>()).await?)
}

/// Runs the server as the environment describes it, until Ctrl+C.
pub async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let addr = std::env::var("CHAT_ADDR").unwrap_or_else(|_| DEFAULT_ADDR.into());
    let addr: SocketAddr = addr.parse().map_err(|e| format!("CHAT_ADDR {addr:?}: {e}"))?;
    let voice = voice::VoiceConfig::from_env()?;
    if voice.is_none() {
        println!("calls are off: LIVEKIT_KEYS is not set");
    }
    let chat = Arc::new(open_chat().await?);
    retention::spawn(chat.clone());
    let max_mb = number("CHAT_MAX_UPLOAD_MB", 0)?;
    let name = std::env::var("CHAT_NAME").ok().filter(|name| !name.trim().is_empty());
    let config = RouterConfig {
        name: name.map_or_else(Name::default, |name| Name(name.trim().into())),
        max_upload: (max_mb > 0).then_some(max_mb << 20),
        giphy: Arc::new(gifs::GiphyConfig::from_env()),
        trust_proxy: std::env::var("CHAT_TRUST_PROXY").as_deref() == Ok("1"),
    };
    let listener = tokio::net::TcpListener::bind(addr).await?;
    println!("listening on http://{}", listener.local_addr()?);
    axum::serve(
        // Small packets are sent at once instead of being held back and combined
        listener.tap_io(|stream| drop(stream.set_nodelay(true))),
        build_router(Arc::new(AppState { chat, voice }), config).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async { drop(tokio::signal::ctrl_c().await) })
    .await?;
    Ok(())
}
