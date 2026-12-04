//! Havana, the console, served by the API itself.
//!
//! The bundle in `caiman-ui/dist` is compiled into the binary, so a node is
//! one file and its console always matches its API. Nothing here needs a
//! token: these are the public files of the page, and every call the page
//! makes goes through the guarded routes.

use axum::{
    body::Body,
    http::{header, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    Json,
};
use include_dir::{include_dir, Dir};
use serde_json::json;

static BUNDLE: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/../caiman-ui/dist");

/// Paths that belong to the API. A miss under one of them is a 404 in JSON,
/// never the page: a client that mistypes a route must not get HTML back.
const API_PREFIXES: [&str; 4] = ["/api", "/auth", "/cluster", "/health"];

fn is_api_path(path: &str) -> bool {
    API_PREFIXES.iter().any(|p| {
        path == *p || path.strip_prefix(p).is_some_and(|rest| rest.starts_with('/'))
    })
}

fn content_type(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn not_found() -> Response {
    (StatusCode::NOT_FOUND, Json(json!({ "error": "not found" }))).into_response()
}

fn file(path: &str, head: bool) -> Option<Response> {
    let f = BUNDLE.get_file(path)?;
    // Vite names everything under assets/ after its content, so those can be
    // kept forever. The page itself must be asked for again each time, or a
    // browser would go on loading the assets of the previous version.
    let cache = if path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    let body = if head { Body::empty() } else { Body::from(f.contents()) };
    Some(
        Response::builder()
            .header(header::CONTENT_TYPE, content_type(path))
            .header(header::CONTENT_LENGTH, f.contents().len())
            .header(header::CACHE_CONTROL, cache)
            .header("x-content-type-options", "nosniff")
            .body(body)
            .unwrap(),
    )
}

/// Everything no route took.
pub async fn serve(method: Method, uri: Uri) -> Response {
    let path = uri.path();
    if is_api_path(path) {
        return not_found();
    }
    if method != Method::GET && method != Method::HEAD {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let head = method == Method::HEAD;
    let rel = path.trim_start_matches('/');
    if let Some(r) = file(rel, head) {
        return r;
    }
    // A missing asset is a real miss. Any other path is a place inside the
    // page, which the page itself resolves.
    if rel.starts_with("assets/") {
        return not_found();
    }
    file("index.html", head).unwrap_or_else(not_found)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn get(path: &str) -> Response {
        serve(Method::GET, path.parse().unwrap()).await
    }

    fn header_of(r: &Response, name: header::HeaderName) -> String {
        r.headers().get(name).map(|v| v.to_str().unwrap().to_string()).unwrap_or_default()
    }

    #[tokio::test]
    async fn the_page_is_served_at_the_root_and_never_cached() {
        let r = get("/").await;
        assert_eq!(r.status(), StatusCode::OK);
        assert!(header_of(&r, header::CONTENT_TYPE).starts_with("text/html"));
        assert_eq!(header_of(&r, header::CACHE_CONTROL), "no-cache");
    }

    #[tokio::test]
    async fn an_asset_is_served_with_its_type_and_kept() {
        let js = BUNDLE
            .get_dir("assets")
            .expect("the bundle has assets")
            .files()
            .find(|f| f.path().extension().is_some_and(|e| e == "js"))
            .expect("the bundle has a script");
        let r = get(&format!("/{}", js.path().display())).await;
        assert_eq!(r.status(), StatusCode::OK);
        assert!(header_of(&r, header::CONTENT_TYPE).starts_with("text/javascript"));
        assert!(header_of(&r, header::CACHE_CONTROL).contains("immutable"));
    }

    #[tokio::test]
    async fn a_place_inside_the_page_gets_the_page() {
        let r = get("/nodes").await;
        assert_eq!(r.status(), StatusCode::OK);
        assert!(header_of(&r, header::CONTENT_TYPE).starts_with("text/html"));
    }

    #[tokio::test]
    async fn a_missing_api_route_or_asset_is_not_the_page() {
        for p in ["/api/nothing", "/api", "/auth/x", "/cluster/raft", "/assets/gone.js", "/health/x"] {
            let r = get(p).await;
            assert_eq!(r.status(), StatusCode::NOT_FOUND, "{p}");
            assert!(header_of(&r, header::CONTENT_TYPE).starts_with("application/json"), "{p}");
        }
        // Only a whole path segment makes it an API path.
        assert_eq!(get("/apiary").await.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn nothing_outside_the_bundle_is_reachable() {
        for p in ["/../Cargo.toml", "/assets/../../Cargo.toml", "/%2e%2e/Cargo.toml"] {
            let r = serve(Method::GET, p.parse().unwrap()).await;
            let ct = header_of(&r, header::CONTENT_TYPE);
            assert!(ct.starts_with("text/html") || r.status() == StatusCode::NOT_FOUND, "{p}: {ct}");
        }
    }

    #[tokio::test]
    async fn writing_to_the_page_is_refused() {
        let r = serve(Method::POST, "/".parse().unwrap()).await;
        assert_eq!(r.status(), StatusCode::METHOD_NOT_ALLOWED);
    }
}
