//! Blocking HTTP client for the daemon's REST API.
//!
//! The API is plain HTTP/1.1 on localhost with JSON bodies, so this is a
//! thin wrapper over `ureq`: every request
//! carries the `X-API-Key` header, transport failures classify as
//! "daemon unreachable" (exit 2), and non-2xx responses surface the API
//! error envelope (exit 1).

use std::time::Duration;

use crate::cli::CliError;

/// Overall per-request timeout so a hung daemon cannot wedge the CLI
/// forever.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Cap on response bodies read into memory. The largest, a conversation with
/// small copies of all its pictures, stays below; past it an endpoint
/// malfunctions.
const MAX_RESPONSE_BODY_BYTES: u64 = 256 * 1024 * 1024;

pub struct ClientConfig {
    pub base_url: String,
    pub api_key: String,
}

pub struct ApiClient {
    base_url: String,
    api_key: String,
    agent: ureq::Agent,
    file_agent: ureq::Agent,
}

impl ApiClient {
    pub fn new(config: ClientConfig) -> Self {
        // Not read for the usual plain HTTP: `ureq` has no list of its own of
        // whom to trust, and would panic.
        let tls = match config.base_url.get(..6) {
            Some(scheme) if scheme.eq_ignore_ascii_case("https:") => crate::utils::https::tls(),
            _ => ureq::tls::TlsConfig::default(),
        };
        let agent = ureq::Agent::config_builder()
            // The API has none. The key is not for whom one would name.
            .max_redirects(0)
            .tls_config(tls.clone())
            .timeout_connect(Some(Duration::from_secs(3)))
            // Overall timeout (covers send + receive of the whole call).
            .timeout_global(Some(REQUEST_TIMEOUT))
            // Status codes are handled explicitly so error envelopes survive.
            .http_status_as_error(false)
            .build()
            .new_agent();
        // The daemon answers an upload once the device has the file, which
        // takes as long as it takes.
        let file_agent = ureq::Agent::config_builder()
            .max_redirects(0)
            .tls_config(tls)
            .timeout_connect(Some(Duration::from_secs(3)))
            .http_status_as_error(false)
            .build()
            .new_agent();
        Self {
            base_url: config.base_url.trim_end_matches('/').to_string(),
            api_key: config.api_key,
            agent,
            file_agent,
        }
    }

    pub fn get(&self, path: &str) -> Result<String, CliError> {
        self.get_within(path, REQUEST_TIMEOUT)
    }

    /// [`Self::get`] for a caller that has less time than a request may take.
    pub fn get_within(&self, path: &str, limit: Duration) -> Result<String, CliError> {
        let url = self.url(path);
        let resp = self
            .agent
            .get(&url)
            .config()
            .timeout_global(Some(limit.min(REQUEST_TIMEOUT)))
            .build()
            .header("X-API-Key", &self.api_key)
            .call();
        self.finish(url, resp)
    }

    pub fn put_json(&self, path: &str, payload: &serde_json::Value) -> Result<String, CliError> {
        let url = self.url(path);
        let resp = self
            .agent
            .put(&url)
            .header("X-API-Key", &self.api_key)
            .content_type("application/json")
            .send(payload.to_string());
        self.finish(url, resp)
    }

    pub fn delete(&self, path: &str) -> Result<String, CliError> {
        let url = self.url(path);
        let resp = self
            .agent
            .delete(&url)
            .header("X-API-Key", &self.api_key)
            .call();
        self.finish(url, resp)
    }

    pub fn post_empty(&self, path: &str) -> Result<String, CliError> {
        let url = self.url(path);
        let resp = self
            .agent
            .post(&url)
            .header("X-API-Key", &self.api_key)
            .send_empty();
        self.finish(url, resp)
    }

    pub fn post_json(&self, path: &str, payload: &serde_json::Value) -> Result<String, CliError> {
        self.post_json_within(path, payload, REQUEST_TIMEOUT)
    }

    /// For what the daemon answers only once a device has. `None` sets no
    /// limit, for a file: the daemon ends a transfer in which nothing moves.
    pub fn post_json_within(
        &self,
        path: &str,
        payload: &serde_json::Value,
        limit: impl Into<Option<Duration>>,
    ) -> Result<String, CliError> {
        let url = self.url(path);
        let resp = self
            .agent
            .post(&url)
            .config()
            .timeout_global(limit.into())
            .build()
            .header("X-API-Key", &self.api_key)
            .content_type("application/json")
            .send(payload.to_string());
        self.finish(url, resp)
    }

    /// Stream `content` as the request body.
    pub fn post_file(
        &self,
        path: &str,
        size: u64,
        mut content: impl std::io::Read,
    ) -> Result<String, CliError> {
        let url = self.url(path);
        let resp = self
            .file_agent
            .post(&url)
            .header("X-API-Key", &self.api_key)
            .content_type("application/octet-stream")
            .header("Content-Length", size.to_string())
            // A refusal comes before the file is sent, not as a broken pipe.
            .header("Expect", "100-continue")
            .send(ureq::SendBody::from_reader(&mut content));
        self.finish(url, resp)
    }

    /// Write what is at `path` to `to`, however long it takes: the daemon
    /// may have to get it from a device first. Answers how much it was.
    pub fn get_file(&self, path: &str, to: &mut impl std::io::Write) -> Result<u64, CliError> {
        let url = self.url(path);
        let request = self.file_agent.get(&url);
        let resp = request.header("X-API-Key", &self.api_key).call();
        match resp {
            Ok(mut resp) if resp.status().is_success() => {
                Ok(std::io::copy(&mut resp.body_mut().as_reader(), to)?)
            }
            resp => Err(match self.finish(url, resp) {
                Err(error) => error,
                Ok(body) => CliError::Api(body),
            }),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    /// Read the body, then map: 2xx -> body; transport error -> Unreachable;
    /// anything else -> the API error envelope's message when parseable.
    fn finish(
        &self,
        url: String,
        resp: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
    ) -> Result<String, CliError> {
        let mut resp = resp.map_err(|e| {
            CliError::Unreachable(tr!("cannot reach daemon at {url}: {why}", url, why = e))
        })?;
        let status: u16 = resp.status().into();
        let body = resp
            .body_mut()
            .with_config()
            .limit(MAX_RESPONSE_BODY_BYTES)
            .read_to_string()
            .map_err(|e| {
                CliError::Unreachable(tr!(
                    "failed reading response from {url}: {why}",
                    url,
                    why = e
                ))
            })?;

        if (200..300).contains(&status) {
            return Ok(body);
        }

        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&body) {
            if let Some(error) = value.get("error") {
                let code = error
                    .get("code")
                    .and_then(|v| v.as_str())
                    .unwrap_or("ERROR");
                let message = error
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown error");
                let message = crate::l10n::text(message);
                return Err(CliError::Api(format!("{code}: {message}")));
            }
        }
        Err(CliError::Api(format!("HTTP {status}: {body}")))
    }
}

/// Percent-encode a query parameter value (unreserved characters per
/// RFC 3986 pass through; everything else is %XX UTF-8).
pub fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;

    #[test]
    fn test_percent_encode() {
        assert_eq!(percent_encode("file.pdf"), "file.pdf");
        assert_eq!(percent_encode("my file (1).pdf"), "my%20file%20%281%29.pdf");
        assert_eq!(percent_encode("a&b=c?d"), "a%26b%3Dc%3Fd");
        assert_eq!(percent_encode("ü.txt"), "%C3%BC.txt");
        assert_eq!(percent_encode(""), "");
    }

    #[test]
    fn test_base_url_trailing_slash_trimmed() {
        let client = ApiClient::new(ClientConfig {
            base_url: "http://127.0.0.1:9090/".to_string(),
            api_key: "k".to_string(),
        });
        assert_eq!(
            client.url("/api/v1/health"),
            "http://127.0.0.1:9090/api/v1/health"
        );
    }
}
