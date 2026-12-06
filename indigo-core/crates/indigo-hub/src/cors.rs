//! Exact browser origins for the local UI and explicitly configured LAN deployments.
use anyhow::{bail, Result};
use axum::http::HeaderValue;
use reqwest::Url;
use tower_http::cors::{Any, CorsLayer};

fn add_origin(origins: &mut Vec<HeaderValue>, value: &str) -> Result<()> {
    let url = Url::parse(value)?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        bail!("CORS origin must be an HTTP(S) origin, such as http://localhost:3100, without a path or credentials");
    }
    let value: HeaderValue = url.origin().ascii_serialization().parse()?;
    if !origins.contains(&value) {
        origins.push(value);
    }
    let loopback = url.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    if loopback {
        for host in ["localhost", "127.0.0.1", "[::1]"] {
            let alias = Url::parse(&format!(
                "{}://{}:{}",
                url.scheme(),
                host,
                url.port_or_known_default().unwrap()
            ))?;
            let header = alias.origin().ascii_serialization().parse()?;
            if !origins.contains(&header) {
                origins.push(header);
            }
        }
    }
    Ok(())
}

pub(crate) fn layer(additional: &[String]) -> Result<CorsLayer> {
    let mut origins = Vec::new();
    for port in [3000, 3100] {
        add_origin(&mut origins, &format!("http://localhost:{port}"))?;
    }
    for origin in additional {
        add_origin(&mut origins, origin)?;
    }
    Ok(CorsLayer::new()
        .allow_origin(origins)
        .allow_methods(Any)
        .allow_headers(Any)
        .allow_private_network(true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Body,
        http::{header, Method, Request, StatusCode},
        routing::get,
        Router,
    };
    use tower::ServiceExt;

    fn app(additional: &[String]) -> Router {
        Router::new()
            .route("/health", get(|| async { "ok" }))
            .route(
                "/nodes",
                axum::routing::post(|| async { (StatusCode::BAD_REQUEST, "Invalid model") }),
            )
            .layer(layer(additional).unwrap())
    }
    #[tokio::test]
    async fn both_ui_ports_and_loopback_names_are_readable() {
        for port in [3000, 3100] {
            for host in ["localhost", "127.0.0.1", "[::1]"] {
                let origin = format!("http://{host}:{port}");
                let response = app(&[])
                    .oneshot(
                        Request::builder()
                            .uri("/health")
                            .header(header::ORIGIN, &origin)
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::OK);
                assert_eq!(
                    response.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN],
                    origin
                );
            }
        }
    }
    #[tokio::test]
    async fn json_preflight_and_error_responses_include_the_ui_origin() {
        let origin = "http://localhost:3100";
        let preflight = app(&[])
            .oneshot(
                Request::builder()
                    .method(Method::OPTIONS)
                    .uri("/nodes")
                    .header(header::ORIGIN, origin)
                    .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
                    .header(header::ACCESS_CONTROL_REQUEST_HEADERS, "content-type")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(preflight.status().is_success());
        assert_eq!(
            preflight.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN],
            origin
        );
        assert_eq!(
            preflight.headers()[header::ACCESS_CONTROL_ALLOW_METHODS],
            "*"
        );
        assert_eq!(
            preflight.headers()[header::ACCESS_CONTROL_ALLOW_HEADERS],
            "*"
        );
        let error = app(&[])
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/nodes")
                    .header(header::ORIGIN, origin)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(error.status(), StatusCode::BAD_REQUEST);
        assert_eq!(error.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], origin);
    }
    #[tokio::test]
    async fn custom_loopback_aliases_normalize_and_lan_permissions_stay_exact() {
        let config = [
            "https://127.0.0.1:4100/".into(),
            "http://192.168.1.10:3100".into(),
        ];
        for origin in [
            "https://localhost:4100",
            "https://[::1]:4100",
            "http://192.168.1.10:3100",
        ] {
            let response = app(&config)
                .oneshot(
                    Request::builder()
                        .uri("/health")
                        .header(header::ORIGIN, origin)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                response.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN],
                origin
            );
        }
        for origin in [
            "http://192.168.1.10:3000",
            "http://192.168.1.20:3100",
            "http://localhost:4100",
            "http://localhost.evil.test:3100",
            "https://evil.test",
            "null",
        ] {
            let response = app(&config)
                .oneshot(
                    Request::builder()
                        .uri("/health")
                        .header(header::ORIGIN, origin)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert!(
                !response
                    .headers()
                    .contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN),
                "{origin}"
            );
        }
    }
    #[test]
    fn invalid_configuration_is_rejected_before_serving() {
        for origin in [
            "null",
            "file:///tmp",
            "*",
            "http://user:secret@localhost:3100",
            "http://localhost:3100/app",
            "http://localhost:3100?x=1",
            "http://localhost:3100/#x",
        ] {
            assert!(layer(&[origin.into()]).is_err(), "{origin}");
        }
    }
}
