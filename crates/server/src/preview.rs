//! Link previews. The server fetches a page for the people in chat (so their
//! addresses never reach the linked site) and returns its title, description and
//! picture.
//!
//! The server sits in someone's home, so fetching "any address" would let a chat
//! message probe the home network. Only public internet addresses are fetched:
//! the host is resolved here, every address must be public, the connection goes to
//! the address that was checked, and redirects are followed by hand with the same
//! checks.

use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
};
use base64::Engine;
use reqwest::Url;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    accounts::AuthUser,
    chat::{ApiError, ApiResult, chat},
    AppState,
};

const MAX_PAGE_BYTES: usize = 512 * 1024;
const MAX_IMAGE_BYTES: usize = 1_500_000;
const MAX_REDIRECTS: usize = 3;
const CACHE_FOR: Duration = Duration::from_secs(60 * 60);
const CACHE_MAX: usize = 200;

/// True for an address on the public internet.
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_unspecified()
                || v4.is_multicast()
                || o[0] == 0
                // 100.64.0.0/10: carrier-grade NAT, which is what Tailscale uses.
                || (o[0] == 100 && (64..128).contains(&o[1]))
                // Documentation and benchmarking ranges.
                || (o[0] == 192 && o[1] == 0 && o[2] == 2)
                || (o[0] == 198 && o[1] == 51 && o[2] == 100)
                || (o[0] == 203 && o[1] == 0 && o[2] == 113)
                || (o[0] == 198 && (18..20).contains(&o[1]))
                || o[0] >= 240)
        }
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_public(IpAddr::V4(mapped));
            }
            let first = v6.segments()[0];
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                // fc00::/7 unique local, fe80::/10 link local, 2001:db8::/32 docs.
                || (first & 0xfe00) == 0xfc00
                || (first & 0xffc0) == 0xfe80
                || (first == 0x2001 && v6.segments()[1] == 0x0db8))
        }
    }
}

/// Tests may point at a stand-in server on this computer.
fn allow_private() -> bool {
    cfg!(test) && std::env::var("PREVIEW_TEST_ALLOW_PRIVATE").is_ok()
}

fn refused() -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, "That link cannot be previewed.")
}

/// Resolves the host and keeps only public addresses (all of them must be).
async fn safe_address(url: &Url) -> Result<(String, SocketAddr), ApiError> {
    if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() {
        return Err(refused());
    }
    let host = url.host_str().ok_or_else(refused)?.to_owned();
    let port = url.port_or_known_default().ok_or_else(refused)?;
    let addresses: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), port))
        .await
        .map_err(|_| refused())?
        .collect();
    if addresses.is_empty() || (!allow_private() && addresses.iter().any(|a| !is_public(a.ip()))) {
        return Err(refused());
    }
    Ok((host, addresses[0]))
}

struct Fetched {
    content_type: String,
    body: Vec<u8>,
    url: Url,
}

/// How long a per-address client (and its connection pool) is reused.
const CLIENT_FOR: Duration = Duration::from_secs(10 * 60);
const CLIENT_MAX: usize = 64;

type ClientCache = Mutex<HashMap<(String, SocketAddr), (Instant, reqwest::Client)>>;

fn clients() -> &'static ClientCache {
    static CLIENTS: OnceLock<ClientCache> = OnceLock::new();
    CLIENTS.get_or_init(Default::default)
}

/// The client pinned to one checked address, built once and reused until
/// it ages out: building a client (TLS setup, a fresh pool) for every page,
/// picture and redirect hop was the expensive part of a preview. The pin
/// itself is unchanged — each hop still resolves and checks its address
/// first (see `safe_address`), and only then reuses that address's client.
fn client_for(host: &str, address: SocketAddr) -> Result<reqwest::Client, ApiError> {
    let key = (host.to_owned(), address);
    if let Ok(cache) = clients().lock()
        && let Some((at, client)) = cache.get(&key)
        && at.elapsed() < CLIENT_FOR
    {
        return Ok(client.clone());
    }
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(6))
        .user_agent("Mozilla/5.0 (compatible; chat link preview)")
        // Connect to the address that was just checked, not a fresh lookup.
        .resolve(host, address)
        .build()
        .map_err(|_| refused())?;
    if let Ok(mut cache) = clients().lock() {
        cache.retain(|_, (at, _)| at.elapsed() < CLIENT_FOR);
        if cache.len() >= CLIENT_MAX {
            cache.clear();
        }
        cache.insert(key, (Instant::now(), client.clone()));
    }
    Ok(client)
}

/// A GET that only talks to public addresses, with a size limit.
async fn fetch(start: &Url, limit: usize, accept: &str) -> Result<Fetched, ApiError> {
    let mut url = start.clone();
    for _ in 0..=MAX_REDIRECTS {
        let (host, address) = safe_address(&url).await?;
        let client = client_for(&host, address)?;
        let mut response = client
            .get(url.clone())
            .header("accept", accept)
            .send()
            .await
            .map_err(|_| refused())?;
        if response.status().is_redirection() {
            let next = response
                .headers()
                .get("location")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| url.join(value).ok())
                .ok_or_else(refused)?;
            url = next;
            continue;
        }
        if !response.status().is_success() {
            return Err(refused());
        }
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| refused())? {
            body.extend_from_slice(&chunk);
            if body.len() >= limit {
                body.truncate(limit);
                break;
            }
        }
        return Ok(Fetched {
            content_type,
            body,
            url,
        });
    }
    Err(refused())
}

fn decode_entities(text: &str) -> String {
    text.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
}

/// The attributes of one tag, like `property="og:title" content="Hi"`.
fn attributes(tag: &str) -> HashMap<String, String> {
    let mut found = HashMap::new();
    let bytes = tag.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        let start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
        {
            i += 1;
        }
        let name = tag[start..i].to_ascii_lowercase();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            let value = if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let quote = bytes[i];
                i += 1;
                let from = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                let value = &tag[from..i.min(bytes.len())];
                i += 1;
                value
            } else {
                let from = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                &tag[from..i]
            };
            if !name.is_empty() {
                found.insert(name, decode_entities(value));
            }
        } else if !name.is_empty() {
            found.insert(name, String::new());
        }
    }
    found
}

#[derive(Debug, Default, PartialEq)]
pub struct Page {
    pub title: Option<String>,
    pub description: Option<String>,
    pub site: Option<String>,
    pub image: Option<String>,
}

/// Title, description, site name and picture from a page's `<meta>` tags.
pub fn read_page(html: &str) -> Page {
    let mut page = Page::default();
    let lower = html.to_ascii_lowercase();
    let mut from = 0;
    let mut meta_title = None;
    let mut meta_description = None;
    while let Some(at) = lower[from..].find("<meta") {
        let begin = from + at + 5;
        let Some(len) = lower[begin..].find('>') else {
            break;
        };
        let attrs = attributes(&html[begin..begin + len]);
        from = begin + len;
        let key = attrs
            .get("property")
            .or_else(|| attrs.get("name"))
            .map(|key| key.to_ascii_lowercase());
        let (Some(key), Some(content)) = (key, attrs.get("content")) else {
            continue;
        };
        let content = content.trim();
        if content.is_empty() {
            continue;
        }
        match key.as_str() {
            "og:title" | "twitter:title" => page.title = page.title.take().or(Some(content.into())),
            "og:description" | "twitter:description" => {
                page.description = page.description.take().or(Some(content.into()))
            }
            "og:site_name" => page.site = Some(content.into()),
            "og:image" | "twitter:image" => page.image = page.image.take().or(Some(content.into())),
            "description" => meta_description = Some(content.to_owned()),
            "title" => meta_title = Some(content.to_owned()),
            _ => {}
        }
    }
    if page.title.is_none() {
        // The <title> element, when there is no og:title.
        if let (Some(open), Some(close)) = (lower.find("<title"), lower.find("</title>")) {
            if let Some(gt) = lower[open..close.max(open)].find('>') {
                let text = decode_entities(html[open + gt + 1..close].trim());
                if !text.is_empty() {
                    page.title = Some(text);
                }
            }
        }
        page.title = page.title.take().or(meta_title);
    }
    page.description = page.description.take().or(meta_description);
    for value in [&mut page.title, &mut page.description]
        .into_iter()
        .flatten()
    {
        *value = value.chars().take(300).collect();
    }
    page
}

/// Where YouTube describes a video. Its watch pages put their `<meta>` tags past
/// `MAX_PAGE_BYTES`, so those are never reached.
fn youtube_oembed(url: &Url) -> Option<Url> {
    let host = url.host_str()?.to_ascii_lowercase();
    let is_video = matches!(
        host.as_str(),
        "youtube.com" | "www.youtube.com" | "m.youtube.com"
    ) && url.path() == "/watch"
        && url.query_pairs().any(|(key, _)| key == "v");
    if !is_video {
        return None;
    }
    Url::parse_with_params(
        "https://www.youtube.com/oembed",
        [("format", "json"), ("url", url.as_str())],
    )
    .ok()
}

/// Title, channel and picture from YouTube's description of a video.
fn read_oembed(body: &[u8]) -> Option<Page> {
    let found: Value = serde_json::from_slice(body).ok()?;
    let text = |key: &str| found.get(key)?.as_str().map(str::to_owned);
    Some(Page {
        title: Some(text("title")?),
        description: text("author_name"),
        site: Some("YouTube".into()),
        image: text("thumbnail_url"),
    })
}

fn cache() -> &'static Mutex<HashMap<String, (Instant, Value)>> {
    static CACHE: OnceLock<Mutex<HashMap<String, (Instant, Value)>>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

#[derive(Deserialize)]
pub struct PreviewQuery {
    url: String,
}

/// `GET /api/preview?url=...`: what a link points at.
pub async fn preview(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Query(query): Query<PreviewQuery>,
) -> ApiResult<Value> {
    let chat = chat(&state);
    if !chat.allow(&format!("preview:{}", user.id), 40, Duration::from_secs(60)) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "Slow down. Try again in a minute.",
        ));
    }
    let url = Url::parse(query.url.trim()).map_err(|_| refused())?;
    let key = url.as_str().to_owned();
    if let Ok(mut cached) = cache().lock() {
        cached.retain(|_, (at, _)| at.elapsed() < CACHE_FOR);
        if let Some((_, value)) = cached.get(&key) {
            return Ok(Json(value.clone()));
        }
    }
    let (read, page_url) = if let Some(address) = youtube_oembed(&url) {
        let found = fetch(&address, MAX_PAGE_BYTES, "application/json").await?;
        (read_oembed(&found.body).ok_or_else(refused)?, url.clone())
    } else {
        let page = fetch(&url, MAX_PAGE_BYTES, "text/html,application/xhtml+xml").await?;
        if !page.content_type.contains("text/html") && !page.content_type.contains("xhtml") {
            return Err(refused());
        }
        (read_page(&String::from_utf8_lossy(&page.body)), page.url)
    };
    if read.title.is_none() && read.description.is_none() && read.image.is_none() {
        return Err(refused());
    }
    // The picture is fetched here too, and sent along inside the answer.
    let mut image = Value::Null;
    if let Some(address) = read
        .image
        .as_deref()
        .and_then(|href| page_url.join(href).ok())
    {
        if let Ok(found) = fetch(&address, MAX_IMAGE_BYTES, "image/*").await {
            if let Some(mime) = crate::media::sniff(&found.body) {
                let data = base64::engine::general_purpose::STANDARD.encode(&found.body);
                image = json!(format!("data:{mime};base64,{data}"));
            }
        }
    }
    let host = page_url.host_str().unwrap_or("").to_owned();
    let value = json!({
        "url": page_url.as_str(),
        "title": read.title,
        "description": read.description,
        "site": read.site.unwrap_or(host),
        "image": image,
    });
    if let Ok(mut cached) = cache().lock() {
        if cached.len() >= CACHE_MAX {
            cached.clear();
        }
        cached.insert(key, (Instant::now(), value.clone()));
    }
    Ok(Json(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn youtube_videos_are_read_from_oembed() {
        let parse = |text: &str| Url::parse(text).unwrap();
        let address = youtube_oembed(&parse("https://www.youtube.com/watch?v=M7lc1UVf-VE"))
            .expect("a watch link");
        assert_eq!(address.host_str(), Some("www.youtube.com"));
        assert_eq!(address.path(), "/oembed");
        assert!(
            address
                .query_pairs()
                .any(|(key, value)| key == "url"
                    && value == "https://www.youtube.com/watch?v=M7lc1UVf-VE")
        );
        for other in [
            "https://www.youtube.com/@somechannel",
            "https://www.youtube.com/watch",
            "https://youtube.com.evil.test/watch?v=M7lc1UVf-VE",
            "https://example.com/watch?v=M7lc1UVf-VE",
        ] {
            assert_eq!(youtube_oembed(&parse(other)), None, "{other}");
        }

        let page = read_oembed(
            br#"{"title":"A video","author_name":"A channel","thumbnail_url":"https://i.ytimg.com/vi/x/hqdefault.jpg"}"#,
        )
        .unwrap();
        assert_eq!(page.title.as_deref(), Some("A video"));
        assert_eq!(page.description.as_deref(), Some("A channel"));
        assert_eq!(page.site.as_deref(), Some("YouTube"));
        assert_eq!(
            page.image.as_deref(),
            Some("https://i.ytimg.com/vi/x/hqdefault.jpg")
        );
        assert!(read_oembed(b"Not Found").is_none());
        assert!(read_oembed(br#"{"author_name":"no title"}"#).is_none());
    }

    #[test]
    fn only_public_addresses_are_fetched() {
        for bad in [
            "127.0.0.1",
            "10.1.2.3",
            "192.168.1.5",
            "172.16.0.1",
            "169.254.169.254",
            "100.64.0.1",
            "100.100.100.100",
            "0.0.0.0",
            "::1",
            "fd12:3456::1",
            "fe80::1",
            "::ffff:192.168.0.1",
        ] {
            assert!(!is_public(bad.parse().unwrap()), "{bad} must be refused");
        }
        for good in ["8.8.8.8", "1.1.1.1", "93.184.216.34", "2606:4700::1111"] {
            assert!(is_public(good.parse().unwrap()), "{good} should be allowed");
        }
    }

    #[test]
    fn page_details_come_from_meta_tags() {
        let html = r#"<html><head>
            <title>Fallback &amp; title</title>
            <meta property="og:title" content="A &quot;great&quot; page">
            <meta property='og:description' content='Short text'/>
            <META NAME="description" CONTENT="ignored">
            <meta property="og:image" content="/pic.png">
            <meta property="og:site_name" content="Example">
        </head></html>"#;
        let page = read_page(html);
        assert_eq!(page.title.as_deref(), Some("A \"great\" page"));
        assert_eq!(page.description.as_deref(), Some("Short text"));
        assert_eq!(page.image.as_deref(), Some("/pic.png"));
        assert_eq!(page.site.as_deref(), Some("Example"));
        let only_title = read_page("<title>Just this</title>");
        assert_eq!(only_title.title.as_deref(), Some("Just this"));
    }
}
