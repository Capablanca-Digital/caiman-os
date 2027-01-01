//! auth/mod.rs -- JWT authentication, and what each role may do

pub mod local;
pub mod sources;
pub mod tokens;
pub mod users;

use axum::{
    http::{Request, StatusCode},
    middleware::Next,
    response::Response,
    Json,
};
use jsonwebtoken::{decode, encode, DecodingKey, EncodingKey, Header, Validation};
use serde::{Deserialize, Serialize};
use chrono::Utc;

const JWT_EXPIRY_HOURS: i64 = 24;

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Claims {
    pub sub:      String,
    pub role:     String,
    pub provider: String,
    /// The generation of the user when the session was opened: see
    /// [`users`]. Sessions from before there were generations carry none.
    #[serde(default)]
    pub gen:      u64,
    /// The tenant whose account this is: see [`crate::tenants`]. None for
    /// the provider's, which is everyone from before there were tenants.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant:   Option<String>,
    pub exp:      usize,
    pub iat:      usize,
}

#[derive(Debug, Deserialize)]
pub struct TokenRequest {
    pub username: String,
    pub password: String,
}

#[derive(Debug, Serialize)]
pub struct TokenResponse {
    pub token:    String,
    pub username: String,
    pub role:     String,
    pub expires:  String,
}

#[derive(Debug, Serialize)]
pub struct ErrResp { error: String }

/// Whoever holds this role may change anything.
pub const ROLE_ADMIN: &str = "admin";
/// How a session says it was given to root on the node itself, at the
/// door only root may open, and not for a password.
pub const PROVIDER_OF_THE_NODE: &str = "node";
/// Runs the machines and their disks; the platform under them is not theirs.
pub const ROLE_OPERATOR: &str = "operator";
/// Looks, and changes nothing.
pub const ROLE_VIEWER: &str = "viewer";

/// The demonstration has no users: anyone may look at it. Said once, by
/// `main`, before anything is served.
static OPEN_TO_LOOK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn anyone_may_look(open: bool) {
    OPEN_TO_LOOK.store(open, std::sync::atomic::Ordering::Relaxed);
}

fn open_to_look() -> bool {
    OPEN_TO_LOOK.load(std::sync::atomic::Ordering::Relaxed)
}

const SECRET_FILES: [&str; 2] = ["/root/caiman-jwt-secret.txt", "/etc/caiman/jwt-secret"];
const ADMIN_PASSWORD_FILE: &str = "/etc/caiman/admin-password";
const PBKDF2_ITERATIONS: u32 = 600_000;

// ---- the cluster's own ----------------------------------------------------------------
//
// A node alone signs sessions with its own key and checks the administrator
// password it was given. In a cluster both are the cluster's, kept in its
// record: a session opened on one node is good on every node, and so is the
// password. Whoever reaches the console through an address that moves from
// node to node must not be thrown out when it moves.

const KEY_IN_RECORD: &str = "auth/signing-key";
const PASSWORD_IN_RECORD: &str = "auth/admin-password";
/// The cluster's key as this node last knew it, so that a restarted API
/// honours sessions before it has read the record again.
const CLUSTER_KEY_FILE: &str = "/etc/caiman/cluster-signing-key";

#[derive(Default, Clone)]
struct OfTheCluster {
    key: Option<String>,
    password: Option<String>,
    /// The users, and the generation of the administrator's sessions: the
    /// cluster's, or this node's own when it is in no cluster.
    users: std::collections::HashMap<String, users::User>,
    admin_generation: u64,
    /// Where else a password is checked: see [`sources`].
    sources: std::collections::HashMap<String, sources::Source>,
    /// What programs come in with: see [`tokens`].
    tokens: std::collections::HashMap<String, tokens::Token>,
}

fn of_the_cluster() -> &'static std::sync::RwLock<OfTheCluster> {
    static KNOWN: std::sync::OnceLock<std::sync::RwLock<OfTheCluster>> = std::sync::OnceLock::new();
    KNOWN.get_or_init(|| {
        let key = std::fs::read_to_string(CLUSTER_KEY_FILE).ok().map(|k| k.trim().to_string()).filter(|k| !k.is_empty());
        let (mut users, mut admin_generation, mut sources, mut tokens) = (Default::default(), 0, Default::default(), Default::default());
        if !crate::cluster::is_member() {
            let own = users::read_file();
            users = own.users.into_iter().map(|u| (u.name.clone(), u)).collect();
            sources = own.sources.into_iter().map(|s| (s.name.clone(), s)).collect();
            tokens = own.tokens.into_iter().map(|t| (t.id.clone(), t)).collect();
            admin_generation = own.admin_generation;
        }
        std::sync::RwLock::new(OfTheCluster { key, password: None, users, admin_generation, sources, tokens })
    })
}

/// The keys a token may be signed with, the one to sign with first.
fn keys(cluster: Option<String>, own: String) -> Vec<String> {
    match cluster {
        Some(key) if key != own => vec![key, own],
        _ => vec![own],
    }
}

/// The stored password to check against: the cluster's if it has one.
fn password_to_check(cluster: Option<String>, own: Option<String>) -> Option<String> {
    cluster.or(own)
}

fn own_password() -> Option<String> {
    std::fs::read_to_string(ADMIN_PASSWORD_FILE).ok().map(|p| p.trim().to_string()).filter(|p| !p.is_empty())
}

/// Runs for the life of the API: keeps this node on the cluster's signing
/// key and administrator password.
pub async fn run() {
    use caiman_cluster::types::Command;
    use serde_json::json;
    loop {
        match crate::cluster::current().await {
            None => {
                let mut known = of_the_cluster().write().unwrap();
                // A node in no cluster has only its own. A key file left
                // from a cluster it was in is not used.
                if !crate::cluster::is_member() {
                    let own = users::read_file();
                    *known = OfTheCluster {
                        users: own.users.into_iter().map(|u| (u.name.clone(), u)).collect(),
                        sources: own.sources.into_iter().map(|s| (s.name.clone(), s)).collect(),
                        tokens: own.tokens.into_iter().map(|t| (t.id.clone(), t)).collect(),
                        admin_generation: own.admin_generation,
                        ..Default::default()
                    };
                }
            }
            Some(cluster) => {
                let text = |v: Option<serde_json::Value>| v.and_then(|v| v.as_str().map(str::to_string));
                let mut key = text(cluster.get(KEY_IN_RECORD).await);
                let mut password = text(cluster.get(PASSWORD_IN_RECORD).await);
                let mut admin_generation = cluster.get(users::ADMIN_GENERATION_IN_RECORD).await.and_then(|v| v.as_u64());
                let leads = cluster.status().leader == Some(cluster.id());
                // The users this node had before it was in a cluster: the
                // one that leads gives the cluster its own, once, and any
                // other puts its file aside. The cluster's are the users.
                let own = users::read_file();
                if leads {
                    let mut all_in = true;
                    for user in &own.users {
                        let put = Command::Swap { key: format!("{}{}", users::PREFIX, user.name), expect: None, value: Some(json!(user)) };
                        // Not applied: the cluster has one of that name already, and keeps it.
                        all_in &= cluster.write(put).await.is_ok();
                    }
                    for source in &own.sources {
                        let put = Command::Swap { key: format!("{}{}", sources::PREFIX, source.name), expect: None, value: Some(json!(source)) };
                        all_in &= cluster.write(put).await.is_ok();
                    }
                    for token in &own.tokens {
                        let put = Command::Swap { key: format!("{}{}", tokens::PREFIX, token.id), expect: None, value: Some(json!(token)) };
                        all_in &= cluster.write(put).await.is_ok();
                    }
                    if admin_generation.is_none() {
                        let put = Command::Swap { key: users::ADMIN_GENERATION_IN_RECORD.into(), expect: None, value: Some(json!(own.admin_generation)) };
                        if cluster.write(put).await.is_ok_and(|r| r.applied) {
                            admin_generation = Some(own.admin_generation);
                        } else {
                            all_in = false;
                        }
                    }
                    if all_in {
                        if !own.users.is_empty() {
                            crate::events::note(crate::events::Level::Info, None, "The users of this node are now the cluster's: they sign in on every node.");
                        }
                        users::put_file_aside();
                    }
                } else if cluster.status().leader.is_some() {
                    users::put_file_aside();
                }
                let mut of_the_record = users::from_record(cluster.list(users::PREFIX).await);
                of_the_record.extend(users::from_record(cluster.list(crate::tenants::USERS).await));
                let sources_of_the_record = sources::from_record(cluster.list(sources::PREFIX).await);
                let mut tokens_of_the_record = tokens::from_record(cluster.list(tokens::PREFIX).await);
                tokens_of_the_record.extend(tokens::from_record(cluster.list(crate::tenants::TOKENS).await));
                // The leader gives the cluster what it has, once. Only if
                // absent: two nodes that both think they lead cannot each
                // put theirs.
                if leads {
                    if key.is_none() {
                        let mine = get_secret();
                        let put = Command::Swap { key: KEY_IN_RECORD.into(), expect: None, value: Some(json!(mine)) };
                        if cluster.write(put).await.is_ok_and(|r| r.applied) {
                            key = Some(mine);
                            crate::events::note(
                                crate::events::Level::Info,
                                None,
                                "Sessions are now the cluster's: one opened on any node is good on every node.",
                            );
                        }
                    }
                    if password.is_none() {
                        if let Some(mine) = own_password() {
                            let put = Command::Swap { key: PASSWORD_IN_RECORD.into(), expect: None, value: Some(json!(mine)) };
                            if cluster.write(put).await.is_ok_and(|r| r.applied) {
                                password = Some(mine);
                                crate::events::note(
                                    crate::events::Level::Warn,
                                    None,
                                    "The administrator password of this node is now the cluster's: it is the one to use on every node. A node that had a different one no longer accepts it.",
                                );
                            }
                        }
                    }
                }
                let changed = {
                    let mut known = of_the_cluster().write().unwrap();
                    let changed = known.key != key && key.is_some();
                    // The record as this node has it is the truth; a key it
                    // has not received yet does not erase the one it knew.
                    if key.is_some() {
                        known.key = key.clone();
                    }
                    known.password = password;
                    known.users = of_the_record;
                    known.sources = sources_of_the_record;
                    known.tokens = tokens_of_the_record;
                    if let Some(generation) = admin_generation {
                        known.admin_generation = generation;
                    }
                    changed
                };
                if changed {
                    if let Some(key) = &key {
                        if let Err(e) = write_private(CLUSTER_KEY_FILE, key) {
                            tracing::warn!("could not save the cluster's signing key to {CLUSTER_KEY_FILE}: {e}");
                        }
                    }
                }
            }
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
}

#[derive(Debug, Deserialize)]
pub struct NewPassword {
    pub password: String,
}

fn refuse(status: StatusCode, why: &str) -> (StatusCode, Json<ErrResp>) {
    (status, Json(ErrResp { error: why.into() }))
}

/// `PUT /api/auth/admin-password` -- an administrator sets the password.
/// In a cluster it is the cluster's and holds on every node.
///
/// The administrator's open sessions end. If it is the administrator who
/// asks, the answer carries a new one.
pub async fn set_admin_password(
    axum::Extension(me): axum::Extension<Claims>,
    Json(new): Json<NewPassword>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ErrResp>)> {
    use caiman_cluster::types::Command;
    if new.password.chars().count() < 12 {
        return Err(refuse(StatusCode::BAD_REQUEST, "the administrator password must be at least 12 characters"));
    }
    let password = new.password;
    let hash = tokio::task::spawn_blocking(move || hash_password(&password))
        .await
        .map_err(|_| refuse(StatusCode::INTERNAL_SERVER_ERROR, "the password could not be stored"))?;
    match crate::cluster::current().await {
        Some(cluster) => {
            cluster
                .write(Command::Put { key: PASSWORD_IN_RECORD.into(), value: serde_json::json!(hash) })
                .await
                .map_err(|e| refuse(StatusCode::SERVICE_UNAVAILABLE, &format!("the cluster cannot be changed right now: {e:#}")))?;
            of_the_cluster().write().unwrap().password = Some(hash);
            crate::events::note(crate::events::Level::Info, None, format!("{} changed the administrator password of the cluster.", me.sub));
            Ok(Json(with_a_new_session(&me, "on every node of the cluster").await?))
        }
        None => {
            write_private(ADMIN_PASSWORD_FILE, &hash).map_err(|e| refuse(StatusCode::INTERNAL_SERVER_ERROR, &format!("the password could not be saved: {e}")))?;
            Ok(Json(with_a_new_session(&me, "on this node").await?))
        }
    }
}

/// The answer to a change of the administrator password: the sessions the
/// administrator had are over, and whoever made the change, if it was the
/// administrator, is given one that is not.
async fn with_a_new_session(me: &Claims, holds: &str) -> Result<serde_json::Value, (StatusCode, Json<ErrResp>)> {
    let generation = users::end_administrator_sessions().await?;
    let mut answer = serde_json::json!({ "changed": true, "holds": holds });
    if is_admin_name(&me.sub) {
        let Json(session) = make_token(&me.sub, ROLE_ADMIN, &me.provider, generation)?;
        answer["token"] = serde_json::json!(session.token);
        answer["expires"] = serde_json::json!(session.expires);
    }
    Ok(answer)
}

/// The key tokens are signed with: from the environment, from a file, or,
/// the first time, generated and saved. There is no built-in default: a key
/// that ships in the source lets anyone mint an administrator token.
pub fn get_secret() -> String {
    static SECRET: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    SECRET.get_or_init(|| {
        if let Ok(s) = std::env::var("CAIMAN_JWT_SECRET") {
            if !s.trim().is_empty() {
                return s.trim().to_string();
            }
        }
        for path in SECRET_FILES {
            if let Ok(s) = std::fs::read_to_string(path) {
                if !s.trim().is_empty() {
                    return s.trim().to_string();
                }
            }
        }
        use rand::RngCore;
        let mut key = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut key);
        let secret: String = key.iter().map(|b| format!("{b:02x}")).collect();
        let path = SECRET_FILES[1];
        match write_private(path, &secret) {
            Ok(()) => tracing::info!("generated a new token signing key in {path}"),
            // Still safe, but tokens stop working when the process restarts.
            Err(e) => tracing::warn!("could not save the token signing key to {path}: {e}"),
        }
        secret
    }).clone()
}

fn write_private(path: &str, content: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    if let Some(dir) = std::path::Path::new(path).parent() {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
    f.write_all(content.as_bytes())
}

/// `pbkdf2-sha256$<iterations>$<salt>$<hash>`, the last two in base64.
pub fn hash_password(password: &str) -> String {
    use base64::Engine;
    use rand::RngCore;
    let mut salt = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut salt);
    let mut out = [0u8; 32];
    ring::pbkdf2::derive(
        ring::pbkdf2::PBKDF2_HMAC_SHA256,
        std::num::NonZeroU32::new(PBKDF2_ITERATIONS).unwrap(),
        &salt,
        password.as_bytes(),
        &mut out,
    );
    let b64 = base64::engine::general_purpose::STANDARD_NO_PAD;
    format!("pbkdf2-sha256${PBKDF2_ITERATIONS}${}${}", b64.encode(salt), b64.encode(out))
}

/// Constant-time check of `password` against a stored hash. Anything that
/// does not parse as one of our hashes matches nothing.
pub fn verify_password(stored: &str, password: &str) -> bool {
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD_NO_PAD;
    let parts: Vec<&str> = stored.trim().split('$').collect();
    let [scheme, iterations, salt, hash] = parts[..] else { return false };
    let (Ok(iterations), Ok(salt), Ok(hash)) = (iterations.parse::<u32>(), b64.decode(salt), b64.decode(hash)) else {
        return false;
    };
    let Some(iterations) = std::num::NonZeroU32::new(iterations) else { return false };
    scheme == "pbkdf2-sha256"
        && ring::pbkdf2::verify(ring::pbkdf2::PBKDF2_HMAC_SHA256, iterations, &salt, password.as_bytes(), &hash).is_ok()
}

/// `caiman-api set-admin-password`: read a password from standard input and
/// store its hash. Run on the host, as root.
pub fn set_admin_password_from_stdin() -> std::io::Result<()> {
    let mut password = String::new();
    std::io::stdin().read_line(&mut password)?;
    let password = password.trim_end_matches(['\n', '\r']);
    if password.chars().count() < 12 {
        return Err(std::io::Error::other("the administrator password must be at least 12 characters"));
    }
    // Through the API running here, if there is one: in a cluster the
    // password is the cluster's, and only the API can put it there.
    let api = std::env::var("CAIMAN_API").unwrap_or_else(|_| "http://127.0.0.1:8765".into());
    let through_the_api = (|| -> Result<String, String> {
        let http = reqwest::blocking::Client::builder().timeout(std::time::Duration::from_secs(30)).build().map_err(|e| e.to_string())?;
        let token = local::session()?;
        let answer = http
            .put(format!("{api}/api/auth/admin-password"))
            .bearer_auth(&token)
            .json(&serde_json::json!({ "password": password }))
            .send()
            .map_err(|e| e.to_string())?;
        let ok = answer.status().is_success();
        let body: serde_json::Value = answer.json().unwrap_or_default();
        if ok {
            Ok(body["holds"].as_str().unwrap_or("on this node").to_string())
        } else {
            Err(body["error"].as_str().unwrap_or("the API refused").to_string())
        }
    })();
    match through_the_api {
        Ok(holds) if holds != "on this node" => {
            println!("administrator password changed; it holds {holds}");
            Ok(())
        }
        Ok(_) => {
            println!("administrator password saved to {ADMIN_PASSWORD_FILE}");
            Ok(())
        }
        // No API running here: this node is being set up. Its own file.
        Err(why) if why == "not running" => {
            write_private(ADMIN_PASSWORD_FILE, &hash_password(password))?;
            println!("administrator password saved to {ADMIN_PASSWORD_FILE}");
            Ok(())
        }
        Err(why) => Err(std::io::Error::other(format!("the password was not changed: {why}"))),
    }
}

fn admin_password_matches(password: &str) -> bool {
    let of_cluster = of_the_cluster().read().unwrap().password.clone();
    match password_to_check(of_cluster, own_password()) {
        Some(stored) => verify_password(&stored, password),
        // No password set: nobody logs in as administrator over the network.
        None => false,
    }
}

fn make_token(username: &str, role: &str, provider: &str, gen: u64)
    -> Result<Json<TokenResponse>, (StatusCode, Json<ErrResp>)>
{
    let secret = keys(of_the_cluster().read().unwrap().key.clone(), get_secret()).remove(0);
    let now = Utc::now();
    let exp = now + chrono::Duration::hours(JWT_EXPIRY_HOURS);
    let claims = Claims {
        sub:      username.to_string(),
        role:     role.to_string(),
        provider: provider.to_string(),
        gen,
        // A name says its tenant: nobody of the provider has an `@`.
        tenant:   crate::tenants::of_name(username).map(str::to_string),
        iat:      now.timestamp() as usize,
        exp:      exp.timestamp() as usize,
    };
    let token = encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(secret.as_bytes()),
    ).map_err(|_| (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(ErrResp { error: "Token generation failed".into() }),
    ))?;
    Ok(Json(TokenResponse {
        token,
        username: username.to_string(),
        role: role.to_string(),
        expires: exp.to_rfc3339(),
    }))
}

fn is_admin_name(username: &str) -> bool {
    username == "root" || username == "admin"
}

/// The administrator's session that root on this node is given at the
/// door of the node itself (`local`).
pub(crate) fn session_of_the_node() -> Result<Json<TokenResponse>, (StatusCode, Json<ErrResp>)> {
    let generation = of_the_cluster().read().unwrap().admin_generation;
    make_token("admin", ROLE_ADMIN, PROVIDER_OF_THE_NODE, generation)
}

/// POST /auth/bootstrap -- a token without credentials.
///
/// Over the network there is none, and the node's own loopback is the
/// network too: any account of the node and anything forwarded to it come
/// from there. Root on the node asks at the door of the node itself
/// (`local`). Only the demonstration, which has no users, lets anyone look.
pub async fn bootstrap_token() -> Result<Json<TokenResponse>, (StatusCode, Json<ErrResp>)> {
    if open_to_look() {
        make_token("guest", ROLE_VIEWER, "anonymous", 0)
    } else {
        Err(refuse(StatusCode::UNAUTHORIZED, "Sign in with a user name and a password. Root on the node itself comes in with the command line, with no password"))
    }
}

/// POST /auth/token -- log in.
///
/// The administrator names need the administrator password, a user needs
/// their own, and a name that is neither gets nothing.
pub async fn generate_token(
    from: Option<axum::extract::ConnectInfo<std::net::SocketAddr>>,
    Json(req): Json<TokenRequest>,
) -> Result<Json<TokenResponse>, (StatusCode, Json<ErrResp>)> {
    let who = req.username.clone();
    let answer = sign_in(Json(req)).await;
    // Every sign-in is in the audit, and every try that was sent away.
    let from = from.map(|from| from.0);
    match &answer {
        Ok(session) => crate::audit::sign_in(from, &who, verify_token(&session.token).ok().as_ref(), StatusCode::OK, None),
        Err((status, why)) => crate::audit::sign_in(from, &who, None, *status, Some(&why.error)),
    }
    answer
}

async fn sign_in(
    Json(req): Json<TokenRequest>,
) -> Result<Json<TokenResponse>, (StatusCode, Json<ErrResp>)> {
    let wrong = || refuse(StatusCode::UNAUTHORIZED, "Invalid credentials");
    if open_to_look() && !is_admin_name(&req.username) {
        return make_token(&req.username, ROLE_VIEWER, "anonymous", 0);
    }
    if let Some(wait) = users::must_wait(&req.username) {
        return Err(refuse(StatusCode::TOO_MANY_REQUESTS, &format!("Too many wrong passwords for that name: wait {wait} seconds")));
    }
    if !is_admin_name(&req.username) {
        let user = users::find(&req.username);
        // A user kept here is checked here and nowhere else. Anyone else
        // may be someone a source knows.
        if user.as_ref().is_none_or(|u| u.source.is_some()) && sources::any() && crate::tenants::of_name(&req.username).is_none() {
            if let Some(answer) = sources::sign_in(&req.username, &req.password).await {
                let user = answer?;
                let through = format!("source:{}", user.source.as_deref().unwrap_or_default());
                let session = make_token(&user.name, &user.role, &through, user.generation)?;
                users::signed_in(user);
                return Ok(session);
            }
        }
        if !users::password_is_of(user.clone(), req.password.clone()).await {
            users::wrong_password(&req.username);
            return Err(wrong());
        }
        users::right_password(&req.username);
        // Only someone with the right password is told.
        let user = user.filter(|u| u.active).ok_or_else(|| refuse(StatusCode::FORBIDDEN, "This user is disabled: an administrator can enable it again"))?;
        if user.tenant.as_deref().is_some_and(|tenant| !crate::tenants::is_open(tenant)) {
            return Err(refuse(StatusCode::FORBIDDEN, "The tenant of this user is switched off: the provider can switch it on again"));
        }
        let session = make_token(&user.name, &user.role, "user", user.generation)?;
        users::signed_in(user);
        return Ok(session);
    }
    // Hashing is deliberately slow; keep it off the async workers.
    let password = req.password.clone();
    let ok = tokio::task::spawn_blocking(move || admin_password_matches(&password)).await.unwrap_or(false);
    if !ok {
        users::wrong_password(&req.username);
        return Err(wrong());
    }
    users::right_password(&req.username);
    let generation = of_the_cluster().read().unwrap().admin_generation;
    make_token(&req.username, ROLE_ADMIN, "local", generation)
}

/// What an operator may change: the machines, their disks and volumes, and
/// what is brought in to become a machine. Everything else that changes
/// something is the administrator's, so a route that is added belongs to
/// the administrator until it is named here.
fn is_the_operator_s(path: &str) -> bool {
    let under = |root: &str| path == root || path.strip_prefix(root).is_some_and(|rest| rest.starts_with('/'));
    // Marking an alert as seen changes nothing that runs: whoever is on
    // watch does it. The rules stay the administrator's.
    // A backup is read again, or made a new machine of, by whoever runs
    // machines. Where backups go, and deleting one, stay the administrator's.
    let of_a_backup = path.strip_prefix("/api/backups/").is_some_and(|rest| !rest.starts_with("stores") && !rest.starts_with("plans") && (rest.ends_with("/verify") || rest.ends_with("/restore") || rest.ends_with("/copy") || rest.starts_with("running/")));
    under("/api/vms") || under("/api/arrivals") || under("/api/volumes") || under("/api/imports") || under("/api/import") || path == "/api/alerts/seen" || of_a_backup
}

/// What a token of `role` may do with `method` on `path`.
pub fn is_allowed(role: &str, method: &axum::http::Method, path: &str) -> bool {
    use axum::http::Method;
    if role == ROLE_ADMIN {
        return true;
    }
    // Anyone who is in may ask who they are and change their own password.
    if path == "/api/auth/me" || (path == "/api/auth/password" && *method == Method::PUT) {
        return true;
    }
    // Who the users are is the administrator's to see, and the join token
    // is the cluster's secret.
    // The audit says who did what, and from where: an administrator reads it.
    // And what the services of a node said: paths and the node's own trouble are in it.
    if path == "/api/audit" || path.starts_with("/api/audit/") || path == "/api/logs" {
        return false;
    }
    // Which clusters this one is linked with, and what each grants.
    if path == "/api/links" || path.starts_with("/api/links/") {
        return false;
    }
    if path == "/api/users" || path.starts_with("/api/users/") || path == "/api/cluster/token" || path.starts_with("/api/auth/sources") || path.starts_with("/api/auth/tokens") {
        return false;
    }
    // What a card carries is what a machine says to others: writing it
    // down, reading what was written, and copying it to another machine
    // are the administrator's. So is a trunk, which reaches several
    // networks at once and stays out of the machines' firewall.
    if path.starts_with("/api/vms/") && (path.ends_with("/capture") || path.ends_with("/capture/file") || path.ends_with("/mirror") || path.ends_with("/nics/trunk")) {
        return false;
    }
    let reads = matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
    if role == ROLE_OPERATOR {
        return reads || is_the_operator_s(path);
    }
    // Read-only, and any role this build does not know: look, do not
    // touch. A VM's console output can hold secrets, so it is not part of
    // what a viewer sees. Nor what is waiting to be imported: file names
    // and errors there describe systems that are not this one.
    reads && !path.contains("/console") && !path.starts_with("/api/imports")
}

/// Why `role` was refused, in words for whoever holds it.
fn refusal_for(role: &str) -> &'static str {
    if role == ROLE_OPERATOR {
        "This account runs machines and their disks; this is for an administrator"
    } else {
        "This account is read-only"
    }
}

pub fn verify_token(token: &str) -> Result<Claims, jsonwebtoken::errors::Error> {
    // The cluster's key, and this node's own for sessions it opened before
    // it had the cluster's.
    let mut last = None;
    for key in keys(of_the_cluster().read().unwrap().key.clone(), get_secret()) {
        match decode::<Claims>(token, &DecodingKey::from_secret(key.as_bytes()), &Validation::default()) {
            Ok(decoded) => return Ok(decoded.claims),
            Err(e) => last = Some(e),
        }
    }
    Err(last.expect("there is always this node's own key"))
}

/// Whose session `token` is, if it is one that still holds: well signed,
/// not expired, and of a user who is still what the session says.
pub fn session_of(token: &str) -> Option<Claims> {
    // What a program comes in with is no session, and is checked as what it is.
    if tokens::looks_like_one(token) {
        return tokens::session_of(token);
    }
    let claims = verify_token(token).ok()?;
    if open_to_look() {
        return Some(claims);
    }
    if claims.tenant.as_deref().is_some_and(|tenant| !crate::tenants::is_open(tenant)) {
        return None;
    }
    let known = of_the_cluster().read().unwrap();
    users::still_good(&claims, &known.users, known.admin_generation).then_some(claims)
}

const NO_SESSION: &str = "Missing or invalid token";

// Axum middleware
pub async fn require_auth(
    mut req: Request<axum::body::Body>,
    next: Next,
) -> Result<Response, (StatusCode, Json<ErrResp>)> {
    // The audit is written here, at the one door every request passes.
    let asked = crate::audit::Asked::of(&req);
    let err = || {
        asked.unknown(NO_SESSION);
        (StatusCode::UNAUTHORIZED, Json(ErrResp { error: NO_SESSION.into() }))
    };
    let auth = req
        .headers()
        .get("Authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or_else(err)?;

    let claims = if tokens::looks_like_one(auth) { tokens::asked_with(auth).await.ok_or_else(err)? } else { session_of(auth).ok_or_else(err)? };
    // By its name too, which a refusal says as well as a deletion.
    let asked = asked.named().await;
    // What is asked of a linked cluster through this one is judged here
    // as what it is there; that cluster judges it again.
    let path = crate::passes::beyond(req.uri().path()).to_string();
    if claims.provider == tokens::PROVIDER && tokens::is_kept_from(&path) {
        asked.refused(&claims, tokens::KEPT_FROM);
        return Err((StatusCode::FORBIDDEN, Json(ErrResp { error: tokens::KEPT_FROM.into() })));
    }
    // Within which tenant, if within one: the account's own, or the one
    // an account of the provider names.
    let scope = match crate::tenants::scope_of(&claims, req.headers()) {
        Ok(scope) => scope,
        Err((status, why)) => {
            asked.refused(&claims, &why);
            return Err((status, Json(ErrResp { error: why })));
        }
    };
    // An account of a tenant asks only for what is answered tenant by
    // tenant, before its role is looked at: its administrator is the
    // tenant's, not the cluster's.
    if let Some(why) = scope.as_ref().filter(|scope| scope.own).and_then(|_| crate::tenants::is_theirs(req.method(), &path).err()) {
        asked.refused(&claims, why);
        return Err((StatusCode::FORBIDDEN, Json(ErrResp { error: why.into() })));
    }
    if !is_allowed(&claims.role, req.method(), &path) {
        asked.refused(&claims, refusal_for(&claims.role));
        return Err((
            StatusCode::FORBIDDEN,
            Json(ErrResp { error: refusal_for(&claims.role).into() }),
        ));
    }
    // What the path names is the tenant's, or it is not there at all.
    if let Some(scope) = &scope {
        if !crate::tenants::holds(&scope.name, &path).await {
            const NOT_THERE: &str = "not found";
            asked.refused(&claims, NOT_THERE);
            return Err((StatusCode::NOT_FOUND, Json(ErrResp { error: NOT_THERE.into() })));
        }
    }
    let who = claims.sub.clone();
    req.extensions_mut().insert(claims.clone());
    // What is noted while this is answered says who asked for it, and
    // what is listed or made is of the tenant it is asked within.
    let answer = crate::tenants::inside(scope, crate::events::asked_by(who, async {
        let answer = next.run(req).await;
        crate::tenants::answered(&path, answer).await
    }))
    .await;
    Ok(asked.answered(&claims, answer).await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Method;

    #[test]
    fn a_password_verifies_only_against_its_own_hash() {
        let stored = hash_password("correct horse battery");
        assert!(stored.starts_with("pbkdf2-sha256$600000$"));
        assert!(verify_password(&stored, "correct horse battery"));
        assert!(!verify_password(&stored, "correct horse batterz"));
        assert!(!verify_password(&stored, ""));
        // Two hashes of one password differ: each has its own salt.
        assert_ne!(stored, hash_password("correct horse battery"));
    }

    #[test]
    fn in_a_cluster_the_cluster_s_key_signs_and_the_node_s_own_still_reads() {
        assert_eq!(keys(None, "own".into()), ["own"]);
        assert_eq!(keys(Some("cluster".into()), "own".into()), ["cluster", "own"]);
        // The node whose key became the cluster's has one key, not two.
        assert_eq!(keys(Some("own".into()), "own".into()), ["own"]);
    }

    #[test]
    fn the_cluster_s_password_replaces_the_node_s() {
        assert_eq!(password_to_check(None, None), None);
        assert_eq!(password_to_check(None, Some("node".into())).as_deref(), Some("node"));
        assert_eq!(password_to_check(Some("cluster".into()), Some("node".into())).as_deref(), Some("cluster"));
        assert_eq!(password_to_check(Some("cluster".into()), None).as_deref(), Some("cluster"));
    }

    #[test]
    fn malformed_stored_hashes_match_nothing() {
        for stored in ["", "plaintext", "pbkdf2-sha256$0$AAAA$AAAA", "md5$1$AAAA$AAAA", "pbkdf2-sha256$x$y$z", "a$b$c$d$e"] {
            assert!(!verify_password(stored, "anything"), "{stored:?}");
            assert!(!verify_password(stored, ""), "{stored:?}");
        }
    }

    #[test]
    fn viewers_read_and_administrators_do_everything() {
        assert!(is_allowed(ROLE_ADMIN, &Method::DELETE, "/api/vms/vm-1"));
        // A trunk reaches several networks at once and stays out of the
        // machines' firewall: the administrator's to give. An ordinary
        // card is the operator's too.
        assert!(is_allowed(ROLE_ADMIN, &Method::POST, "/api/vms/vm-1/nics/trunk"));
        assert!(!is_allowed(ROLE_OPERATOR, &Method::POST, "/api/vms/vm-1/nics/trunk"));
        assert!(is_allowed(ROLE_OPERATOR, &Method::POST, "/api/vms/vm-1/nics"));
        assert!(is_allowed(ROLE_ADMIN, &Method::GET, "/api/vms/vm-1/console"));
        assert!(is_allowed(ROLE_VIEWER, &Method::GET, "/api/vms"));
        assert!(is_allowed(ROLE_VIEWER, &Method::GET, "/api/cluster"));
        for method in [Method::POST, Method::DELETE, Method::PUT, Method::PATCH] {
            assert!(!is_allowed(ROLE_VIEWER, &method, "/api/vms"), "{method}");
        }
        assert!(!is_allowed(ROLE_VIEWER, &Method::GET, "/api/vms/vm-1/console"));
        assert!(!is_allowed(ROLE_VIEWER, &Method::GET, "/api/vms/vm-1/console/ws"));
        // A machine's screen is as much its console as the serial one.
        assert!(!is_allowed(ROLE_VIEWER, &Method::GET, "/api/vms/vm-1/console/screen"));
        assert!(is_allowed(ROLE_OPERATOR, &Method::GET, "/api/vms/vm-1/console/screen"));
        // And typing on it is for whoever may look at it.
        assert!(!is_allowed(ROLE_VIEWER, &Method::POST, "/api/vms/vm-1/console/input"));
        assert!(is_allowed(ROLE_OPERATOR, &Method::POST, "/api/vms/vm-1/console/input"));
        assert!(!is_allowed(ROLE_VIEWER, &Method::GET, "/api/imports"));
        assert!(!is_allowed(ROLE_VIEWER, &Method::GET, "/api/imports/files"));
        assert!(is_allowed(ROLE_ADMIN, &Method::POST, "/api/imports"));
        // Roles this build does not know read only.
        // The audit is the administrator's to read, and nobody's to change.
        for role in [ROLE_OPERATOR, ROLE_VIEWER, "auditor"] {
            assert!(!is_allowed(role, &Method::GET, "/api/audit") && !is_allowed(role, &Method::GET, "/api/audit/verify"), "{role}");
            assert!(!is_allowed(role, &Method::GET, "/api/logs"), "{role}");
        }
        assert!(is_allowed(ROLE_ADMIN, &Method::GET, "/api/audit"));
        assert!(!is_allowed("auditor", &Method::POST, "/api/vms"));
        assert!(is_allowed("auditor", &Method::GET, "/api/vms"));
        assert!(!is_allowed("auditor", &Method::GET, "/api/vms/vm-1/console"));
    }

    /// Every route of the API that changes something, and whose it is. One
    /// that is added to `main` and not here is the administrator's.
    #[test]
    fn the_operator_runs_machines_and_the_platform_is_the_administrator_s() {
        let post = Method::POST;
        let put = Method::PUT;
        let delete = Method::DELETE;
        let operator: &[(&Method, &str)] = &[
            (&post, "/api/vms"),
            (&put, "/api/vms/vm-1"),
            (&delete, "/api/vms/vm-1"),
            (&post, "/api/vms/vm-1/start"),
            (&post, "/api/vms/vm-1/stop"),
            (&post, "/api/vms/vm-1/reboot"),
            (&post, "/api/vms/vm-1/reset"),
            (&post, "/api/vms/vm-1/pause"),
            (&post, "/api/vms/vm-1/continue"),
            (&post, "/api/vms/vm-1/clone"),
            (&post, "/api/vms/vm-1/suspend"),
            (&post, "/api/vms/vm-1/force-stop"),
            (&post, "/api/vms/vm-1/move"),
            (&post, "/api/vms/vm-1/migrate"),
            (&post, "/api/vms/vm-1/disks"),
            (&delete, "/api/vms/vm-1/disks/vdb"),
            (&post, "/api/vms/vm-1/nics"),
            (&delete, "/api/vms/vm-1/nics/1"),
            (&put, "/api/vms/vm-1/placement"),
            (&post, "/api/volumes"),
            (&delete, "/api/volumes/vol-1"),
            (&post, "/api/volumes/vol-1/attach"),
            (&post, "/api/volumes/vol-1/detach"),
            (&post, "/api/imports"),
            (&post, "/api/import/discover"),
            (&post, "/api/import/vm"),
            // A backup taken, read again, or made a new machine of.
            (&post, "/api/vms/vm-1/backups"),
            (&post, "/api/backups/bk-1/verify"),
            (&post, "/api/backups/bk-1/restore"),
            (&post, "/api/backups/bk-1/copy"),
            (&delete, "/api/backups/running/job-1"),
        ];
        let administrator: &[(&Method, &str)] = &[
            (&post, "/api/nodes/nodo-1/drain"),
            (&post, "/api/nodes/nodo-1/drain/stop"),
            (&post, "/api/nodes/nodo-1/resume"),
            (&post, "/api/nodes/nodo-1/bridge"),
            (&post, "/api/nodes/nodo-1/bridge/keep"),
            (&post, "/api/nodes/nodo-1/bridge/back"),
            (&post, "/api/nodes/nodo-1/bond"),
            (&post, "/api/nodes/nodo-1/mtu"),
            (&post, "/api/nodes/nodo-1/restart"),
            (&post, "/api/nodes/nodo-1/shutdown"),
            (&delete, "/api/nodes/nodo-1"),
            (&post, "/api/stores"),
            (&delete, "/api/stores/st-1"),
            (&post, "/api/san/targets"),
            (&delete, "/api/san/targets/t-1"),
            (&post, "/api/san/rescan"),
            (&put, "/api/cluster/timing"),
            (&put, "/api/cluster/identity"),
            (&put, "/api/cluster/encryption"),
            (&post, "/api/links"),
            (&post, "/api/links/invitation"),
            (&put, "/api/links/cl-1"),
            (&delete, "/api/links/cl-1"),
            (&post, "/api/links/cl-1/refresh"),
            (&post, "/api/networks"),
            (&delete, "/api/networks/lan"),
            (&post, "/api/networks/lan/check"),
            (&post, "/api/firewall/groups"),
            (&delete, "/api/firewall/groups/web"),
            (&put, "/api/firewall/groups/web"),
            (&post, "/api/firewall/groups/web/rules"),
            (&put, "/api/firewall/groups/web/rules"),
            (&delete, "/api/firewall/groups/web/rules/r-1"),
            (&put, "/api/firewall/machines/vm-1"),
            (&put, "/api/cluster/security"),
            (&put, "/api/drs"),
            (&post, "/api/drs/apply"),
            (&post, "/api/images/debian-12.img/share"),
            (&post, "/api/backups/bk-1/lock"),
            (&put, "/api/cluster/address"),
            (&put, "/api/auth/admin-password"),
            (&post, "/api/cluster/init"),
            (&post, "/api/cluster/join"),
            (&post, "/api/users"),
            (&put, "/api/users/ana"),
            (&put, "/api/users/ana/password"),
            (&delete, "/api/users/ana"),
            // The rules of the alerts; marking one as seen is the operator's too.
            (&post, "/api/alerts/rules"),
            (&put, "/api/alerts/rules/node-cpu"),
            (&delete, "/api/alerts/rules/a-1"),
            (&post, "/api/alerts/seenx"),
            // Where alerts are told outside, and trying it.
            (&put, "/api/alerts/notice"),
            (&delete, "/api/alerts/notice"),
            (&post, "/api/alerts/notice/test"),
            // Where backups go, and deleting one.
            (&post, "/api/backups/stores"),
            (&delete, "/api/backups/stores/bs-1"),
            (&delete, "/api/backups/bk-1"),
            (&post, "/api/backups/stores/verify"),
            (&post, "/api/backups/stores/x/restore"),
            // Putting a backup over its machine loses what the disks hold;
            // protecting one, the plans, and cleaning a store.
            (&post, "/api/backups/bk-1/restore-over"),
            (&put, "/api/backups/bk-1"),
            (&post, "/api/backups/plans"),
            (&put, "/api/backups/plans/restore"),
            (&post, "/api/backups/plans/bp-1/run"),
            (&post, "/api/backups/stores/bs-1/clean"),
            // Something like a machine's route that is not one.
            (&post, "/api/vmsx"),
            (&post, "/api/importsomething"),
        ];
        for (method, path) in operator {
            assert!(is_allowed(ROLE_OPERATOR, method, path), "operator {method} {path}");
            assert!(!is_allowed(ROLE_VIEWER, method, path), "viewer {method} {path}");
            assert!(is_allowed(ROLE_ADMIN, method, path), "admin {method} {path}");
        }
        for (method, path) in administrator {
            assert!(!is_allowed(ROLE_OPERATOR, method, path), "operator {method} {path}");
            assert!(!is_allowed(ROLE_VIEWER, method, path), "viewer {method} {path}");
            assert!(is_allowed(ROLE_ADMIN, method, path), "admin {method} {path}");
        }
        // The operator sees what the viewer does, and the consoles and
        // what is waiting to be imported besides.
        for path in ["/api/vms", "/api/nodes", "/api/stores", "/api/san/luns", "/api/events", "/api/vms/vm-1/console", "/api/imports", "/api/imports/files"] {
            assert!(is_allowed(ROLE_OPERATOR, &Method::GET, path), "{path}");
        }
    }

    #[test]
    fn who_the_users_are_is_for_the_administrator_and_one_s_own_account_for_anyone() {
        for role in [ROLE_OPERATOR, ROLE_VIEWER] {
            assert!(!is_allowed(role, &Method::GET, "/api/users"), "{role}");
            assert!(!is_allowed(role, &Method::GET, "/api/users/ana"), "{role}");
            assert!(!is_allowed(role, &Method::GET, "/api/cluster/token"), "{role}");
            // Where passwords are checked, and with which account.
            assert!(!is_allowed(role, &Method::GET, "/api/auth/sources"), "{role}");
            assert!(!is_allowed(role, &Method::GET, "/api/auth/tokens"), "{role}");
            assert!(!is_allowed(role, &Method::POST, "/api/auth/tokens"), "{role}");
            assert!(!is_allowed(role, &Method::POST, "/api/auth/sources/office/test"), "{role}");
            assert!(is_allowed(role, &Method::GET, "/api/auth/me"), "{role}");
            assert!(is_allowed(role, &Method::PUT, "/api/auth/password"), "{role}");
            assert!(!is_allowed(role, &Method::PUT, "/api/auth/admin-password"), "{role}");
        }
        assert!(is_allowed(ROLE_ADMIN, &Method::GET, "/api/users"));
    }

    #[tokio::test]
    async fn the_network_gives_no_session_without_credentials() {
        // Loopback is the network too: who is on the node asks at its door.
        if !open_to_look() {
            let (status, _) = bootstrap_token().await.err().expect("no session");
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }
    }

    #[test]
    fn only_the_administrator_names_ask_for_the_password() {
        assert!(is_admin_name("admin") && is_admin_name("root"));
        assert!(!is_admin_name("guest") && !is_admin_name("Admin ") && !is_admin_name(""));
    }
}
