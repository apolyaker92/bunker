use super::*;

#[tokio::test]
async fn health_says_what_is_set_up() {
    let (status, body) = call(&chat_app().await, "GET", "/health", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!((&body["status"], &body["voice"]), (&"ok".into(), &false.into()));
}

#[test]
fn default_address_is_loopback() {
    assert!(DEFAULT_ADDR.parse::<SocketAddr>().unwrap().ip().is_loopback());
}

#[test]
fn the_address_a_visitor_sends_is_not_believed() {
    let mut headers = HeaderMap::new();
    assert_eq!(visitor(&headers), None);
    headers.insert("x-forwarded-for", "1.1.1.1, 203.0.113.9".parse().unwrap());
    assert_eq!(visitor(&headers), "203.0.113.9".parse().ok());
    headers.insert("x-forwarded-for", "not an address".parse().unwrap());
    assert_eq!(visitor(&headers), None);
}

/// Everything but the health check, signing in and the live socket (which signs in by itself) needs a session.
#[tokio::test]
async fn every_route_needs_a_session() {
    let app = chat_app().await;
    let source = include_str!("../lib.rs");
    let open = ["/health", "/api/auth/register", "/api/auth/login", "/api/ws"];
    let mut checked = 0;
    for part in source.split(".route(").skip(1) {
        let Some(path) = part.split('"').nth(1).filter(|path| path.starts_with('/')) else { continue };
        if open.contains(&path) {
            continue;
        }
        let uri = path.replace("{id}", "1").replace("{userId}", "1");
        for (name, method) in [("get(", "GET"), ("post(", "POST"), ("put(", "PUT"), ("patch(", "PATCH"), ("delete(", "DELETE")] {
            if !part.contains(name) {
                continue;
            }
            // Only the methods this route has: others answer 405
            let (status, _) = call(&app, method, &uri, None, None).await;
            if status != StatusCode::METHOD_NOT_ALLOWED {
                assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {uri}");
                checked += 1;
            }
        }
    }
    assert!(checked > 50, "only {checked} routes checked");
}
