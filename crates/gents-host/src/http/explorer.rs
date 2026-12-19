use axum::extract::Path;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::Router;

use crate::http::gzip_requests::{accepts_gzip, inflate_bytes};

include!(concat!(env!("OUT_DIR"), "/explorer_dist.rs"));

pub fn explorer_router() -> Router {
    Router::new()
        .route(
            "/explorer",
            get(|| async { Redirect::permanent("/explorer/") }),
        )
        .route(
            "/explorer/",
            get(|headers: HeaderMap| async move { serve_file("index.html", &headers).await }),
        )
        .route(
            "/explorer/{*path}",
            get(|Path(path): Path<String>, headers: HeaderMap| async move {
                serve_file(&path, &headers).await
            }),
        )
}

fn lookup_file(path: &str) -> Option<&'static [u8]> {
    EXPLORER_FILES
        .binary_search_by_key(&path, |(name, _)| *name)
        .ok()
        .map(|index| EXPLORER_FILES[index].1)
}

async fn serve_file(path: &str, headers: &HeaderMap) -> Response {
    let Some(gzipped) = lookup_file(path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let content_type = match path.rsplit('.').next().unwrap_or_default() {
        "html" => "text/html; charset=utf-8",
        "js" => "text/javascript",
        "css" => "text/css",
        "svg" => "image/svg+xml",
        "json" | "map" => "application/json",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    };
    let cache_control = if path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    if accepts_gzip(headers) {
        return (
            [
                (header::CONTENT_TYPE, HeaderValue::from_static(content_type)),
                (
                    header::CACHE_CONTROL,
                    HeaderValue::from_static(cache_control),
                ),
                (header::CONTENT_ENCODING, HeaderValue::from_static("gzip")),
                (header::VARY, HeaderValue::from_static("Accept-Encoding")),
            ],
            gzipped,
        )
            .into_response();
    }
    let Ok(decoded) = nuclei::task::spawn_blocking(move || inflate_bytes(gzipped)).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    (
        [
            (header::CONTENT_TYPE, HeaderValue::from_static(content_type)),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static(cache_control),
            ),
            (header::VARY, HeaderValue::from_static("Accept-Encoding")),
        ],
        decoded,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddr;

    async fn spawn(router: Router) -> anyhow::Result<(SocketAddr, nuclei::Task<()>)> {
        let (addr, server) = gents_store::test_support::spawn_test_router(router).await;
        Ok((addr, server))
    }

    fn client() -> net::http::Client {
        gents_protocol::graphql::http_client_builder()
            .unwrap()
            .no_proxy()
            .no_redirect()
            .build()
            .expect("building test client")
    }

    #[nuclei::test]
    async fn explorer_without_trailing_slash_redirects() -> anyhow::Result<()> {
        let (addr, _server) = spawn(explorer_router()).await?;
        let response = client()
            .get(format!("http://{addr}/explorer"))
            .send()
            .await?;
        assert_eq!(response.status(), net::http::StatusCode::PERMANENT_REDIRECT);
        assert_eq!(
            response
                .headers()
                .get(net::http::header::LOCATION)
                .and_then(|value| value.to_str().ok()),
            Some("/explorer/")
        );
        Ok(())
    }

    #[nuclei::test]
    async fn explorer_index_serves_html() -> anyhow::Result<()> {
        let (addr, _server) = spawn(explorer_router()).await?;
        let response = client()
            .get(format!("http://{addr}/explorer/"))
            .send()
            .await?;
        assert_eq!(response.status(), net::http::StatusCode::OK);
        let content_type = response
            .headers()
            .get(net::http::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert!(
            content_type.starts_with("text/html"),
            "unexpected content type {content_type}"
        );
        let body = response.text().await?;
        assert!(
            body.contains("id=\"root\""),
            "not the explorer shell: {body}"
        );
        Ok(())
    }

    #[nuclei::test]
    async fn explorer_serves_hashed_assets_with_types_and_caching() -> anyhow::Result<()> {
        let assets: Vec<&str> = super::EXPLORER_FILES
            .iter()
            .map(|(path, _)| *path)
            .filter(|path| path.starts_with("assets/"))
            .collect();
        assert!(!assets.is_empty(), "vendored dist has an assets directory");
        let (addr, _server) = spawn(explorer_router()).await?;
        let http = client();
        for path in assets {
            let response = http
                .get(format!("http://{addr}/explorer/{path}"))
                .send()
                .await?;
            assert_eq!(response.status(), net::http::StatusCode::OK, "asset {path}");
            let content_type = response
                .headers()
                .get(net::http::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_string();
            let expected = match path.rsplit('.').next().unwrap_or_default() {
                "js" => "text/javascript",
                "css" => "text/css",
                extension => panic!("asset {path} has unmapped extension {extension}"),
            };
            assert_eq!(content_type, expected, "asset {path}");
            let cache_control = response
                .headers()
                .get(net::http::header::CACHE_CONTROL)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_string();
            assert!(
                cache_control.contains("immutable"),
                "hashed asset {path} should be cacheable, got {cache_control:?}"
            );
            assert_eq!(
                response
                    .headers()
                    .get(net::http::header::VARY)
                    .and_then(|value| value.to_str().ok()),
                Some("Accept-Encoding"),
                "asset {path}"
            );
        }
        Ok(())
    }

    #[nuclei::test]
    async fn explorer_serves_gzip_when_accepted_and_plain_otherwise() -> anyhow::Result<()> {
        let dist_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../third_party/defradb-explorer/dist");
        let expected_index = std::fs::read(dist_root.join("index.html"))?;

        let (addr, _server) = spawn(explorer_router()).await?;
        let http = client();

        let gzip_response = http
            .get(format!("http://{addr}/explorer/"))
            .header(net::http::header::ACCEPT_ENCODING, "gzip, deflate")
            .send()
            .await?;
        assert_eq!(gzip_response.status(), net::http::StatusCode::OK);
        assert_eq!(
            gzip_response
                .headers()
                .get(net::http::header::CONTENT_ENCODING)
                .and_then(|value| value.to_str().ok()),
            Some("gzip")
        );
        assert_eq!(
            gzip_response
                .headers()
                .get(net::http::header::VARY)
                .and_then(|value| value.to_str().ok()),
            Some("Accept-Encoding")
        );
        assert_eq!(
            gzip_response
                .headers()
                .get(net::http::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
            Some("text/html; charset=utf-8")
        );
        let compressed_bytes = gzip_response.bytes().await?;
        let decompressed = inflate_bytes(&compressed_bytes).unwrap();
        assert_eq!(decompressed, expected_index);

        let plain_response = http
            .get(format!("http://{addr}/explorer/"))
            .header(
                net::http::header::ACCEPT_ENCODING,
                "identity;q=1, gzip;q=0.1",
            )
            .send()
            .await?;
        assert_eq!(plain_response.status(), net::http::StatusCode::OK);
        assert!(plain_response
            .headers()
            .get(net::http::header::CONTENT_ENCODING)
            .is_none());
        assert_eq!(
            plain_response
                .headers()
                .get(net::http::header::VARY)
                .and_then(|value| value.to_str().ok()),
            Some("Accept-Encoding")
        );
        assert_eq!(
            plain_response
                .headers()
                .get(net::http::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
            Some("text/html; charset=utf-8")
        );
        let plain_bytes = plain_response.bytes().await?;
        assert_eq!(plain_bytes.as_ref(), expected_index.as_slice());

        let no_header_response = http.get(format!("http://{addr}/explorer/")).send().await?;
        assert_eq!(no_header_response.status(), net::http::StatusCode::OK);
        assert!(no_header_response
            .headers()
            .get(net::http::header::CONTENT_ENCODING)
            .is_none());
        assert_eq!(
            no_header_response
                .headers()
                .get(net::http::header::VARY)
                .and_then(|value| value.to_str().ok()),
            Some("Accept-Encoding")
        );
        let no_header_bytes = no_header_response.bytes().await?;
        assert_eq!(no_header_bytes.as_ref(), expected_index.as_slice());
        Ok(())
    }

    #[nuclei::test(threads = 0)]
    async fn explorer_plain_decompression_leaves_runtime_thread_free() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let js_asset = super::EXPLORER_FILES
            .iter()
            .map(|(path, _)| *path)
            .find(|path| path.ends_with(".js"))
            .expect("vendored dist has a js bundle");
        let free = AtomicBool::new(false);
        let headers = HeaderMap::new();
        let ((response, free_while_inflating), ()) = nuclei::join!(
            biased;
            async { (serve_file(js_asset, &headers).await, free.load(Ordering::SeqCst)) },
            async { free.store(true, Ordering::SeqCst) },
        );
        assert!(
            free_while_inflating,
            "inflating explorer bundle held the runtime thread"
        );
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[nuclei::test]
    async fn explorer_serves_public_svg() -> anyhow::Result<()> {
        let (addr, _server) = spawn(explorer_router()).await?;
        let response = client()
            .get(format!("http://{addr}/explorer/defradb-logo-white.svg"))
            .send()
            .await?;
        assert_eq!(response.status(), net::http::StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get(net::http::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
            Some("image/svg+xml")
        );
        Ok(())
    }

    #[nuclei::test]
    async fn explorer_unknown_path_is_not_found() -> anyhow::Result<()> {
        let (addr, _server) = spawn(explorer_router()).await?;
        let response = client()
            .get(format!("http://{addr}/explorer/no-such-file.js"))
            .send()
            .await?;
        assert_eq!(response.status(), net::http::StatusCode::NOT_FOUND);
        Ok(())
    }
}
