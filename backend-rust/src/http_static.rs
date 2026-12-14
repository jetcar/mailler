//! Static Passi Vue app and client-side route fallback, replacing WebApp's
//! `UseDefaultFiles`/`UseStaticFiles`/`MapFallbackToFile` pipeline.
use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{Method, StatusCode, header},
    middleware::{self, Next},
    response::Response,
};
use std::{path::PathBuf, sync::Arc};

#[derive(Clone)]
struct StaticRoot(Arc<PathBuf>);

#[derive(Clone)]
struct MailerStaticRoot(Arc<PathBuf>);

pub fn with_environment(app: Router) -> Result<Router, &'static str> {
    let Some(value) = std::env::var_os("PASSI_WEBAPP_WWWROOT").filter(|value| !value.is_empty())
    else {
        return Ok(app);
    };
    let root = PathBuf::from(value);
    if !root.is_absolute() {
        return Err("WebApp wwwroot must be an absolute directory");
    }
    let root = root
        .canonicalize()
        .map_err(|_| "WebApp wwwroot does not exist")?;
    if !root.is_dir() {
        return Err("WebApp wwwroot is not a directory");
    }
    Ok(with_root(app, root))
}

pub fn with_mailer_environment(app: Router) -> Result<Router, &'static str> {
    let root = match std::env::var_os("PASSI_MAILLER_WWWROOT").filter(|value| !value.is_empty()) {
        Some(value) => PathBuf::from(value),
        None => {
            let default = PathBuf::from("/app/public");
            if default.is_dir() {
                default
            } else {
                return Ok(app);
            }
        }
    };
    if !root.is_absolute() {
        return Err("Mailer wwwroot must be an absolute directory");
    }
    let root = root
        .canonicalize()
        .map_err(|_| "Mailer wwwroot does not exist")?;
    if !root.is_dir() {
        return Err("Mailer wwwroot is not a directory");
    }
    Ok(app.layer(middleware::from_fn_with_state(
        MailerStaticRoot(Arc::new(root)),
        mailer_endpoint,
    )))
}

fn with_root(app: Router, root: PathBuf) -> Router {
    app.layer(middleware::from_fn_with_state(
        StaticRoot(Arc::new(root)),
        endpoint,
    ))
}

async fn endpoint(State(root): State<StaticRoot>, request: Request, next: Next) -> Response {
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let headers = request.headers().clone();
    let response = next.run(request).await;
    if response.status() != StatusCode::NOT_FOUND {
        return response;
    }
    if mailer_asset_referer(&path, &headers) {
        return response;
    }

    if method != Method::GET && method != Method::HEAD {
        if !reserved(&path)
            && !path
                .rsplit('/')
                .next()
                .is_some_and(|part| part.contains('.'))
        {
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::METHOD_NOT_ALLOWED;
            return response;
        }
        return response;
    }

    if let Some((bytes, media_type)) = static_file(&root.0, &path).await {
        return response_for(&method, bytes, media_type, &headers, true);
    }
    if reserved(&path)
        || path
            .rsplit('/')
            .next()
            .is_some_and(|part| part.contains('.'))
    {
        return response;
    }
    match static_file(&root.0, "/index.html").await {
        Some((bytes, media_type)) => response_for(&method, bytes, media_type, &headers, false),
        None => response,
    }
}

async fn mailer_endpoint(
    State(root): State<MailerStaticRoot>,
    mut request: Request,
    next: Next,
) -> Response {
    let method = request.method().clone();
    let original_path = request.uri().path().to_owned();
    let headers = request.headers().clone();

    if let Some(path) = mailler_backend_alias(&original_path) {
        let query = request
            .uri()
            .query()
            .map(|query| format!("?{query}"))
            .unwrap_or_default();
        if let Ok(uri) = format!("{path}{query}").parse() {
            *request.uri_mut() = uri;
        }
    }

    let response = next.run(request).await;
    if response.status() != StatusCode::NOT_FOUND {
        return response;
    }

    if original_path == "/mailler" && (method == Method::GET || method == Method::HEAD) {
        let mut response = Response::new(Body::empty());
        *response.status_mut() = StatusCode::MOVED_PERMANENTLY;
        response.headers_mut().insert(
            header::LOCATION,
            "/mailler/".parse().expect("valid static redirect"),
        );
        return response;
    }

    let Some(path) = mailer_static_path(&original_path, &headers) else {
        return response;
    };

    if method != Method::GET && method != Method::HEAD {
        if !mailer_reserved(&path)
            && !path
                .rsplit('/')
                .next()
                .is_some_and(|part| part.contains('.'))
        {
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::METHOD_NOT_ALLOWED;
            return response;
        }
        return response;
    }

    if let Some((bytes, media_type)) = static_file(&root.0, &path).await {
        return response_for(&method, bytes, media_type, &headers, true);
    }
    if mailer_reserved(&path)
        || path
            .rsplit('/')
            .next()
            .is_some_and(|part| part.contains('.'))
    {
        return response;
    }
    match static_file(&root.0, "/index.html").await {
        Some((bytes, media_type)) => response_for(&method, bytes, media_type, &headers, false),
        None => response,
    }
}

fn mailler_backend_alias(path: &str) -> Option<String> {
    for (prefix, target) in [
        ("/mailler/api", "/api"),
        ("/mailler/auth", "/auth"),
        ("/mailler/oauth2/authorize", "/oauth2/authorize"),
        ("/webmail/oauth2/authorize", "/oauth2/authorize"),
    ] {
        if path == prefix {
            return Some(target.to_owned());
        }
        if let Some(suffix) = path.strip_prefix(prefix)
            && suffix.starts_with('/')
        {
            return Some(format!("{target}{suffix}"));
        }
    }
    None
}

fn mailer_static_path(path: &str, headers: &axum::http::HeaderMap) -> Option<String> {
    if path == "/mailler" || path == "/webmail" {
        return Some("/".to_owned());
    }
    for prefix in ["/mailler", "/webmail"] {
        if let Some(suffix) = path.strip_prefix(prefix)
            && suffix.starts_with('/')
        {
            return Some(suffix.to_owned());
        }
    }
    if ["/inbox", "/compose", "/settings"]
        .iter()
        .any(|prefix| path == *prefix || path.starts_with(&format!("{prefix}/")))
    {
        return Some(path.to_owned());
    }
    if mailer_asset_referer(path, headers) {
        return Some(path.to_owned());
    }
    None
}

fn mailer_asset_referer(path: &str, headers: &axum::http::HeaderMap) -> bool {
    if path != "/assets" && !path.starts_with("/assets/") {
        return false;
    }
    let referer = headers
        .get(header::REFERER)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    ["/mailler", "/webmail", "/inbox", "/compose"]
        .iter()
        .any(|needle| referer.contains(needle))
}

fn mailer_reserved(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    [
        "/api",
        "/auth",
        "/oauth2",
        "/.well-known",
        "/health",
        "/metrics",
    ]
    .iter()
    .any(|prefix| lower == *prefix || lower.starts_with(&format!("{prefix}/")))
}

fn reserved(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    [
        "/api",
        "/passiapi",
        "/openidc",
        "/mcp",
        "/health",
        "/metrics",
        "/login",
        "/logout",
        "/mailler",
        "/webmail",
        "/inbox",
        "/compose",
        "/settings",
        "/callback",
        "/.well-known",
    ]
    .iter()
    .any(|prefix| lower == *prefix || lower.starts_with(&format!("{prefix}/")))
}

async fn static_file(root: &std::path::Path, uri_path: &str) -> Option<(Vec<u8>, &'static str)> {
    let relative = percent_encoding::percent_decode_str(uri_path.strip_prefix('/')?)
        .decode_utf8()
        .ok()?;
    let relative = if relative.is_empty() {
        "index.html"
    } else {
        relative.as_ref()
    };
    if relative.split('/').any(|segment| {
        segment.is_empty()
            || segment == "."
            || segment == ".."
            || segment.contains('\\')
            || segment.chars().any(char::is_control)
    }) {
        return None;
    }
    let media_type = content_type(relative)?;
    let path = root.join(relative).canonicalize().ok()?;
    if !path.starts_with(root) || !path.is_file() {
        return None;
    }
    let bytes = tokio::task::spawn_blocking(move || std::fs::read(path))
        .await
        .ok()?
        .ok()?;
    Some((bytes, media_type))
}

fn content_type(relative: &str) -> Option<&'static str> {
    match relative.rsplit_once('.').map(|(_, extension)| extension) {
        Some("html") => Some("text/html; charset=utf-8"),
        Some("js" | "mjs") => Some("text/javascript"),
        Some("css") => Some("text/css"),
        Some("json") => Some("application/json"),
        Some("md") => Some("text/markdown"),
        Some("svg") => Some("image/svg+xml"),
        Some("png") => Some("image/png"),
        Some("ico") => Some("image/x-icon"),
        Some("jpg" | "jpeg") => Some("image/jpeg"),
        Some("woff") => Some("font/woff"),
        Some("woff2") => Some("font/woff2"),
        _ => None,
    }
}

fn response_for(
    method: &Method,
    bytes: Vec<u8>,
    media_type: &str,
    headers: &axum::http::HeaderMap,
    no_cache: bool,
) -> Response {
    let mut response = if method == Method::HEAD {
        let mut response = Response::new(Body::empty());
        if let Ok(value) = bytes.len().to_string().parse() {
            response.headers_mut().insert(header::CONTENT_LENGTH, value);
        }
        response
    } else {
        Response::new(Body::from(bytes))
    };
    *response.status_mut() = StatusCode::OK;
    let response_headers = response.headers_mut();
    response_headers.insert(
        header::CONTENT_TYPE,
        media_type.parse().expect("known static MIME type"),
    );
    if no_cache {
        response_headers.insert(header::CACHE_CONTROL, "no-cache, no-store".parse().unwrap());
        response_headers.insert(header::PRAGMA, "no-cache".parse().unwrap());
        response_headers.insert(header::EXPIRES, "-1".parse().unwrap());
    }
    response_headers.insert("X-Correlation-ID", correlation_id(headers));
    response
}

fn correlation_id(headers: &axum::http::HeaderMap) -> axum::http::HeaderValue {
    headers
        .get("X-Correlation-ID")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty() && value.len() <= 128 && value.is_ascii())
        .and_then(|value| value.parse().ok())
        .unwrap_or_else(|| {
            uuid::Uuid::new_v4()
                .to_string()
                .parse()
                .expect("uuid header")
        })
}

#[cfg(test)]
mod tests {
    use super::{mailer_reserved, mailer_static_path, mailler_backend_alias, with_root};
    use axum::{
        Router,
        body::{Body, to_bytes},
        http::{Method, Request, StatusCode, header},
    };
    use tower::ServiceExt;

    fn web_root() -> std::path::PathBuf {
        static ROOT: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
        ROOT.get_or_init(|| {
            let root =
                std::env::temp_dir().join(format!("mailler-static-test-{}", std::process::id()));
            std::fs::create_dir_all(root.join(".well-known")).unwrap();
            std::fs::write(
                root.join("index.html"),
                b"<!doctype html><html><body>Mailler</body></html>",
            )
            .unwrap();
            std::fs::write(root.join("favicon.ico"), b"\x00\x00\x01\x00").unwrap();
            std::fs::write(root.join(".well-known/PRIVACY_POLICY.md"), b"# Privacy\n").unwrap();
            root.canonicalize().unwrap()
        })
        .clone()
    }

    fn index_bytes() -> Vec<u8> {
        std::fs::read(web_root().join("index.html")).unwrap()
    }

    fn app() -> Router {
        with_root(Router::new(), web_root())
    }

    #[tokio::test]
    async fn serves_index_assets_and_spa_routes_with_legacy_cache_headers() {
        let index = index_bytes();
        for path in [
            "/",
            "/OAuthApps",
            "/smart-home",
            "/admin/users",
            "/products/finance",
            "/news/admin",
        ] {
            let response = app()
                .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            assert_eq!(
                response.headers()["content-type"],
                "text/html; charset=utf-8"
            );
            if path == "/" {
                assert_eq!(response.headers()["cache-control"], "no-cache, no-store");
            } else {
                assert!(!response.headers().contains_key("cache-control"));
            }
            assert_eq!(
                to_bytes(response.into_body(), usize::MAX)
                    .await
                    .unwrap()
                    .as_ref(),
                index.as_slice()
            );
        }
        let response = app()
            .oneshot(
                Request::builder()
                    .uri("/favicon.ico")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.headers()["content-type"], "image/x-icon");
    }

    #[tokio::test]
    async fn static_policy_matches_webapp_for_markdown_head_and_missing_files() {
        let response = app()
            .oneshot(
                Request::builder()
                    .uri("/.well-known/PRIVACY_POLICY.md")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["content-type"], "text/markdown");
        let response = app()
            .oneshot(
                Request::builder()
                    .method(Method::HEAD)
                    .uri("/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.headers().contains_key("content-length"));
        assert!(
            to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap()
                .is_empty()
        );
        for path in [
            "/.well-known/unknown",
            "/assets/not-present.js",
            "/api/unknown",
        ] {
            let response = app()
                .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        }
        // Hyper normalizes encoded dot segments in a Uri built through its
        // request builder. Verify the normalized route still serves only the
        // SPA shell and cannot disclose the neighboring WebApp Dockerfile.
        let response = app()
            .oneshot(
                Request::builder()
                    .uri("/%2e%2e/Dockerfile")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap()
                .as_ref(),
            index_bytes().as_slice()
        );
    }

    #[test]
    fn mailler_backend_aliases_preserve_route_suffixes() {
        assert_eq!(
            mailler_backend_alias("/mailler/api/accounts/7"),
            Some("/api/accounts/7".to_owned())
        );
        assert_eq!(
            mailler_backend_alias("/mailler/auth/callback"),
            Some("/auth/callback".to_owned())
        );
        assert_eq!(
            mailler_backend_alias("/mailler/oauth2/authorize"),
            Some("/oauth2/authorize".to_owned())
        );
        assert_eq!(
            mailler_backend_alias("/webmail/oauth2/authorize"),
            Some("/oauth2/authorize".to_owned())
        );
        assert_eq!(mailler_backend_alias("/mailler/apiary"), None);
    }

    #[test]
    fn mailler_static_aliases_are_scoped_and_asset_aliases_require_mailer_referer() {
        let mut headers = axum::http::HeaderMap::new();
        assert_eq!(
            mailer_static_path("/mailler/assets/app.js", &headers),
            Some("/assets/app.js".to_owned())
        );
        assert_eq!(
            mailer_static_path("/webmail/inbox/42", &headers),
            Some("/inbox/42".to_owned())
        );
        assert_eq!(mailer_static_path("/assets/app.js", &headers), None);
        headers.insert(
            header::REFERER,
            "https://passi.cloud/mailler/inbox".parse().unwrap(),
        );
        assert_eq!(
            mailer_static_path("/assets/app.js", &headers),
            Some("/assets/app.js".to_owned())
        );
        assert!(mailer_reserved("/api/accounts"));
        assert!(mailer_reserved("/auth/login"));
        assert!(mailer_reserved("/oauth2/authorize"));
        assert!(!mailer_reserved("/inbox/42"));
    }
}
