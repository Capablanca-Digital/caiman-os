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
        Self { base: base.trim_end_matches('/').to_string(), own_token: token.is_some(), token, http }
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

    /// With no token of the user's, the API is asked for one. It gives an
    /// administrator's on the node itself and none from elsewhere, where
    /// one signs in.
    async fn token(&mut self) -> Done<String> {
        if let Some(token) = &self.token {
            return Ok(token.clone());
        }
        let sent = self.http.post(format!("{}/auth/bootstrap", self.base)).send().await;
        let answer = self.read(sent, "/auth/bootstrap").await?;
        let token = answer["token"].as_str().ok_or_else(|| Fail::other("the API gave no token"))?.to_string();
        self.token = Some(token.clone());
        Ok(token)
    }

    /// For what may take as long as writing a whole disk: waited for
    /// six hours and not ten minutes.
    pub async fn post_long(&mut self, path: &str, body: Option<Value>) -> Done<Value> {
        self.call_within(Method::POST, path, body, Some(std::time::Duration::from_secs(6 * 3600))).await
    }

    async fn call(&mut self, method: Method, path: &str, body: Option<Value>) -> Done<Value> {
        self.call_within(method, path, body, None).await
    }

    async fn call_within(&mut self, method: Method, path: &str, body: Option<Value>, patience: Option<std::time::Duration>) -> Done<Value> {
        let token = self.token().await?;
        let mut request = self.http.request(method, format!("{}{path}", self.base)).bearer_auth(token);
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
