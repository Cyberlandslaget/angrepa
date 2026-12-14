use angrepa::data_types::{ExecutionData, ExploitData, FlagData};
use angrepa::{config, db::Db, get_connection_pool};
use bus::Bus;
use color_eyre::{eyre::eyre, Report};
use serde::{Deserialize, Serialize};
use serde_json::{from_str, json};
use sqlx::postgres::{PgListener, PgPoolOptions};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use tracing::{error, info, warn};
use tungstenite::{accept, Message};

/// Accepts websocket clients and forwards every bus message to them.
///
/// This uses blocking std networking, so it must run on its own OS thread
/// rather than on a tokio worker.
fn wslistener(addr: std::net::SocketAddr, bus: Arc<Mutex<Bus<String>>>) {
    let server = match TcpListener::bind(addr) {
        Ok(server) => server,
        Err(e) => {
            error!("Failed to bind WS server on {addr:?}: {e}");
            return;
        }
    };
    info!("WS server started on {:?}", addr);

    for stream in server.incoming() {
        let stream = match stream {
            Ok(stream) => stream,
            Err(e) => {
                warn!("Failed to accept WS connection: {e}");
                continue;
            }
        };

        let mut rx = bus.lock().unwrap().add_rx();

        std::thread::spawn(move || {
            let mut websocket = match accept(stream) {
                Ok(websocket) => websocket,
                Err(e) => {
                    warn!("WS handshake failed: {e}");
                    return;
                }
            };

            // stop when the bus is gone or the client disconnects
            while let Ok(msg) = rx.recv() {
                if websocket.send(Message::Text(msg)).is_err() {
                    break;
                }
            }
        });
    }
}

#[derive(Serialize, Deserialize)]
struct DbTrigger {
    table: String,
    id: i32,
}

/// Looks up the row a notification refers to and serializes it for clients.
///
/// Returns `Ok(None)` for tables we don't forward.
fn render_trigger(db: &mut Db, trigger: &DbTrigger) -> Result<Option<String>, Report> {
    let data = match trigger.table.as_str() {
        "exploit" => json!(ExploitData::from_model(db.exploit(trigger.id)?)),
        "flag" => {
            let (flag, _exec, target) = db
                .flags_by_id_extended(vec![trigger.id])?
                .into_iter()
                .next()
                .ok_or_else(|| eyre!("flag {} not found", trigger.id))?;
            json!(FlagData::from_models(flag, target))
        }
        "execution" => {
            let (exec, target, _flags) = db
                .executions_by_id_extended(vec![trigger.id])?
                .into_iter()
                .next()
                .ok_or_else(|| eyre!("execution {} not found", trigger.id))?;
            json!(ExecutionData::from_models(exec, target))
        }
        _ => return Ok(None),
    };

    Ok(Some(
        json!({"table": trigger.table, "data": data}).to_string(),
    ))
}

pub async fn run(config: config::Root, addr: std::net::SocketAddr) {
    let bus = Arc::new(Mutex::new(Bus::<String>::new(100)));
    let bus_copy = bus.clone();

    std::thread::spawn(move || wslistener(addr, bus_copy));

    tokio::spawn(async move {
        let sqlxpool = PgPoolOptions::new()
            .max_connections(5)
            .connect(&config.database.url())
            .await
            .unwrap();

        let mut listener = PgListener::connect_with(&sqlxpool).await.unwrap();
        listener.listen("db_notifications").await.unwrap();

        info!("Spawned DB listener");

        let db_pool = get_connection_pool(&config.database.url()).unwrap();
        let mut conn = db_pool.get().unwrap();
        let mut db = Db::new(&mut conn);

        loop {
            let notification = match listener.recv().await {
                Ok(notification) => notification,
                Err(e) => {
                    error!("DB listener error: {e}");
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                    continue;
                }
            };

            let trigger = match from_str::<DbTrigger>(notification.payload()) {
                Ok(trigger) => trigger,
                Err(e) => {
                    error!(
                        "Failed to parse notification: {}. The payload was: '{:?}'",
                        e,
                        notification.payload()
                    );
                    continue;
                }
            };

            match render_trigger(&mut db, &trigger) {
                Ok(Some(msg)) => bus.lock().unwrap().broadcast(msg),
                Ok(None) => (),
                Err(e) => warn!(
                    "Failed to load {} {} for WS broadcast: {e}",
                    trigger.table, trigger.id
                ),
            }
        }
    });
}
