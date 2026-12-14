use super::{FlagStatus, SubmitError, Submitter};
use async_trait::async_trait;
use color_eyre::{eyre::eyre, Report};
use reqwest::header::{HeaderValue, COOKIE};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};
use tracing::{debug, trace, warn};

#[derive(Clone, Debug)]
pub struct DctfSubmitter {
    client: reqwest::Client,
    url: String,
    cookie: HeaderValue,
}

impl DctfSubmitter {
    pub fn new(url: String, cookie: String) -> Result<Self, Report> {
        let client = reqwest::Client::builder()
            .pool_max_idle_per_host(0)
            // don't let a stalled API hang the submit task (flags are requeued on error)
            .timeout(Duration::from_secs(30))
            .build()?;

        Ok(Self {
            client,
            url,
            cookie: sensitive_header(&cookie)?,
        })
    }
}

/// Builds a header value that is redacted from `Debug` output (e.g. trace logs)
fn sensitive_header(value: &str) -> Result<HeaderValue, Report> {
    let mut value = HeaderValue::from_str(value)
        .map_err(|e| eyre!("DCTF submitter cookie is not a valid header value: {e}"))?;
    value.set_sensitive(true);
    Ok(value)
}

/// Maps a DCTF response message to a flag status
fn parse_status(message: &str) -> FlagStatus {
    match message {
        "Flag is too old." => FlagStatus::Old,
        "You cannot submit your own flag." => FlagStatus::Own,
        "Invalid flag format." => FlagStatus::Invalid,
        "Flag already submitted." => FlagStatus::Duplicate,
        "Flag submitted." => FlagStatus::Ok,
        other => {
            warn!("Unknown dctf response '{}', assuming ERR", other);
            FlagStatus::Error
        }
    }
}

#[derive(Deserialize)]
struct DctfResponse(HashMap<String, String>);

#[async_trait]
impl Submitter for DctfSubmitter {
    async fn submit(&self, flags: Vec<String>) -> Result<Vec<(String, FlagStatus)>, SubmitError> {
        if flags.is_empty() {
            return Ok(Vec::new());
        }

        // TODO max 200...

        let inst = Instant::now();

        let payload = json!({"flags": flags});
        let payload = serde_json::to_string(&payload)?;

        let request = self
            .client
            .post(&self.url)
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
            .header(COOKIE, self.cookie.clone())
            .body(payload)
            .build()?;

        trace!("DCTF: Sending {:?}", request);

        let response = self.client.execute(request).await?;

        trace!("DCTF: Response {:?}", response);

        // e.g. an expired session; report the status rather than a confusing json error
        let response: DctfResponse = response.error_for_status()?.json().await?;

        let statuses: Vec<_> = response
            .0
            .into_iter()
            .map(|(flag, message)| (flag, parse_status(&message)))
            .collect();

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

    #[test]
    fn maps_known_messages() {
        assert_eq!(parse_status("Flag submitted."), FlagStatus::Ok);
        assert_eq!(
            parse_status("Flag already submitted."),
            FlagStatus::Duplicate
        );
        assert_eq!(parse_status("Flag is too old."), FlagStatus::Old);
        assert_eq!(
            parse_status("You cannot submit your own flag."),
            FlagStatus::Own
        );
        assert_eq!(parse_status("Invalid flag format."), FlagStatus::Invalid);
        assert_eq!(parse_status("something new"), FlagStatus::Error);
    }

    #[test]
    fn invalid_cookie_is_rejected() {
        assert!(DctfSubmitter::new("http://localhost".into(), "bad\ncookie".into()).is_err());
    }

    #[test]
    fn cookie_is_redacted_from_debug_output() {
        let submitter =
            DctfSubmitter::new("http://localhost".into(), "session=hunter2".into()).unwrap();

        let request = submitter
            .client
            .post(&submitter.url)
            .header(COOKIE, submitter.cookie.clone())
            .build()
            .unwrap();

        assert!(!format!("{request:?}").contains("hunter2"));
    }
}
