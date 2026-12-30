//! Tokens for programs: a script, a pipeline, a monitor.
//!
//! A person signs in with a name and a password and gets a session that
//! lasts a day. A program is given a token instead: made once by an
//! administrator, with a name and one of the three roles, good until it
//! expires or is disabled or removed. It is sent as a session is,
//! `Authorization: Bearer caim_…`, to any node.
//!
//! A token is `caim_<id>_<secret>`. The id may be shown; the secret is 32
//! random bytes, shown once, when the token is made. What is kept is a
//! SHA-256 of the secret: nobody, an administrator included, can read a
//! token back. The secret cannot be guessed by trying, so it needs neither
//! the slow hash a password does nor a wait after wrong ones.
//!
//! Whatever its role, a token never manages who comes in: not users, not
//! tokens, not sign-in sources, not the password of the administrator, not
//! the token that joins a node to the cluster. One that leaks cannot make
//! itself another way in that outlives it.

use std::collections::HashMap;

use axum::{extract::Path, http::StatusCode, Extension, Json};
use caiman_cluster::types::Command;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::users::{self, is_role};
use super::{refuse, Claims, ErrResp};
use crate::events::{self, Level};

pub const PREFIX: &str = "auth/tokens/";
/// What every token begins with.
pub const MARK: &str = "caim_";
/// What a session says it came through when it is a token's.
pub const PROVIDER: &str = "token";
/// How long a token lasts when nothing else is asked for.
const DAYS: i64 = 90;
/// How often, at most, a node writes down that a token was used.
const NOTED_EVERY: std::time::Duration = std::time::Duration::from_secs(600);

type Refused = (StatusCode, Json<ErrResp>);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Token {
    /// Eight hexadecimal characters; the part of the token that may be shown.
    pub id: String,
    pub name: String,
    pub role: String,
    /// SHA-256 of the secret, in hexadecimal. Never the secret.
    pub hash: String,
    pub created_by: String,
    pub created: DateTime<Utc>,
    /// None: it does not expire.
    pub expires: Option<DateTime<Utc>>,
    pub active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used: Option<DateTime<Utc>>,
    /// The tenant whose programs come in with it: see [`crate::tenants`].
    /// None for a token of the provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<String>,
}

impl Token {
    fn has_expired(&self) -> bool {
        self.expires.is_some_and(|at| at <= Utc::now())
    }

    /// Who the events say asked.
    fn who(&self) -> String {
        match &self.tenant {
            Some(tenant) => format!("token:{}@{tenant}", self.name),
            None => format!("token:{}", self.name),
        }
    }

    /// Where the cluster's record keeps it: those of tenants apart, where
    /// a version from before tenants does not look.
    fn key(&self) -> String {
        match &self.tenant {
            Some(_) => format!("{}{}", crate::tenants::TOKENS, self.id),
            None => format!("{PREFIX}{}", self.id),
        }
    }
}

pub fn from_record(entries: Vec<(String, Value)>) -> HashMap<String, Token> {
    entries
        .into_iter()
        .filter_map(|(_, value)| serde_json::from_value::<Token>(value).ok())
        .map(|token| (token.id.clone(), token))
        .collect()
}

fn known() -> Vec<Token> {
    // Within a tenant, its tokens; otherwise all of them, the provider's first.
    let within = crate::tenants::within();
    let mut all: Vec<Token> = super::of_the_cluster().read().unwrap().tokens.values().filter(|t| within.is_none() || t.tenant == within).cloned().collect();
    all.sort_by(|a, b| a.name.cmp(&b.name));
    all
}

/// By its id, or by its name.
fn find(which: &str) -> Option<Token> {
    let within = crate::tenants::within();
    let known = super::of_the_cluster().read().unwrap();
    let seen = |t: &&Token| within.is_none() || t.tenant == within;
    // By name, the provider's own before one of a tenant's of the same name.
    known.tokens.get(which).filter(seen).cloned().or_else(|| known.tokens.values().filter(seen).filter(|t| t.name == which).min_by_key(|t| t.tenant.clone()).cloned())
}

// ---- what a token is made of -----------------------------------------------------------

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn hash_of(secret: &str) -> String {
    hex(ring::digest::digest(&ring::digest::SHA256, secret.as_bytes()).as_ref())
}

/// The two parts of `caim_<id>_<secret>`, if it is shaped like one.
fn parts(token: &str) -> Option<(&str, &str)> {
    let (id, secret) = token.strip_prefix(MARK)?.split_once('_')?;
    let is_hex = |s: &str| s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    (id.len() == 8 && secret.len() == 64 && is_hex(id) && is_hex(secret)).then_some((id, secret))
}

/// Whether `bearer` is meant as a token for a program and not a session.
pub fn looks_like_one(bearer: &str) -> bool {
    parts(bearer).is_some()
}

/// Equal or not, in a time that does not say where they differ.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// What `kept` lets `secret` in as, if it does.
fn opened_by(kept: &Token, secret: &str) -> Option<Claims> {
    if !same(&kept.hash, &hash_of(secret)) || !kept.active || kept.has_expired() || !is_role(&kept.role) {
        return None;
    }
    let now = Utc::now();
    // What a session says of itself, for whatever reads one: a token with
    // no end is shown as good for a day more, always.
    let until = kept.expires.unwrap_or(now + chrono::Duration::hours(24));
    Some(Claims { sub: kept.who(), role: kept.role.clone(), provider: PROVIDER.into(), gen: 0, tenant: kept.tenant.clone(), iat: now.timestamp() as usize, exp: until.timestamp() as usize })
}

/// The session a token stands for, by what this node remembers of the
/// tokens. For where nothing can be awaited; [`asked_with`] reads the
/// record itself.
pub fn session_of(bearer: &str) -> Option<Claims> {
    let (id, secret) = parts(bearer)?;
    let kept = super::of_the_cluster().read().unwrap().tokens.get(id).cloned()?;
    opened_by(&kept, secret)
}

/// The session a token stands for, by the record as it is this moment: a
/// token made, disabled or removed on another node a moment ago is so
/// here too. Notes, now and then, that it was used.
pub async fn asked_with(bearer: &str) -> Option<Claims> {
    let (id, secret) = parts(bearer)?;
    let kept = match crate::cluster::current().await {
        Some(cluster) => match cluster.get(&format!("{PREFIX}{id}")).await {
            Some(value) => serde_json::from_value::<Token>(value).ok(),
            None => cluster.get(&format!("{}{id}", crate::tenants::TOKENS)).await.and_then(|value| serde_json::from_value::<Token>(value).ok()).filter(|token| token.tenant.is_some()),
        },
        None => super::of_the_cluster().read().unwrap().tokens.get(id).cloned(),
    }?;
    let claims = opened_by(&kept, secret)?;
    if is_time_to_note(id) {
        tokio::spawn(note_the_use(kept));
    }
    Some(claims)
}

fn is_time_to_note(id: &str) -> bool {
    static NOTED: std::sync::OnceLock<std::sync::Mutex<HashMap<String, std::time::Instant>>> = std::sync::OnceLock::new();
    let mut noted = NOTED.get_or_init(Default::default).lock().unwrap();
    if noted.get(id).is_some_and(|at| at.elapsed() < NOTED_EVERY) {
        return false;
    }
    noted.insert(id.to_string(), std::time::Instant::now());
    true
}

/// Write down that `token` was used now. Only over the token as it was
/// read: one disabled meanwhile is not enabled again by this.
async fn note_the_use(token: Token) {
    let mut used = token.clone();
    used.last_used = Some(Utc::now());
    match crate::cluster::current().await {
        Some(cluster) => {
            let put = Command::Swap { key: token.key(), expect: Some(json!(token)), value: Some(json!(used)) };
            let _ = cluster.write(put).await;
        }
        None if !crate::cluster::is_member() => {
            let _ = users::change_file(|all| {
                if let Some(kept) = all.tokens.iter_mut().find(|t| **t == token) {
                    kept.last_used = used.last_used;
                }
            });
        }
        None => return,
    }
    if let Some(kept) = super::of_the_cluster().write().unwrap().tokens.get_mut(&token.id).filter(|t| **t == token) {
        kept.last_used = used.last_used;
    }
}

/// What a token may never ask for, whatever its role: who comes in is for
/// people to decide.
pub fn is_kept_from(path: &str) -> bool {
    let under = |prefix: &str| path == prefix || path.strip_prefix(prefix).is_some_and(|rest| rest.starts_with('/'));
    under("/api/users")
        || under("/api/auth/tokens")
        || under("/api/auth/sources")
        || under("/api/auth/password")
        || under("/api/auth/admin-password")
        || under("/api/cluster/token")
        || under("/api/links")
}

pub const KEPT_FROM: &str =
    "A token for a program never manages who comes in: users, tokens, sign-in sources, passwords, the token that joins a node and the links with other clusters are for a person who has signed in";

// ---- keeping them ----------------------------------------------------------------------

fn not_now(why: impl std::fmt::Display) -> Refused {
    refuse(StatusCode::SERVICE_UNAVAILABLE, &format!("the cluster cannot be changed right now: {why}"))
}

async fn keep(token: &Token) -> Result<(), Refused> {
    match crate::cluster::current().await {
        Some(cluster) => {
            let put = Command::Put { key: token.key(), value: json!(token) };
            cluster.write(put).await.map_err(|e| not_now(format!("{e:#}")))?;
        }
        None => {
            if crate::cluster::is_member() {
                return Err(not_now("this node has not taken its place in the cluster yet"));
            }
            users::change_file(|all| {
                all.tokens.retain(|t| t.id != token.id);
                all.tokens.push(token.clone());
            })
            .map_err(|e| refuse(StatusCode::INTERNAL_SERVER_ERROR, &format!("the token could not be saved: {e}")))?;
        }
    }
    super::of_the_cluster().write().unwrap().tokens.insert(token.id.clone(), token.clone());
    Ok(())
}

async fn forget(token: &Token) -> Result<(), Refused> {
    let id = token.id.as_str();
    match crate::cluster::current().await {
        Some(cluster) => {
            cluster.write(Command::Delete { key: token.key() }).await.map_err(|e| not_now(format!("{e:#}")))?;
        }
        None => {
            if crate::cluster::is_member() {
                return Err(not_now("this node has not taken its place in the cluster yet"));
            }
            users::change_file(|all| all.tokens.retain(|t| t.id != id))
                .map_err(|e| refuse(StatusCode::INTERNAL_SERVER_ERROR, &format!("the token could not be removed: {e}")))?;
        }
    }
    super::of_the_cluster().write().unwrap().tokens.remove(id);
    Ok(())
}

// ---- the API ---------------------------------------------------------------------------

/// What is said of a token. Never its hash, and its secret is not kept.
fn shown(token: &Token) -> Value {
    json!({
        "id": token.id,
        "name": token.name,
        "role": token.role,
        "active": token.active,
        "expired": token.has_expired(),
        "expires": token.expires,
        "created": token.created,
        "createdBy": token.created_by,
        "lastUsed": token.last_used,
        "begins": format!("{MARK}{}_", token.id),
        "tenant": token.tenant,
    })
}

fn there_is(which: &str) -> Result<Token, Refused> {
    find(which).ok_or_else(|| refuse(StatusCode::NOT_FOUND, &format!("there is no token {which}")))
}

/// How long "30d", "12h" or "45m" is; None for "never".
fn lasting(said: &str) -> Result<Option<chrono::Duration>, String> {
    let said = said.trim().to_lowercase();
    if said == "never" {
        return Ok(None);
    }
    let wrong = || format!("\"{said}\" is not how long a token lasts: a number and d, h or m (90d, 12h, 30m), or never");
    let unit = said.chars().last().ok_or_else(wrong)?;
    let count: i64 = said[..said.len() - unit.len_utf8()].parse().map_err(|_| wrong())?;
    let lasts = match unit {
        'd' => chrono::Duration::try_days(count),
        'h' => chrono::Duration::try_hours(count),
        'm' => chrono::Duration::try_minutes(count),
        _ => None,
    }
    .ok_or_else(wrong)?;
    if count < 1 || lasts > chrono::Duration::days(3650) {
        return Err("a token lasts from one minute to ten years, or never".into());
    }
    Ok(Some(lasts))
}

/// `GET /api/auth/tokens`
pub async fn list() -> Json<Value> {
    Json(json!({ "tokens": known().iter().map(shown).collect::<Vec<_>>() }))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Asked {
    pub name: String,
    pub role: String,
    /// "90d", "12h", "30m" or "never". Without it: 90 days.
    pub expires: Option<String>,
}

/// `POST /api/auth/tokens` -- make one. Its answer is the only time the
/// token itself is said.
pub async fn create(Extension(me): Extension<Claims>, Json(asked): Json<Asked>) -> Result<Json<Value>, Refused> {
    let name = asked.name.trim().to_string();
    if let Some(why) = users::wrong_with_plain_name(&name) {
        return Err(refuse(StatusCode::BAD_REQUEST, &why.replace("a user name", "the name of a token")));
    }
    if !is_role(&asked.role) {
        return Err(refuse(StatusCode::BAD_REQUEST, "a token has the role admin, operator or viewer"));
    }
    let tenant = crate::tenants::within();
    if tenant.as_deref().is_some_and(|tenant| !crate::tenants::is_open(tenant)) {
        return Err(refuse(StatusCode::CONFLICT, "that tenant is switched off: no token is made for it"));
    }
    // A name is one within its tenant, or among the provider's.
    if super::of_the_cluster().read().unwrap().tokens.values().any(|t| t.name == name && t.tenant == tenant) {
        return Err(refuse(StatusCode::CONFLICT, &format!("there is a token called {name} already")));
    }
    let lasts = match asked.expires.as_deref() {
        None => Some(chrono::Duration::days(DAYS)),
        Some(said) => lasting(said).map_err(|why| refuse(StatusCode::BAD_REQUEST, &why))?,
    };
    use rand::RngCore;
    let mut random = [0u8; 36];
    rand::rngs::OsRng.fill_bytes(&mut random);
    let mut id = hex(&random[..4]);
    // Four random bytes meet another's about never; and if they do, again.
    while super::of_the_cluster().read().unwrap().tokens.contains_key(&id) {
        let mut again = [0u8; 4];
        rand::rngs::OsRng.fill_bytes(&mut again);
        id = hex(&again);
    }
    let secret = hex(&random[4..]);
    let now = Utc::now();
    let token = Token {
        id: id.clone(),
        name,
        role: asked.role,
        hash: hash_of(&secret),
        created_by: me.sub.clone(),
        created: now,
        expires: lasts.map(|lasts| now + lasts),
        active: true,
        last_used: None,
        tenant,
    };
    keep(&token).await?;
    let until = match token.expires {
        Some(at) => format!("until {}", at.format("%Y-%m-%d %H:%M UTC")),
        None => "with no end: it is good until someone disables or removes it".into(),
    };
    events::note(
        if token.expires.is_none() || token.role == super::ROLE_ADMIN { Level::Warn } else { Level::Info },
        None,
        format!("{} made the token {} for a program, as {}, {until}.", me.sub, token.name, token.role),
    );
    let mut answer = shown(&token);
    answer["token"] = json!(format!("{MARK}{id}_{secret}"));
    Ok(Json(answer))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Changed {
    pub active: bool,
}

/// `PUT /api/auth/tokens/:which` -- disable it, or enable it again.
pub async fn change(Extension(me): Extension<Claims>, Path(which): Path<String>, Json(changed): Json<Changed>) -> Result<Json<Value>, Refused> {
    let mut token = there_is(&which)?;
    if token.active != changed.active {
        token.active = changed.active;
        keep(&token).await?;
        let what = if token.active { "enabled the token" } else { "disabled the token" };
        let then = if token.active { "the program that has it comes in again" } else { "the program that has it is out, on every node" };
        events::note(Level::Info, None, format!("{} {what} {}: {then}.", me.sub, token.name));
    }
    Ok(Json(shown(&token)))
}

/// `DELETE /api/auth/tokens/:which`
pub async fn remove(Extension(me): Extension<Claims>, Path(which): Path<String>) -> Result<Json<Value>, Refused> {
    let token = there_is(&which)?;
    forget(&token).await?;
    events::note(Level::Info, None, format!("{} removed the token {}: the program that has it is out, on every node.", me.sub, token.name));
    Ok(Json(json!({ "removed": token.name, "id": token.id })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a_token(secret: &str) -> Token {
        Token {
            id: "0a1b2c3d".into(),
            name: "pipeline".into(),
            role: super::super::ROLE_OPERATOR.into(),
            hash: hash_of(secret),
            created_by: "admin".into(),
            created: Utc::now(),
            expires: Some(Utc::now() + chrono::Duration::days(1)),
            active: true,
            last_used: None,
            tenant: None,
        }
    }

    const SECRET: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

    #[test]
    fn a_token_is_told_from_a_session_by_its_shape() {
        let whole = format!("caim_0a1b2c3d_{SECRET}");
        assert_eq!(parts(&whole), Some(("0a1b2c3d", SECRET)));
        assert!(looks_like_one(&whole));
        for not_one in ["", "caim_", "caim_0a1b2c3d", "caim_0a1b2c3d_", "caim_0a1b2c3d_short", "eyJ0eXAi.eyJzdWIi.abc", &format!("caim_0A1B2C3D_{SECRET}"), &format!("caim_0a1b2c3_{SECRET}"), &format!("caim_0a1b2c3d_{SECRET}0")] {
            assert!(!looks_like_one(not_one), "{not_one}");
        }
    }

    #[test]
    fn only_its_own_secret_opens_a_token_and_only_while_it_is_good() {
        let token = a_token(SECRET);
        let claims = opened_by(&token, SECRET).unwrap();
        assert_eq!((claims.sub.as_str(), claims.role.as_str(), claims.provider.as_str()), ("token:pipeline", "operator", PROVIDER));
        assert!(opened_by(&token, &SECRET.replace('f', "e")).is_none());
        assert!(opened_by(&Token { active: false, ..token.clone() }, SECRET).is_none());
        assert!(opened_by(&Token { expires: Some(Utc::now() - chrono::Duration::seconds(1)), ..token.clone() }, SECRET).is_none());
        assert!(opened_by(&Token { role: "root".into(), ..token.clone() }, SECRET).is_none());
        // One with no end is good, and says of itself a day at a time.
        assert!(opened_by(&Token { expires: None, ..token }, SECRET).is_some());
    }

    #[test]
    fn what_is_kept_and_what_is_shown_never_hold_the_secret() {
        let token = a_token(SECRET);
        assert_eq!(token.hash.len(), 64);
        assert_ne!(token.hash, SECRET);
        let kept = serde_json::to_string(&token).unwrap();
        assert!(!kept.contains(SECRET));
        let said = shown(&token).to_string();
        assert!(!said.contains(SECRET) && !said.contains(&token.hash));
        assert!(said.contains("caim_0a1b2c3d_"));
    }

    #[test]
    fn a_token_never_manages_who_comes_in() {
        for path in ["/api/users", "/api/users/ana", "/api/users/ana/password", "/api/auth/tokens", "/api/auth/tokens/0a1b2c3d", "/api/auth/sources", "/api/auth/sources/office/test", "/api/auth/password", "/api/auth/admin-password", "/api/cluster/token"] {
            assert!(is_kept_from(path), "{path}");
        }
        for path in ["/api/auth/me", "/api/vms", "/api/nodes", "/api/stores", "/api/cluster/status", "/api/usersx", "/api/cluster/tokens-of-something"] {
            assert!(!is_kept_from(path), "{path}");
        }
    }

    #[test]
    fn how_long_a_token_lasts_is_said_in_days_hours_or_minutes() {
        assert_eq!(lasting("90d"), Ok(Some(chrono::Duration::days(90))));
        assert_eq!(lasting("12H"), Ok(Some(chrono::Duration::hours(12))));
        assert_eq!(lasting(" 30m "), Ok(Some(chrono::Duration::minutes(30))));
        assert_eq!(lasting("never"), Ok(None));
        for wrong in ["", "d", "90", "0d", "-3d", "3w", "4000d", "1.5h", "forever"] {
            assert!(lasting(wrong).is_err(), "{wrong}");
        }
    }
}
