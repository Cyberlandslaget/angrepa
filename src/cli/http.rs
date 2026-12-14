//! Shared request plumbing, so every command reports failures the same way:
//! a readable error and a non-zero exit code, never a panic.

use crate::GenericResponse;
use color_eyre::{
    eyre::{eyre, WrapErr},
    Report,
};
use reqwest::{RequestBuilder, Response, Url};
use serde::de::DeserializeOwned;

/// Parses the `--host` option, assuming http:// when no scheme is given
///
/// Bare `ip:port` must be handled before URL parsing: `10.0.0.5:8000` is
/// otherwise rejected, and `localhost:8000` parses as scheme `localhost`.
pub fn parse_host(host: &str) -> Result<Url, String> {
    let host = if host.contains("://") {
        host.to_string()
    } else {
        format!("http://{host}")
    };
    Url::parse(&host).map_err(|e| format!("invalid host '{host}': {e}"))
}

/// Joins an API path onto the configured host
pub fn endpoint(host: &Url, path: &str) -> Result<Url, Report> {
    host.join(path)
        .wrap_err_with(|| format!("invalid url: {host} + {path}"))
}

/// Sends a request, turning transport failures into a readable error
pub async fn send(request: RequestBuilder) -> Result<Response, Report> {
    request.send().await.map_err(|e| {
        let url = e.url().map(|u| u.to_string()).unwrap_or_default();
        if e.is_connect() {
            eyre!("cannot connect to '{url}', is the server running?")
        } else if e.is_timeout() {
            eyre!("request to '{url}' timed out")
        } else {
            eyre!("request to '{url}' failed: {e}")
        }
    })
}

/// Sends an API request and parses the `{"status": "ok", ...}` envelope into `T`
///
/// A `"status": "error"` response becomes an error carrying the server's
/// message.
pub async fn api<T: DeserializeOwned>(request: RequestBuilder) -> Result<T, Report> {
    let response = send(request).await?;
    let status = response.status();
    let body = response
        .text()
        .await
        .wrap_err("failed to read the server's response")?;

    parse_api_response(status, &body)
}

fn parse_api_response<T: DeserializeOwned>(
    status: reqwest::StatusCode,
    body: &str,
) -> Result<T, Report> {
    let generic: GenericResponse = serde_json::from_str(body).map_err(|_| {
        eyre!(
            "unexpected response from server ({status}): {}",
            truncate(body)
        )
    })?;

    if !generic.success() {
        return Err(eyre!(
            "{}",
            generic
                .message
                .unwrap_or_else(|| format!("server returned {status}"))
        ));
    }

    serde_json::from_str(body).wrap_err("unexpected response format from server")
}

/// Fails with the response body if the status isn't a success
pub async fn ensure_success(response: Response) -> Result<Response, Report> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }

    let body = response.text().await.unwrap_or_default();
    Err(eyre!("server returned {status}: {}", truncate(&body)))
}

fn truncate(text: &str) -> String {
    const MAX: usize = 200;
    let text = text.trim();
    if text.chars().count() <= MAX {
        text.to_string()
    } else {
        text.chars().take(MAX).collect::<String>() + "…"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::StatusCode;
    use serde::de::IgnoredAny;

    #[derive(serde::Deserialize)]
    struct Data {
        id: i32,
    }

    #[test]
    fn host_without_scheme_assumes_http() {
        for (input, expected) in [
            ("10.0.0.5:8000", "http://10.0.0.5:8000/"),
            ("localhost:8000", "http://localhost:8000/"),
            ("angrepa.cybl", "http://angrepa.cybl/"),
            ("https://angrepa.cybl:8443", "https://angrepa.cybl:8443/"),
        ] {
            assert_eq!(parse_host(input).unwrap().as_str(), expected, "{input}");
        }
        assert!(parse_host("http://bad host").is_err());
    }

    #[test]
    fn ok_response_is_parsed() {
        let data: Data = parse_api_response(StatusCode::OK, r#"{"status":"ok","id":5}"#).unwrap();
        assert_eq!(data.id, 5);
    }

    #[test]
    fn error_response_carries_server_message() {
        let err = parse_api_response::<IgnoredAny>(
            StatusCode::NOT_FOUND,
            r#"{"status":"error","message":"Service not found"}"#,
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "Service not found");
    }

    #[test]
    fn non_json_response_is_reported() {
        let err = parse_api_response::<IgnoredAny>(StatusCode::BAD_GATEWAY, "<html>oops</html>")
            .unwrap_err();
        assert!(err.to_string().contains("502"), "{err}");
        assert!(err.to_string().contains("<html>oops</html>"), "{err}");
    }

    #[tokio::test]
    async fn connection_refused_is_readable() {
        // bind then drop to get a port nothing listens on
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();

        let err = send(reqwest::Client::new().get(format!("http://127.0.0.1:{port}/ping")))
            .await
            .unwrap_err();
        assert!(err.to_string().starts_with("cannot connect to"), "{err}");
    }
}
