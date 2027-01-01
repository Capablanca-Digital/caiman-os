//! Talking to the API.

use reqwest::{Method, StatusCode};
use serde_json::{json, Value};

use crate::fail::{self, Done, Fail};

pub struct Api {
    pub base: String,
    token: Option<String>,
    /// The token was given by the user or saved by `auth login`, as opposed
    /// to one asked for on the spot.
    own_token: bool,
    /// A linked cluster to ask, through the one this talks to.
    beyond: Option<String>,
    /// A tenant to ask within, for an account of the provider.
    tenant: Option<String>,
    http: reqwest::Client,
}

impl Api {
    pub fn new(base: &str, token: Option<String>) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(5))
            .timeout(std::time::Duration::from_secs(600))
            .user_agent(concat!("caimanos-cli/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("an HTTP client");
        Self { base: base.trim_end_matches('/').to_string(), own_token: token.is_some(), token, beyond: None, tenant: None, http }
    }

    /// Ask the linked cluster `cluster` from here on: what belongs to the
    /// API goes to it through the cluster this talks to, which vouches
    /// for whoever is signed in.
    pub fn at(&mut self, cluster: String) {
        self.beyond = Some(cluster);
    }

    /// Ask within the tenant `tenant` from here on: what is listed is the
    /// tenant's, what is made is made for it, and nothing of another's
    /// is touched.
    pub fn within(&mut self, tenant: String) {
        self.tenant = Some(tenant);
    }

    fn url(&self, path: &str) -> String {
        match &self.beyond {
            Some(cluster) if path.starts_with("/api/") => format!("{}/api/at/{cluster}{path}", self.base),
            _ => format!("{}{path}", self.base),
        }
    }

    pub async fn get(&mut self, path: &str) -> Done<Value> {
        self.call(Method::GET, path, None).await
    }
    pub async fn post(&mut self, path: &str, body: Option<Value>) -> Done<Value> {
        self.call(Method::POST, path, body).await
    }
    pub async fn put(&mut self, path: &str, body: Option<Value>) -> Done<Value> {
        self.call(Method::PUT, path, body).await
    }
    pub async fn delete(&mut self, path: &str) -> Done<Value> {
        self.call(Method::DELETE, path, None).await
    }

    /// Log in with a name and a password; the answer holds the token.
    pub async fn log_in(&self, username: &str, password: &str) -> Done<Value> {
        let sent = self.http.post(format!("{}/auth/token", self.base)).json(&json!({ "username": username, "password": password })).send().await;
        self.read(sent, "/auth/token").await
    }

    /// With no token of the user's, one is asked for. On the node itself
    /// root is given an administrator's at the door only root may open;
    /// anyone else, and anyone elsewhere, signs in.
    async fn token(&mut self) -> Done<String> {
        if let Some(token) = &self.token {
            return Ok(token.clone());
        }
        let token = match self.at_the_door_of_the_node() {
            Some(answer) => answer?,
            // No door: not on a node, or an API from before it had one.
            None => {
                let sent = self.http.post(format!("{}/auth/bootstrap", self.base)).send().await;
                let answer = self.read(sent, "/auth/bootstrap").await?;
                answer["token"].as_str().ok_or_else(|| Fail::other("the API gave no token"))?.to_string()
            }
        };
        self.token = Some(token.clone());
        Ok(token)
    }

    /// The session root gets on the node itself. None when this is not the
    /// node (the API is elsewhere) or the API here has no such door.
    fn at_the_door_of_the_node(&self) -> Option<Done<String>> {
        use std::io::{Read, Write};
        let at = self.base.split("://").nth(1).unwrap_or(&self.base);
        let host = at.split(['/', ':']).next().unwrap_or("");
        if !(matches!(host, "127.0.0.1" | "localhost") || at.starts_with("[::1]")) {
            return None;
        }
        let path = std::env::var_os("CAIMAN_LOCAL_SOCKET").map(std::path::PathBuf::from).unwrap_or_else(|| "/run/caiman/api.sock".into());
        let mut stream = match std::os::unix::net::UnixStream::connect(&path) {
            Ok(stream) => stream,
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                return Some(Err(Fail::other("Only root comes in with no password on the node itself. Sign in with `caimanos auth login`, or run this as root.")));
            }
            Err(_) => return None,
        };
        let asked = (|| -> std::io::Result<String> {
            stream.set_read_timeout(Some(std::time::Duration::from_secs(10)))?;
            stream.write_all(b"POST /auth/bootstrap HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
            let mut answer = String::new();
            stream.read_to_string(&mut answer)?;
            Ok(answer)
        })();
        let answer = match asked {
            Ok(answer) => answer,
            Err(e) => return Some(Err(Fail::other(format!("the API on this node did not answer at {}: {e}", path.display())))),
        };
        let body: Value = answer.split_once("\r\n\r\n").and_then(|(_, body)| serde_json::from_str(body).ok()).unwrap_or_default();
        Some(match body["token"].as_str() {
            Some(token) => Ok(token.to_string()),
            None => Err(Fail::other(body["error"].as_str().unwrap_or("the API gave no token").to_string())),
        })
    }

    /// For what may take as long as writing a whole disk: waited for
    /// six hours and not ten minutes.
    pub async fn post_long(&mut self, path: &str, body: Option<Value>) -> Done<Value> {
        self.call_within(Method::POST, path, body, Some(std::time::Duration::from_secs(6 * 3600))).await
    }

    /// Fetch what `path` gives into the file `to`, piece by piece: how
    /// many bytes were written.
    pub async fn fetch(&mut self, path: &str, to: &std::path::Path) -> Done<u64> {
        use std::io::Write;
        let token = self.token().await?;
        let sent = self.http.get(self.url(path)).bearer_auth(token).send().await;
        let mut response = match sent {
            Ok(response) if response.status().is_success() => response,
            // What went wrong is said as for any other call.
            other => return self.read(other, path).await.map(|_| 0),
        };
        let mut file = std::fs::File::create(to).map_err(|e| Fail::other(format!("{} could not be written: {e}", to.display())))?;
        let mut written = 0u64;
        loop {
            match response.chunk().await {
                Ok(Some(piece)) => {
                    file.write_all(&piece).map_err(|e| Fail::other(format!("{} could not be written: {e}", to.display())))?;
                    written += piece.len() as u64;
                }
                Ok(None) => return Ok(written),
                Err(e) => return Err(Fail::new(fail::UNREACHABLE, format!("the file stopped coming after {written} bytes: {}", root_of(&e)))),
            }
        }
    }

    async fn call(&mut self, method: Method, path: &str, body: Option<Value>) -> Done<Value> {
        self.call_within(method, path, body, None).await
    }

    async fn call_within(&mut self, method: Method, path: &str, body: Option<Value>, patience: Option<std::time::Duration>) -> Done<Value> {
        let token = self.token().await?;
        let mut request = self.http.request(method, self.url(path)).bearer_auth(token);
        if let Some(tenant) = &self.tenant {
            request = request.header("x-caiman-tenant", tenant);
        }
        if let Some(patience) = patience {
            request = request.timeout(patience);
        }
        if let Some(body) = &body {
            request = request.json(body);
        }
        let sent = request.send().await;
        self.read(sent, path).await
    }

    async fn read(&self, sent: reqwest::Result<reqwest::Response>, path: &str) -> Done<Value> {
        let response = sent.map_err(|e| {
            let why = if e.is_timeout() { "it did not answer in time".to_string() } else { root_of(&e) };
            Fail::new(fail::UNREACHABLE, format!("cannot reach the API at {}: {why}", self.base))
        })?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        let value: Value = if text.trim().is_empty() { Value::Null } else { serde_json::from_str(&text).unwrap_or(Value::String(text.clone())) };
        if status.is_success() {
            return Ok(value);
        }
        let said = value["error"].as_str().map(str::to_string).or_else(|| value.as_str().map(|s| s.trim().to_string())).filter(|s| !s.is_empty());
        let (code, message) = match status {
            // Known, and not allowed this: logging in again changes nothing.
            StatusCode::FORBIDDEN => (fail::REFUSED, said.unwrap_or_else(|| "not allowed".into())),
            StatusCode::UNAUTHORIZED => {
                let hint = if self.own_token { "the token may have expired; log in again with: caimanos auth login" } else { "log in first with: caimanos auth login" };
                (fail::REFUSED, format!("{} ({hint})", said.unwrap_or_else(|| "not allowed".into())))
            }
            StatusCode::NOT_FOUND => (fail::NOT_FOUND, said.unwrap_or_else(|| format!("{path}: not found"))),
            StatusCode::CONFLICT | StatusCode::SERVICE_UNAVAILABLE => (fail::NOT_NOW, said.unwrap_or_else(|| status.to_string())),
            StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => (fail::USAGE, said.unwrap_or_else(|| status.to_string())),
            _ => (fail::OTHER, said.unwrap_or_else(|| format!("the API answered {status}"))),
        };
        Err(Fail::new(code, message))
    }
}

/// The innermost reason of an error, which is the one that says something.
fn root_of(e: &dyn std::error::Error) -> String {
    let mut inner = e;
    while let Some(next) = inner.source() {
        inner = next;
    }
    inner.to_string()
}
