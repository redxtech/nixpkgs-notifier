use axum::Router;
use axum::body::Body;
use axum::http::{HeaderValue, header};
use axum::response::Response;
use axum::routing::get;

const INDEX_HTML: &str = include_str!("../web/index.html");
const STYLES_CSS: &str = include_str!("../web/styles.css");
const APP_JS: &str = include_str!("../web/app.js");
const ICON_SVG: &str = include_str!("../assets/icon.svg");

const CONTENT_TYPE_HTML: &str = "text/html; charset=utf-8";
const CONTENT_TYPE_CSS: &str = "text/css; charset=utf-8";
const CONTENT_TYPE_JS: &str = "text/javascript; charset=utf-8";
const CONTENT_TYPE_SVG: &str = "image/svg+xml";
const CACHE_CONTROL_NO_CACHE: &str = "no-cache";

pub fn build_web_router() -> Router {
    Router::new()
        .route("/", get(serve_index))
        .route("/favicon.svg", get(serve_icon))
        .route("/assets/icon.svg", get(serve_icon))
        .route("/assets/styles.css", get(serve_styles))
        .route("/assets/app.js", get(serve_app_js))
}

async fn serve_index() -> Response {
    embedded_asset_response(CONTENT_TYPE_HTML, INDEX_HTML)
}

async fn serve_styles() -> Response {
    embedded_asset_response(CONTENT_TYPE_CSS, STYLES_CSS)
}

async fn serve_app_js() -> Response {
    embedded_asset_response(CONTENT_TYPE_JS, APP_JS)
}

async fn serve_icon() -> Response {
    embedded_asset_response(CONTENT_TYPE_SVG, ICON_SVG)
}

fn embedded_asset_response(content_type: &'static str, body: &'static str) -> Response {
    let mut response = Response::new(Body::from(body));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(CACHE_CONTROL_NO_CACHE),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{Method, Request, StatusCode};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    async fn get_route(router: &Router, uri: &str) -> (StatusCode, axum::http::HeaderMap, String) {
        let request = Request::builder()
            .method(Method::GET)
            .uri(uri)
            .body(Body::empty())
            .unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        (status, headers, text)
    }

    fn assert_single_header(
        headers: &axum::http::HeaderMap,
        name: axum::http::HeaderName,
        expected: &str,
    ) {
        let values: Vec<&str> = headers
            .get_all(&name)
            .iter()
            .map(|v| v.to_str().unwrap())
            .collect();
        assert_eq!(
            values,
            vec![expected],
            "unexpected header values for {name}"
        );
    }

    #[tokio::test]
    async fn serves_root_dashboard_html_with_headers() {
        let router = build_web_router();
        let (status, headers, body) = get_route(&router, "/").await;

        assert_eq!(status, StatusCode::OK);
        assert_single_header(&headers, header::CONTENT_TYPE, "text/html; charset=utf-8");
        assert_single_header(&headers, header::CACHE_CONTROL, "no-cache");
        assert_eq!(body, INDEX_HTML);
        assert!(body.contains("<!DOCTYPE html>"));
        assert!(body.contains("nixpkgs-notifier"));
        assert!(body.contains("/assets/styles.css"));
        assert!(body.contains("/assets/app.js"));
        assert!(body.contains("/assets/icon.svg"));
    }

    #[tokio::test]
    async fn serves_favicon_and_icon_svg_with_headers() {
        let router = build_web_router();

        for path in ["/favicon.svg", "/assets/icon.svg"] {
            let (status, headers, body) = get_route(&router, path).await;

            assert_eq!(status, StatusCode::OK, "expected 200 for {path}");
            assert_single_header(&headers, header::CONTENT_TYPE, "image/svg+xml");
            assert_single_header(&headers, header::CACHE_CONTROL, "no-cache");
            assert_eq!(body, ICON_SVG);
            assert!(body.contains("<svg"));
            assert!(body.contains("#0d9488"));
        }
    }

    #[tokio::test]
    async fn serves_embedded_stylesheet_with_headers() {
        let router = build_web_router();
        let (status, headers, body) = get_route(&router, "/assets/styles.css").await;

        assert_eq!(status, StatusCode::OK);
        assert_single_header(&headers, header::CONTENT_TYPE, "text/css; charset=utf-8");
        assert_single_header(&headers, header::CACHE_CONTROL, "no-cache");
        assert_eq!(body, STYLES_CSS);
        assert!(body.contains("--teal-500: #0d9488"));
        assert!(body.contains("--nixos-blue: #5277c3"));
        assert!(body.contains("prefers-color-scheme: light"));
    }

    #[tokio::test]
    async fn serves_embedded_javascript_with_headers() {
        let router = build_web_router();
        let (status, headers, body) = get_route(&router, "/assets/app.js").await;

        assert_eq!(status, StatusCode::OK);
        assert_single_header(
            &headers,
            header::CONTENT_TYPE,
            "text/javascript; charset=utf-8",
        );
        assert_single_header(&headers, header::CACHE_CONTROL, "no-cache");
        assert_eq!(body, APP_JS);
        assert!(body.contains("/api/v1/health"));
        assert!(body.contains("/api/v1/items"));
        assert!(body.contains("/api/v1/events"));
        assert!(body.contains("/api/v1/poll"));
        assert!(!body.contains(".innerHTML"));
    }

    #[tokio::test]
    async fn returns_not_found_for_unknown_asset_route() {
        let router = build_web_router();
        let (status, _, _) = get_route(&router, "/assets/nonexistent.js").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}
