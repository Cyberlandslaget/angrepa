use std::{
    str::FromStr,
    time::{Duration, Instant},
};

use super::{FlagStatus, SubmitError, Submitter};
use async_trait::async_trait;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
use tracing::{debug, warn};

/// Upper bound for a whole submission round trip, so a stalled gameserver
/// can't hang the submit task (the flags are requeued on error)
const SUBMIT_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug)]
pub struct FaustSubmitter {
    host: String,
}

impl FaustSubmitter {
    pub fn new(host: String) -> Self {
        Self { host }
    }
}

#[async_trait]
impl Submitter for FaustSubmitter {
    async fn submit(&self, flags: Vec<String>) -> Result<Vec<(String, FlagStatus)>, SubmitError> {
        match tokio::time::timeout(SUBMIT_TIMEOUT, self.submit_inner(flags)).await {
            Ok(result) => result,
            Err(_) => Err(SubmitError::NetworkError(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "faust submission timed out",
            ))),
        }
    }
}

impl FaustSubmitter {
    async fn submit_inner(
        &self,
        flags: Vec<String>,
    ) -> Result<Vec<(String, FlagStatus)>, SubmitError> {
        if flags.is_empty() {
            return Ok(Vec::new());
        }

        let inst = Instant::now();

        let socket = tokio::net::TcpStream::connect(&self.host).await?;

        // bufread over it
        let mut socket = tokio::io::BufStream::new(socket);

        debug!("Opened socket.");

        // read header
        let mut header: Vec<u8> = Vec::new();

        // https://ctf-gameserver.org/submission/
        while !header.ends_with(b"\n\n") {
            if socket.read_until(b'\n', &mut header).await? == 0 {
                return Err(SubmitError::NetworkError(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "connection closed while reading header",
                )));
            }
        }
        debug!("Header read.");

        // send all flags
        let all_flags = flags.join("\n") + "\n";
        socket.write_all(all_flags.as_bytes()).await?;
        socket.flush().await?;

        // read all data
        let response = {
            let mut total_text = String::new();

            loop {
                if total_text.trim().lines().count() == flags.len() {
                    debug!("Got all {} flags, so stopping.", flags.len());
                    break;
                }

                match socket.read_line(&mut total_text).await {
                    Ok(n) => {
                        if n == 0 {
                            // TODO return here saying try to resubmit
                            warn!("EOF when reading from socket");
                            break;
                        }
                    }
                    Err(e) => {
                        return Result::Err(e.into());
                    }
                }
            }

            total_text
        };

        // extract responses
        let lines = {
            let body = response.trim();
            let lines = body.split('\n').collect::<Vec<_>>();

            if lines.len() != flags.len() {
                warn!(
                    "Got {} lines, but expected {}. Content {}",
                    lines.len(),
                    flags.len(),
                    response
                );
                return Err(SubmitError::FormatError);
            }

            lines
        };

        let mut statuses = Vec::new();
        for line in lines {
            // split twice on space to get 3 variables
            let (flag, rest) = line.split_once(' ').ok_or(SubmitError::FormatError)?;

            // msg is optional
            let (code, _msg) = {
                match rest.split_once(' ') {
                    Some((code, msg)) => (code, Some(msg)),
                    None => (rest, None),
                }
            };

            let status = FlagStatus::from_str(code).unwrap_or_else(|_| {
                warn!(
                    "Unknown flag status: {} for flag {}, putting ERR",
                    code, flag
                );

                FlagStatus::Error
            });

            statuses.push((flag.to_string(), status));
        }

        let elapsed = inst.elapsed();

        debug!(
            "Submitted {} flags in {}ms",
            flags.len(),
            elapsed.as_millis()
        );

        Ok(statuses)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpListener;

    /// Starts a one-shot fake gameserver, returning its address
    async fn fake_gameserver<F, Fut>(handler: F) -> String
    where
        F: FnOnce(tokio::net::TcpStream) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            handler(stream).await;
        });
        addr
    }

    #[tokio::test]
    async fn parses_statuses() {
        let addr = fake_gameserver(|mut stream| async move {
            stream.write_all(b"ctf-gameserver\n\n").await.unwrap();
            let mut buf = vec![0; 1024];
            let _ = stream.read(&mut buf).await.unwrap();
            stream
                .write_all(b"FLAG_A OK\nFLAG_B DUP You already submitted this flag\n")
                .await
                .unwrap();
        })
        .await;

        let statuses = FaustSubmitter::new(addr)
            .submit(vec!["FLAG_A".into(), "FLAG_B".into()])
            .await
            .unwrap();

        assert_eq!(
            statuses,
            vec![
                ("FLAG_A".to_string(), FlagStatus::Ok),
                ("FLAG_B".to_string(), FlagStatus::Duplicate),
            ]
        );
    }

    #[tokio::test]
    async fn eof_during_header_is_an_error() {
        // close before the header is complete; this used to spin forever
        let addr = fake_gameserver(|mut stream| async move {
            stream.write_all(b"ctf-gameserver\n").await.unwrap();
        })
        .await;

        let result = tokio::time::timeout(
            Duration::from_secs(5),
            FaustSubmitter::new(addr).submit(vec!["FLAG_A".into()]),
        )
        .await
        .expect("submit should fail fast, not hang");

        assert!(matches!(result, Err(SubmitError::NetworkError(_))));
    }
}
