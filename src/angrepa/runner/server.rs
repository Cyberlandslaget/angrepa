use angrepa::config;
use axum::{http::StatusCode, routing::get, Router};
use diesel::r2d2::ConnectionManager;
use diesel::r2d2::Pool;
use diesel::PgConnection;
use std::sync::Arc;
use tower_http::cors::{Any, CorsLayer};
use tracing::info;

use angrepa::get_connection_pool;

mod exploit;
mod info;
mod logs;
mod templates;

pub struct AppState {
    db: Pool<ConnectionManager<PgConnection>>,
    config: config::Root,
}

pub async fn run(addr: std::net::SocketAddr, config: config::Root, db_url: &str) {
    // fail at startup on a bad origin rather than serving with the wrong policy
    let cors = cors_layer(config.runner.cors_origins.as_deref()).unwrap();

    let app_state = Arc::new(AppState {
        db: get_connection_pool(db_url).unwrap(),
        config,
    });

    let app = Router::new()
        .route("/ping", get(|| async { (StatusCode::OK, "pong") }))
        .nest("/templates", templates::router())
        .nest("/exploit", exploit::router(Arc::clone(&app_state)))
        .nest("/logs", logs::router(Arc::clone(&app_state)))
        .nest("/info", info::router(app_state))
        .layer(cors);

    info!("Webserver started on {addr}");
    axum::Server::bind(&addr)
        .serve(app.into_make_service())
        .await
        .unwrap();
}

/// Builds the CORS policy: only the configured origins, or any if unset
fn cors_layer(origins: Option<&[String]>) -> Result<CorsLayer, color_eyre::Report> {
    let allow_origin = match origins {
        Some(origins) => tower_http::cors::AllowOrigin::list(
            origins
                .iter()
                .map(|origin| {
                    origin.parse().map_err(|_| {
                        color_eyre::eyre::eyre!("invalid CORS origin in config: {origin:?}")
                    })
                })
                .collect::<Result<Vec<axum::http::HeaderValue>, _>>()?,
        ),
        None => {
            tracing::warn!("runner.cors_origins is not set, so any website can call the API");
            tower_http::cors::AllowOrigin::any()
        }
    };

    Ok(CorsLayer::new()
        .allow_methods(Any)
        .allow_origin(allow_origin)
        .allow_private_network(true)
        .allow_headers(Any))
}

#[cfg(test)]
mod tests {
    use super::cors_layer;

    #[test]
    fn accepts_valid_origins() {
        let origins = vec!["http://localhost:5173".to_string()];
        assert!(cors_layer(Some(&origins)).is_ok());
        assert!(cors_layer(None).is_ok());
    }

    #[test]
    fn rejects_invalid_origin() {
        let origins = vec!["http://bad\norigin".to_string()];
        assert!(cors_layer(Some(&origins)).is_err());
    }

    #[tokio::test]
    async fn only_configured_origins_are_allowed() {
        use axum::{routing::get, Router};

        let origins = vec!["http://good.example".to_string()];
        let app = Router::new()
            .route("/ping", get(|| async { "pong" }))
            .layer(cors_layer(Some(&origins)).unwrap());

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(
            axum::Server::from_tcp(listener)
                .unwrap()
                .serve(app.into_make_service()),
        );

        let allowed_origin = |origin: &'static str| async move {
            reqwest::Client::new()
                .get(format!("http://{addr}/ping"))
                .header("Origin", origin)
                .send()
                .await
                .unwrap()
                .headers()
                .get("access-control-allow-origin")
                .map(|v| v.to_str().unwrap().to_owned())
        };

        assert_eq!(
            allowed_origin("http://good.example").await.as_deref(),
            Some("http://good.example")
        );
        assert_eq!(allowed_origin("http://evil.example").await, None);

        server.abort();
    }
}
