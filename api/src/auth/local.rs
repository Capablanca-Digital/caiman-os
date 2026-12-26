//! The door of the node itself.
//!
//! An administrator's session with no password is given to root on this
//! node and to nobody else. Where a request comes from says little: any
//! account of the node, and anything forwarded to it, comes from loopback.
//! Who opened a Unix socket is said by the kernel, and cannot be forwarded.
//! So the session is asked for at a socket only root may open, and the
//! kernel is asked again who is at the other end.

use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::events::{self, Level};

const SOCKET: &str = "/run/caiman/api.sock";
const ASKED: &str = "POST /auth/bootstrap ";
/// The event that says someone came in this way, this often at most.
const SAID_EVERY: Duration = Duration::from_secs(600);

/// Where the door is. CAIMAN_LOCAL_SOCKET moves it, for a second API on
/// the same machine.
pub fn socket() -> PathBuf {
    std::env::var_os("CAIMAN_LOCAL_SOCKET").map(PathBuf::from).unwrap_or_else(|| SOCKET.into())
}

/// Who may come in: root, and the account this API runs as, which is root
/// on a node and holds every secret of the API wherever it is not.
fn is_let_in(uid: u32) -> bool {
    uid == 0 || uid == unsafe { libc::geteuid() }
}

/// Open the door and answer at it for as long as the API runs. Without it
/// the API works all the same: whoever is on the node signs in.
pub async fn run() {
    let path = socket();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // One left by an API that ended is nobody's.
    let _ = std::fs::remove_file(&path);
    let listener = match tokio::net::UnixListener::bind(&path) {
        Ok(listener) => listener,
        Err(e) => {
            tracing::warn!("the door of the node itself ({}) could not be opened: {e}. On this node everyone signs in", path.display());
            return;
        }
    };
    if let Err(e) = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)) {
        tracing::warn!("{} could not be kept to its owner: {e}. It is closed", path.display());
        let _ = std::fs::remove_file(&path);
        return;
    }
    tracing::info!("root on this node comes in at {}", path.display());
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                tokio::spawn(answer(stream));
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(200)).await,
        }
    }
}

async fn answer(mut stream: tokio::net::UnixStream) {
    let uid = stream.peer_cred().map(|who| who.uid()).ok();
    let mut asked = Vec::new();
    let mut some = [0u8; 1024];
    let read = async {
        while !asked.windows(4).any(|w| w == b"\r\n\r\n") && asked.len() < 8192 {
            match stream.read(&mut some).await {
                Ok(0) | Err(_) => break,
                Ok(n) => asked.extend_from_slice(&some[..n]),
            }
        }
    };
    if tokio::time::timeout(Duration::from_secs(5), read).await.is_err() {
        return;
    }
    let (status, body) = said_to(uid, &asked);
    let answer = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    let _ = stream.write_all(answer.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// What is answered to `uid` asking `asked`: a status line and a body.
fn said_to(uid: Option<u32>, asked: &[u8]) -> (&'static str, String) {
    let no = |why: &str| serde_json::json!({ "error": why }).to_string();
    if !asked.starts_with(ASKED.as_bytes()) {
        return ("404 Not Found", no("Only POST /auth/bootstrap is answered here"));
    }
    match uid {
        Some(uid) if is_let_in(uid) => {}
        _ => {
            crate::audit::at_the_door_of_the_node(&uid.map(|uid| format!("uid:{uid}")).unwrap_or_else(|| "nobody known".into()), false);
            return ("403 Forbidden", no("Only root on this node comes in with no password"));
        }
    }
    match super::session_of_the_node() {
        Ok(session) => {
            say_so();
            ("200 OK", serde_json::to_string(&session.0).unwrap_or_default())
        }
        Err(_) => ("500 Internal Server Error", no("No session could be made")),
    }
}

fn say_so() {
    static SAID: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
    let mut said = SAID.lock().unwrap();
    if said.is_some_and(|at| at.elapsed() < SAID_EVERY) {
        return;
    }
    *said = Some(Instant::now());
    // Each command run on the node asks for a session: in the audit too,
    // one line says root is at it, and what root changes has its own.
    crate::audit::at_the_door_of_the_node("root", true);
    events::note(Level::Info, None, "root came in from the node itself, with no password, as admin.".to_string());
}

/// From a command run on the node (`caiman-api cluster …`,
/// `set-admin-password`): the administrator's session, asked at the door.
/// `Err("not running")` when there is no API here to ask.
pub fn session() -> Result<String, String> {
    let path = socket();
    let mut stream = std::os::unix::net::UnixStream::connect(&path).map_err(|e| match e.kind() {
        std::io::ErrorKind::PermissionDenied => "only root on this node comes in with no password: run this as root".to_string(),
        _ => "not running".to_string(),
    })?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    stream.write_all(format!("{ASKED}HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).map_err(|e| e.to_string())?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer).map_err(|e| e.to_string())?;
    let body: serde_json::Value = answer.split_once("\r\n\r\n").and_then(|(_, body)| serde_json::from_str(body).ok()).unwrap_or_default();
    match body["token"].as_str() {
        Some(token) => Ok(token.to_string()),
        None => Err(body["error"].as_str().unwrap_or("the API gave no session").to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_one_question_and_only_root() {
        let me = unsafe { libc::geteuid() };
        let other = if me == 4242 { 4243 } else { 4242 };
        assert!(said_to(Some(me), b"GET /api/vms HTTP/1.1\r\n\r\n").0.starts_with("404"));
        assert!(said_to(Some(me), b"POST /auth/token HTTP/1.1\r\n\r\n").0.starts_with("404"));
        assert!(said_to(Some(other), b"POST /auth/bootstrap HTTP/1.1\r\n\r\n").0.starts_with("403"));
        assert!(said_to(None, b"POST /auth/bootstrap HTTP/1.1\r\n\r\n").0.starts_with("403"));
        assert!(is_let_in(0) && is_let_in(me) && !is_let_in(other));
    }
}
