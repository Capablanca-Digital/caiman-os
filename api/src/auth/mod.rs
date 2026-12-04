//! auth/mod.rs -- JWT authentication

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

/// Whoever holds this role may change things. Anything else reads only.
pub const ROLE_ADMIN: &str = "admin";
pub const ROLE_VIEWER: &str = "viewer";

const SECRET_FILES: [&str; 2] = ["/root/caiman-jwt-secret.txt", "/etc/caiman/jwt-secret"];
const ADMIN_PASSWORD_FILE: &str = "/etc/caiman/admin-password";
const PBKDF2_ITERATIONS: u32 = 600_000;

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
    write_private(ADMIN_PASSWORD_FILE, &hash_password(password))?;
    println!("administrator password saved to {ADMIN_PASSWORD_FILE}");
    Ok(())
}

fn admin_password_matches(password: &str) -> bool {
    match std::fs::read_to_string(ADMIN_PASSWORD_FILE) {
        Ok(stored) => verify_password(&stored, password),
        // No password set: nobody logs in as administrator over the network.
        Err(_) => false,
    }
}

fn make_token(username: &str, role: &str, provider: &str)
    -> Result<Json<TokenResponse>, (StatusCode, Json<ErrResp>)>
{
    let secret = get_secret();
    let now = Utc::now();
    let exp = now + chrono::Duration::hours(JWT_EXPIRY_HOURS);
    let claims = Claims {
        sub:      username.to_string(),
        role:     role.to_string(),
        provider: provider.to_string(),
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

/// A request made on the host itself. A reverse proxy on the same machine
/// also connects from loopback, on behalf of anyone: a request that carries
/// a forwarding header came through one and is not local.
fn is_local_caller(peer: &std::net::SocketAddr, headers: &axum::http::HeaderMap) -> bool {
    const FORWARDING: [&str; 4] = ["x-forwarded-for", "x-real-ip", "forwarded", "x-forwarded-host"];
    peer.ip().is_loopback() && !FORWARDING.iter().any(|h| headers.contains_key(*h))
}

/// POST /auth/bootstrap -- a token without credentials.
///
/// From the host itself (loopback) it is an administrator token, which is
/// how local tooling and first-time setup get in. From anywhere else it is
/// read-only.
pub async fn bootstrap_token(
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    headers: axum::http::HeaderMap,
) -> Result<Json<TokenResponse>, (StatusCode, Json<ErrResp>)> {
    if is_local_caller(&peer, &headers) {
        make_token("admin", ROLE_ADMIN, "local")
    } else {
        make_token("guest", ROLE_VIEWER, "anonymous")
    }
}

/// POST /auth/token -- log in.
///
/// The administrator names need the administrator password. Any other name
/// gets a read-only token: the console is open to look at, not to operate.
pub async fn generate_token(
    Json(req): Json<TokenRequest>,
) -> Result<Json<TokenResponse>, (StatusCode, Json<ErrResp>)> {
    if !is_admin_name(&req.username) {
        return make_token(&req.username, ROLE_VIEWER, "anonymous");
    }
    // Hashing is deliberately slow; keep it off the async workers.
    let password = req.password.clone();
    let ok = tokio::task::spawn_blocking(move || admin_password_matches(&password)).await.unwrap_or(false);
    if !ok {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(ErrResp { error: "Invalid credentials".into() }),
        ));
    }
    make_token(&req.username, ROLE_ADMIN, "local")
}

/// What a token of `role` may do with `method` on `path`.
pub fn is_allowed(role: &str, method: &axum::http::Method, path: &str) -> bool {
    use axum::http::Method;
    if role == ROLE_ADMIN {
        return true;
    }
    // Read-only: look, do not touch. A VM's console output can hold
    // secrets, so it is not part of what a viewer sees.
    // Nor what is waiting to be imported: file names and errors there
    // describe systems that are not this one.
    matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
        && !path.contains("/console")
        && !path.starts_with("/api/imports")
        // The join token is the cluster's secret.
        && path != "/api/cluster/token"
}

pub fn verify_token(token: &str) -> Result<Claims, jsonwebtoken::errors::Error> {
    let secret = get_secret();
    decode::<Claims>(
        token,
        &DecodingKey::from_secret(secret.as_bytes()),
        &Validation::default(),
    ).map(|d| d.claims)
}

// Axum middleware
pub async fn require_auth(
    req: Request<axum::body::Body>,
    next: Next,
) -> Result<Response, (StatusCode, Json<ErrResp>)> {
    let err = || (
        StatusCode::UNAUTHORIZED,
        Json(ErrResp { error: "Missing or invalid token".into() }),
    );
    let auth = req
        .headers()
        .get("Authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or_else(err)?;

    let claims = verify_token(auth).map_err(|_| err())?;
    if !is_allowed(&claims.role, req.method(), req.uri().path()) {
        return Err((
            StatusCode::FORBIDDEN,
            Json(ErrResp { error: "This account is read-only".into() }),
        ));
    }
    Ok(next.run(req).await)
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
    fn malformed_stored_hashes_match_nothing() {
        for stored in ["", "plaintext", "pbkdf2-sha256$0$AAAA$AAAA", "md5$1$AAAA$AAAA", "pbkdf2-sha256$x$y$z", "a$b$c$d$e"] {
            assert!(!verify_password(stored, "anything"), "{stored:?}");
            assert!(!verify_password(stored, ""), "{stored:?}");
        }
    }

    #[test]
    fn viewers_read_and_administrators_do_everything() {
        assert!(is_allowed(ROLE_ADMIN, &Method::DELETE, "/api/vms/vm-1"));
        assert!(is_allowed(ROLE_ADMIN, &Method::GET, "/api/vms/vm-1/console"));
        assert!(is_allowed(ROLE_VIEWER, &Method::GET, "/api/vms"));
        assert!(is_allowed(ROLE_VIEWER, &Method::GET, "/api/cluster"));
        for method in [Method::POST, Method::DELETE, Method::PUT, Method::PATCH] {
            assert!(!is_allowed(ROLE_VIEWER, &method, "/api/vms"), "{method}");
        }
        assert!(!is_allowed(ROLE_VIEWER, &Method::GET, "/api/vms/vm-1/console"));
        assert!(!is_allowed(ROLE_VIEWER, &Method::GET, "/api/vms/vm-1/console/ws"));
        assert!(!is_allowed(ROLE_VIEWER, &Method::GET, "/api/imports"));
        assert!(!is_allowed(ROLE_VIEWER, &Method::GET, "/api/imports/files"));
        assert!(is_allowed(ROLE_ADMIN, &Method::POST, "/api/imports"));
        // Roles this build does not know, such as the old "operator", read only.
        assert!(!is_allowed("operator", &Method::POST, "/api/vms"));
        assert!(is_allowed("operator", &Method::GET, "/api/vms"));
    }

    #[test]
    fn only_direct_loopback_requests_count_as_local() {
        let local: std::net::SocketAddr = "127.0.0.1:5000".parse().unwrap();
        let remote: std::net::SocketAddr = "62.169.25.124:5000".parse().unwrap();
        let none = axum::http::HeaderMap::new();
        let mut proxied = axum::http::HeaderMap::new();
        proxied.insert("x-forwarded-for", "203.0.113.9".parse().unwrap());
        assert!(is_local_caller(&local, &none));
        assert!(is_local_caller(&"[::1]:5000".parse().unwrap(), &none));
        assert!(!is_local_caller(&remote, &none));
        assert!(!is_local_caller(&local, &proxied), "through a local reverse proxy");
    }

    #[test]
    fn only_the_administrator_names_ask_for_the_password() {
        assert!(is_admin_name("admin") && is_admin_name("root"));
        assert!(!is_admin_name("guest") && !is_admin_name("Admin ") && !is_admin_name(""));
    }
}
