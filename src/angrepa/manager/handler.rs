use angrepa::{db::Db, db_connect, get_connection_pool};
use diesel::{
    r2d2::{ConnectionManager, PooledConnection},
    PgConnection,
};
use std::collections::HashSet;
use tokio::spawn;
use tracing::{info, trace, warn};

use super::submitter::{FlagStatus, Submitter};

/// Submits flags
///
/// The flags must already be marked as submitted. If submission fails they
/// are put back in the queue so the next round retries them.
async fn submit(
    submitter: impl Submitter + Send + Sync + Clone + 'static,
    flag_strings: Vec<String>,
    mut conn: PooledConnection<ConnectionManager<PgConnection>>,
) {
    let mut db = Db::new(&mut conn);

    let results = match submitter.submit(flag_strings.clone()).await {
        Ok(results) => results,
        Err(e) => {
            warn!(
                "Failed to submit {} flags, will retry: {e}",
                flag_strings.len()
            );
            if let Err(e) = db.set_flags_unsubmitted(&flag_strings) {
                warn!("Failed to requeue flags: {e}");
            }
            return;
        }
    };

    let accepted = results
        .iter()
        .filter(|(_, status)| matches!(status, FlagStatus::Ok));

    if !results.is_empty() {
        info!(
            "Got {} results, {} accepted.",
            results.len(),
            accepted.count()
        );
    }

    for (flag_str, status) in results {
        if let Err(e) = db.update_flag_status(&flag_str, &status.to_string()) {
            warn!("Failed to update status of flag '{flag_str}': {e}");
        }
    }
}

pub async fn run(submitter: impl Submitter + Send + Sync + Clone + 'static, db_url: &str) {
    let mut conn = db_connect(db_url).unwrap();
    let mut db = Db::new(&mut conn);

    // submit every 3s
    let mut send_signal = tokio::time::interval(std::time::Duration::from_secs(3));
    send_signal.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let db_pool = get_connection_pool(db_url).unwrap();

    loop {
        send_signal.tick().await;

        let flags = match db.get_unsubmitted_flags() {
            Ok(flags) => flags,
            Err(e) => {
                warn!("Failed to fetch unsubmitted flags: {e}");
                continue;
            }
        };

        // preemptively mark them as submitted. the same flag text can occur
        // in several rows (e.g. two exploits hitting the same target), but
        // statuses are updated by text, so each text only needs sending once
        let mut seen: HashSet<String> = HashSet::new();
        let mut flag_strings: Vec<String> = Vec::new();

        for flag in flags {
            if let Err(e) = db.set_flag_submitted(flag.id) {
                warn!("Failed to mark flag {} as submitted: {e}", flag.id);
                continue;
            }

            if seen.insert(flag.text.clone()) {
                flag_strings.push(flag.text);
            }
        }

        let chunks = flag_strings.chunks(150);
        trace!("chunk len {}", chunks.len());
        for flags in chunks {
            let conn = match db_pool.get() {
                Ok(conn) => conn,
                Err(e) => {
                    warn!("Failed to get DB connection, requeueing flags: {e}");
                    if let Err(e) = db.set_flags_unsubmitted(flags) {
                        warn!("Failed to requeue flags: {e}");
                    }
                    continue;
                }
            };
            spawn(submit(submitter.clone(), flags.to_vec(), conn));
        }
    }
}
