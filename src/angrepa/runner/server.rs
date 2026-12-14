use angrepa::config;
use axum::{http::StatusCode, routing::get, Json, Router};
use diesel::r2d2::{ConnectionManager, Pool, PooledConnection};
use diesel::PgConnection;
use serde_json::{json, Value};
use std::sync::Arc;
use tower_http::cors::{Any, CorsLayer};
use tracing::{info, warn};

use angrepa::get_connection_pool;

mod exploit;
mod info;
mod logs;
mod templates;

pub struct AppState {
    db: Pool<ConnectionManager<PgConnection>>,
    config: config::Root,
}

impl AppState {
    /// Gets a DB connection, or a ready-made 503 response if none is available
    fn conn(
        &self,
    ) -> Result<PooledConnection<ConnectionManager<PgConnection>>, (StatusCode, Json<Value>)> {
        self.db.get().map_err(|e| {
            warn!("Failed to get a DB connection: {e}");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                json!({ "status": "error", "message": format!("Database unavailable: {e}") })
                    .into(),
            )
        })
    }
}

pub async fn run(addr: std::net::SocketAddr, config: config::Root, db_url: &str) {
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
        .layer(
            CorsLayer::new()
                .allow_methods(Any)
                .allow_origin(Any)
                .allow_private_network(true)
                .allow_headers(Any),
        );

    info!("Webserver started on {addr}");
    axum::Server::bind(&addr)
        .serve(app.into_make_service())
        .await
        .unwrap();
}
