//! The chat server: accounts, servers and channels, messages, files and call passes.

mod access;
mod accounts;
mod admin;
mod approvals;
mod burst;
mod calls;
mod chat;
mod db;
mod emojis;
mod gifs;
mod media;
mod moderation;
mod pins;
mod polls;
mod presence;
mod preview;
mod retention;
mod servers;
mod settings;
mod setup;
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

pub struct AppState {
    pub chat: Arc<chat::Chat>,
}

async fn health(State(state): State<Arc<AppState>>) -> Json<Value> {
    let settings = state.chat.settings();
    Json(json!({
        "status": "ok",
        // What this community is called, for the sign-in screen
        "name": settings.name,
        "version": env!("CARGO_PKG_VERSION"),
        "voice": settings.voice.is_some(),
        // Days chat is kept before it is deleted (0: forever), and the size that needs an admin's approval.
        "retentionDays": settings.retention_days,
        "approvalBytes": settings.approval_bytes,
    }))
}

/// When the server started.
#[derive(Clone, Copy)]
struct Started(std::time::Instant);

#[derive(Clone, Default)]
struct RouterConfig {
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
        .route("/", get(setup::root))
        .route("/admin", get(setup::page))
        .route("/setup", get(setup::page))
        .route("/admin/admin.js", get(setup::script))
        .route("/admin/admin.css", get(setup::style))
        .route("/admin/wide.ttf", get(setup::wide_font))
        .route("/admin/text.ttf", get(setup::text_font))
        .route("/admin/bold.ttf", get(setup::bold_font))
        .route("/api/setup", get(setup::needed).post(setup::finish))
        .route("/api/admin/overview", get(setup::overview))
        .route("/api/admin/settings", get(settings::get).patch(settings::update))
        .route("/api/admin/invite-code", post(settings::new_invite_code))
        .route("/api/admin/calls", post(settings::set_up_calls))
        .route("/api/admin/invites", post(setup::invite).delete(setup::cancel_invites))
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
        .route(
            "/api/emojis",
            get(emojis::list).post(emojis::create).layer(DefaultBodyLimit::max(emojis::MAX_BYTES + 4096)),
        )
        .route("/api/emojis/{id}", delete(emojis::remove))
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
        .layer(Extension(Started(std::time::Instant::now())))
        .layer(Extension(config.giphy));
    let everywhere = config.trust_proxy;
    router.layer(middleware::from_fn(move |request, next| behind_proxy(everywhere, request, next)))
}

/// The visitor's address, as added by the proxy. A proxy appends the address it saw, so only the last
/// entry can be trusted: anything before it, the visitor could have sent.
fn visitor(headers: &HeaderMap) -> Option<std::net::IpAddr> {
    let all = headers.get_all("x-forwarded-for").iter().next_back()?;
    all.to_str().ok()?.rsplit(',').next()?.trim().parse().ok()
}

/// Behind a proxy every request comes from the proxy, so without this one person's failed sign-ins
/// would count against everybody.
///
/// A proxy on this computer is believed. One elsewhere only with `CHAT_TRUST_PROXY`, because otherwise anyone
/// could claim any address.
async fn behind_proxy(everywhere: bool, mut request: Request, next: Next) -> Response {
    let here = request.extensions().get::<ConnectInfo<SocketAddr>>().is_some_and(|from| from.0.ip().is_loopback());
    if (everywhere || here) && let Some(address) = visitor(request.headers())
    {
        request.extensions_mut().insert(ConnectInfo(SocketAddr::new(address, 0)));
    }
    next.run(request).await
}

async fn open_chat() -> Result<chat::Chat, Box<dyn std::error::Error>> {
    let env = |name: &str| std::env::var(name).ok();
    let dir = PathBuf::from(env("CHAT_DATA_DIR").unwrap_or_else(|| "data".into()));
    let pool = db::open(&dir.join("chat.db")).await.map_err(|e| format!("could not open the database in {}: {e}", dir.display()))?;
    let settings = settings::load(&pool, env).await?;
    let owners = env("CHAT_OWNERS").unwrap_or_default();
    let mut chat = chat::Chat::with(pool, settings)
        .with_media_dir(dir.join("media"))
        .with_owners(owners.split(|c: char| c == ',' || c.is_whitespace()).map(str::to_owned).collect());
    moderation::apply_owners(&chat).await;
    if let Ok(text) = std::fs::read_to_string(dir.join("invites.txt")) {
        println!("{} new invite codes from invites.txt", accounts::import_invites(&chat, &text).await);
    }
    chat.data_dir = Some(dir);
    Ok(chat)
}

/// Answers on `listener` with an empty database that is forgotten afterwards, for tests of the apps.
pub async fn serve_in_memory(listener: tokio::net::TcpListener, invite: &str, voice: Option<voice::VoiceConfig>, files: PathBuf) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut settings = settings::Settings::plain(invite.into());
    settings.voice = voice;
    let chat = Arc::new(chat::Chat::with(db::open_memory().await?, settings).with_media_dir(files));
    let router = build_router(Arc::new(AppState { chat }), RouterConfig::default());
    Ok(axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>()).await?)
}

/// Ctrl+C, or the system asking the server to stop.
async fn asked_to_stop() {
    #[cfg(unix)]
    if let Ok(mut end) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
        tokio::select! {
            _ = end.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}

/// Runs the server until it is asked to stop.
pub async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let chat = Arc::new(open_chat().await?);
    let code = setup::offer(&chat).await;
    let config = RouterConfig {
        giphy: Arc::new(gifs::GiphyConfig::new(
            std::env::var("GIPHY_API_BASE").unwrap_or_else(|_| "https://api.giphy.com".into()),
            chat.settings().giphy_keys.clone(),
        )),
        trust_proxy: std::env::var("CHAT_TRUST_PROXY").as_deref() == Ok("1"),
    };
    let router = build_router(Arc::new(AppState { chat: chat.clone() }), config);
    let mut addr = chat.settings().addr;
    let mut listener = tokio::net::TcpListener::bind(addr).await.map_err(|e| format!("could not answer on {addr}: {e}"))?;
    let port = listener.local_addr()?.port();
    match code {
        Some(code) => {
            let url = format!("http://localhost:{port}/setup#{code}");
            println!("\nThis server is new. Set it up in a browser:\n\n    {url}\n");
            // It may have no screen, or be looked at from elsewhere
            let ip = if addr.ip().is_unspecified() { setup::network_address() } else { Some(addr.ip()) };
            if let Some(ip) = ip.filter(|ip| !ip.is_loopback()) {
                println!("or from another computer on your network:\n\n    http://{}/setup#{code}\n", SocketAddr::new(ip, port));
            }
            // Someone is looking at this window, so it is most likely their own computer
            if std::io::IsTerminal::is_terminal(&std::io::stdin()) && std::env::var_os("CHAT_NO_BROWSER").is_none() {
                setup::open_browser(&url);
            }
        }
        None => println!("The dashboard is at http://localhost:{port}/admin"),
    }
    retention::spawn(chat.clone());
    let calls = calls::keep(chat.clone());
    let stop = asked_to_stop();
    tokio::pin!(calls, stop);
    loop {
        println!("answering on {addr}");
        // Small packets are sent at once instead of being held back and combined
        let quick = listener.tap_io(|stream| drop(stream.set_nodelay(true)));
        let serve = axum::serve(quick, router.clone().into_make_service_with_connect_info::<SocketAddr>()).into_future();
        tokio::select! {
            done = serve => return Ok(done?),
            () = &mut stop => return Ok(()),
            () = &mut calls => {}
            // Whoever is connected stays connected
            () = chat.moved.notified() => {}
        }
        let new = chat.settings().addr;
        listener = match tokio::net::TcpListener::bind(new).await {
            Ok(l) => {
                addr = new;
                l
            }
            Err(e) => {
                eprintln!("could not answer on {new}: {e}. Staying on {addr}.");
                tokio::net::TcpListener::bind(addr).await?
            }
        };
    }
}

/// Gives someone a new password, for an admin who forgot theirs. It is run on the server's own computer.
pub async fn reset_password(username: &str) -> Result<(), Box<dyn std::error::Error>> {
    let chat = open_chat().await?;
    let password = settings::new_code();
    let hash = accounts::hash_password(password.clone()).await.map_err(|e| e.1)?;
    let id: Option<i64> = sqlx::query_scalar("UPDATE users SET password_hash = ? WHERE username = ? COLLATE NOCASE RETURNING id")
        .bind(hash)
        .bind(username)
        .fetch_optional(&chat.db)
        .await?;
    let id = id.ok_or_else(|| format!("There is no account called {username}."))?;
    sqlx::query("DELETE FROM sessions WHERE user_id = ?").bind(id).execute(&chat.db).await?;
    println!("The new password of {username} is {password}\nThey are signed out everywhere. They can change it after signing in.");
    Ok(())
}
