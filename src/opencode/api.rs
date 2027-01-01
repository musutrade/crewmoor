//! One explicit local native endpoint. No service discovery, redirects or retries.
use crate::Result;
use reqwest::{
    Url,
    blocking::{Client, Response},
    redirect,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{sync::OnceLock, time::Duration};

pub struct Api {
    url: Url,
    password: String,
    timeout: Duration,
}

fn shared_client() -> Result<&'static Client> {
    static CLIENT: OnceLock<std::result::Result<Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            Client::builder()
                .no_proxy()
                .redirect(redirect::Policy::none())
                .retry(reqwest::retry::never())
                .connect_timeout(Duration::from_secs(10))
                .build()
                .map_err(|error| error.to_string())
        })
        .as_ref()
        .map_err(|error| error.clone().into())
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PromptReceipt {
    pub id: String,
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub delivery: String,
}

impl Api {
    pub fn stream(&self) -> Result<Response> {
        let request = shared_client()?
            .get(self.url.join("/api/event")?)
            .basic_auth("opencode", Some(&self.password));
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let outcome = request
                .send()
                .and_then(Response::error_for_status)
                .map_err(|error| error.to_string());
            let _ = tx.send(outcome);
        });
        rx.recv_timeout(self.timeout)
            .map_err(|_| "OpenCode native SSE response header timed out")?
            .map_err(Into::into)
    }
    pub fn new(url: &str, password: &str, timeout: Duration) -> Result<Self> {
        let url = local_url(url)?;
        if password.is_empty() {
            return Err("missing private OpenCode credential".into());
        }
        shared_client()?;
        Ok(Self {
            url,
            password: password.into(),
            timeout,
        })
    }

    pub fn get(&self, path: &str) -> Result<Value> {
        let request = shared_client()?
            .get(self.url.join(path)?)
            .timeout(self.timeout)
            .basic_auth("opencode", Some(&self.password));
        decode(request.send()?)
    }

    pub fn post(&self, path: &str, body: &Value) -> Result<Value> {
        let request = shared_client()?
            .post(self.url.join(path)?)
            .timeout(self.timeout)
            .basic_auth("opencode", Some(&self.password))
            .json(body);
        decode(request.send()?)
    }

    pub fn session(&self, session: &str) -> Result<Value> {
        let value = self.get(&session_path(session, None)?)?;
        if value["data"]["id"].as_str() != Some(session) {
            return Err("OpenCode returned a different native session".into());
        }
        Ok(value["data"].clone())
    }

    /// The text is the exact CrewMoor envelope, never decoded from content.
    pub fn prompt(&self, session: &str, text: &str) -> Result<PromptReceipt> {
        let value = self.post(
            &session_path(session, Some("prompt"))?,
            &json!({"text":text}),
        )?;
        prompt_receipt(session, value)
    }
}

pub fn prompt_receipt(session: &str, value: Value) -> Result<PromptReceipt> {
    let receipt: PromptReceipt = serde_json::from_value(value["data"].clone())?;
    crate::feedback::model::identifier(&receipt.id)?;
    if receipt.session_id != session || !matches!(receipt.delivery.as_str(), "steer" | "queue") {
        return Err("OpenCode prompt receipt session/delivery differs".into());
    }
    Ok(receipt)
}

pub fn session_path(session: &str, suffix: Option<&str>) -> Result<String> {
    let mut url = Url::parse("http://127.0.0.1/")?;
    {
        let mut parts = url
            .path_segments_mut()
            .map_err(|_| "invalid local API base")?;
        parts.push("api").push("session").push(session);
        if let Some(suffix) = suffix {
            parts.push(suffix);
        }
    }
    Ok(url.path().into())
}

fn local_url(value: &str) -> Result<Url> {
    let url = Url::parse(value)?;
    if url.scheme() != "http" || url.host_str() != Some("127.0.0.1") || url.port().is_none() {
        return Err("OpenCode endpoint must be the returned private loopback HTTP URL".into());
    }
    clean_url(url)
}

fn clean_url(url: Url) -> Result<Url> {
    if !url.username().is_empty() || url.password().is_some() || url.path() != "/" {
        return Err("unexpected OpenCode endpoint credentials/path".into());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("unexpected OpenCode endpoint query/fragment".into());
    }
    Ok(url)
}

fn decode(response: Response) -> Result<Value> {
    let status = response.status();
    let bytes = crate::fs_util::read_bounded(response, 1_048_576, "OpenCode native HTTP response")?;
    if !status.is_success() {
        return Err(format!(
            "OpenCode native HTTP {}: {}",
            status.as_u16(),
            String::from_utf8_lossy(&bytes)
        )
        .into());
    }
    Ok(serde_json::from_slice(&bytes)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::TcpListener, time::Instant};

    #[test]
    fn stream_enforces_finite_response_header_timeout_on_stalled_server() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (_stream, _) = listener.accept().unwrap();
            std::thread::sleep(Duration::from_millis(400));
        });
        let api = Api::new(
            &format!("http://127.0.0.1:{}/", addr.port()),
            "secret",
            Duration::from_millis(120),
        )
        .unwrap();
        let started = Instant::now();
        let err = api.stream().unwrap_err().to_string();
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(err.contains("timed out"), "{err}");
        let _ = server.join();
    }
}
