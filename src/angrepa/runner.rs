use std::collections::HashSet;

use bollard::Docker;
use chrono::NaiveDateTime;
use diesel::{
    r2d2::{ConnectionManager, Pool},
    PgConnection,
};
use regex::Regex;

use color_eyre::Report;
use futures::{future::join_all, StreamExt};
use tokio::{spawn, time::timeout};
use tracing::{info, warn};

use angrepa::{
    config::{self},
    db::Db,
    get_connection_pool,
    models::{ExecutionInserter, FlagInserter},
};

mod exploit;
use exploit::{docker::InitalizedExploit, Exploit};

use self::exploit::RunLog;

mod server;
mod ws_server;

pub struct Runner {}

impl Runner {
    async fn tick(
        config: config::Root,
        flag_regex: Regex,
        db_pool: Pool<ConnectionManager<PgConnection>>,
        earliest_valid_time: NaiveDateTime,
    ) {
        let mut conn = match db_pool.get() {
            Ok(conn) => conn,
            Err(err) => {
                warn!("Skipping tick, no DB connection: {err}");
                return;
            }
        };
        let mut db = Db::new(&mut conn);

        let docker = match Docker::connect_with_local_defaults() {
            Ok(docker) => docker,
            Err(err) => {
                warn!("Skipping tick, cannot connect to docker: {err}");
                return;
            }
        };

        let targets = match db.get_exploitable_targets_updating(earliest_valid_time) {
            Ok(targets) => targets,
            Err(err) => {
                warn!("Failed to get exploitable targets: {:?}", err);
                return;
            }
        };

        for (targets, exploit) in targets {
            let docker = docker.clone();

            // one broken exploit must not stop the others from running
            let mut instance =
                match InitalizedExploit::from_model(docker, exploit.clone(), Db::new(&mut conn))
                    .await
                {
                    Ok(instance) => instance,
                    Err(err) => {
                        warn!(
                            "Failed to initialize exploit {} ('{}'): {:?}",
                            exploit.id, exploit.name, err
                        );
                        continue;
                    }
                };

            let blacklist: HashSet<_> = exploit.blacklist.iter().flatten().cloned().collect();

            for target in targets {
                if blacklist.contains(&target.team) {
                    continue;
                }

                let flag_regex = flag_regex.clone();

                let run = instance
                    .run(&config.common, target.team, target.flag_id)
                    .await;

                let (exec_future, rx) = match run {
                    Ok(run) => run,
                    Err(err) => {
                        warn!("Failed to run exploit: {:?}", err);
                        continue;
                    }
                };

                let db_pool = db_pool.clone();

                tokio::spawn(async move {
                    let started_at = chrono::Utc::now().naive_utc();

                    // a long ass time, should never happen that it doesnt quit before this due to other timeout mesaures, but we should be notified if it doesnt
                    let exec = timeout(tokio::time::Duration::from_secs(600), exec_future).await;
                    let mut logs: String = rx.stream().collect().await;

                    let exec = match exec {
                        Ok(Ok(exec)) => exec,
                        Ok(Err(err)) => {
                            warn!("Exploit execution failed: {:?}", err);
                            logs += &format!("angrepa: execution failed: {err}");
                            RunLog { exit_code: 1 }
                        }
                        Err(_) => {
                            warn!("Execution didn't stop after 10 minutes. Quite bad!");
                            logs += "angrepa: listener killed due to timeout. this is bad!";
                            RunLog { exit_code: 0 }
                        }
                    };

                    let finished_at = chrono::Utc::now().naive_utc();

                    let execution = ExecutionInserter {
                        exploit_id: exploit.id,
                        output: logs.replace('\x00', ""), // fix this ugly shit
                        exit_code: exec.exit_code as i32,
                        started_at,
                        finished_at,
                        target_id: target.id,
                    };

                    if let Err(err) = record_execution(&db_pool, &flag_regex, execution, &logs) {
                        warn!(
                            "Failed to record execution of exploit {}: {:?}",
                            exploit.id, err
                        );
                    }
                });
            }
        }
    }

    async fn run(config: &config::Root) {
        let mut tick_interval = config
            .common
            // make sure the tick has started
            .get_tick_interval(tokio::time::Duration::from_secs(1))
            .await
            .unwrap();

        let flag_regex = Regex::new(&config.common.format).unwrap();

        // one pool for the runner's lifetime, rather than a new one per tick
        let db_pool = match get_connection_pool(&config.database.url()) {
            Ok(pool) => pool,
            Err(err) => {
                tracing::error!("Runner cannot create a DB pool, not running exploits: {err}");
                return;
            }
        };

        loop {
            tick_interval.tick().await;

            let flag_regex = flag_regex.clone();
            let db_pool = db_pool.clone();

            // mid inbetween so that if we start ex. 0.01s earlier than last tick, we dont take too many
            // -0.5 because of the afformentioned in-betweening
            let flag_validity_period =
                (config.common.flag_validity as f32 - 0.5) * (config.common.tick as f32);
            let flag_validity_period = std::time::Duration::from_secs_f32(flag_validity_period);

            let earliest_valid_time = chrono::Utc::now().naive_utc()
                - chrono::Duration::from_std(flag_validity_period).unwrap();

            let config = config.clone();

            spawn(
                async move { Runner::tick(config, flag_regex, db_pool, earliest_valid_time).await },
            );
        }
    }
}

/// Stores an execution and the unique flags found in its output
fn record_execution(
    db_pool: &Pool<ConnectionManager<PgConnection>>,
    flag_regex: &Regex,
    execution: ExecutionInserter,
    logs: &str,
) -> Result<(), Report> {
    let mut conn = db_pool.get()?;
    let mut db = Db::new(&mut conn);

    let exploit_id = execution.exploit_id;
    let execution = db.add_execution(&execution)?;

    // only unique flags
    let flags: HashSet<String> = flag_regex
        .captures_iter(logs)
        .map(|cap| cap[0].to_string())
        .collect();

    for flag in flags {
        // keep going so one bad insert doesn't lose the remaining flags
        if let Err(err) = db.add_flag(&FlagInserter {
            text: flag.clone(),
            status: "".to_string(),
            submitted: false,
            timestamp: chrono::Utc::now().naive_utc(),
            execution_id: execution.id,
            exploit_id,
        }) {
            warn!("Failed to store flag '{flag}': {:?}", err);
        }
    }

    Ok(())
}

pub async fn main(config: config::Root) -> Result<(), Report> {
    let common = &config.common;

    // time until start
    common.sleep_until_start().await;
    assert!(chrono::Utc::now() >= common.start);

    let time_since_start = chrono::Utc::now() - common.start;
    info!("CTF started {:?} ago", time_since_start);

    let server_addr = config.runner.http_server.parse()?;
    let db_url = config.database.url();
    let config2 = config.clone();
    let server_handle = spawn(async move { server::run(server_addr, config2, &db_url).await });

    let ws_addr = config.runner.ws_server.parse()?;
    let config2 = config.clone();
    let ws_handle = spawn(async move { ws_server::run(config2, ws_addr).await });

    let runner_handle = spawn(async move { Runner::run(&config).await });

    join_all(vec![runner_handle, server_handle, ws_handle]).await;

    Ok(())
}
