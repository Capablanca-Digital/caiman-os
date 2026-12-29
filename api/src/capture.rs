//! Writing down what a card of a machine carries, to be read with
//! Wireshark.
//!
//! The node that runs the machine listens on the card's tap, keeps the
//! frames that are asked for (all of them, or those of one address or
//! one port) and writes them to a pcap file that is fetched afterwards.
//! It stops by itself: after so many seconds, at so many megabytes, when
//! it is told to, or when the card leaves the node. What the kernel
//! could not hand over in time is counted and said, never hidden.
//!
//! This shows what a machine says to others, so it is an
//! administrator's to ask for, and every one is noted with who asked.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Write;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How long one may last, and how long when nothing is said.
pub const MOST_SECONDS: u64 = 300;
pub const USUAL_SECONDS: u64 = 30;
/// How large its file may grow.
pub const MOST_MEGABYTES: u64 = 100;
/// How many may run on a node at once.
const MOST_AT_ONCE: usize = 4;
/// How long a finished one is kept for whoever asked to fetch it.
const KEPT: Duration = Duration::from_secs(3600);
/// The most of one frame that is written: a card hands over segments
/// far longer than a frame on a wire.
const MOST_OF_A_FRAME: usize = 262_144;

fn dir() -> String {
    std::env::var("CAIMAN_CAPTURES").unwrap_or_else(|_| "/var/lib/caiman/captures".into())
}

/// What to keep. Nothing said keeps everything.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Wanted {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub megabytes: Option<u64>,
    /// Only what goes to or comes from this address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Only TCP and UDP to or from this port.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}

/// What members ask of the node that runs the machine.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "kebab-case")]
pub enum Ask {
    Start { n: u8, wanted: Wanted },
    Look { n: u8 },
    Stop { n: u8 },
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Filter {
    host: Option<IpAddr>,
    port: Option<u16>,
}

/// Whether a frame is one of those asked for. A frame that cannot be
/// read as what the filter speaks of is not.
fn matches(filter: &Filter, frame: &[u8]) -> bool {
    if filter.host.is_none() && filter.port.is_none() {
        return true;
    }
    let mut at = 12;
    let mut kind = match frame.get(at..at + 2) {
        Some(k) => u16::from_be_bytes([k[0], k[1]]),
        None => return false,
    };
    // One tag or two, as a trunk carries them.
    while kind == 0x8100 || kind == 0x88a8 {
        at += 4;
        kind = match frame.get(at..at + 2) {
            Some(k) => u16::from_be_bytes([k[0], k[1]]),
            None => return false,
        };
    }
    let rest = &frame[at + 2..];
    let (from, to, protocol, inside): (IpAddr, IpAddr, u8, &[u8]) = match kind {
        0x0800 => {
            if rest.len() < 20 {
                return false;
            }
            let header = ((rest[0] & 0x0f) as usize) * 4;
            let from = IpAddr::from([rest[12], rest[13], rest[14], rest[15]]);
            let to = IpAddr::from([rest[16], rest[17], rest[18], rest[19]]);
            // A later piece of a packet cut in pieces has no ports in it.
            let later_piece = u16::from_be_bytes([rest[6], rest[7]]) & 0x1fff != 0;
            (from, to, if later_piece { 0 } else { rest[9] }, rest.get(header..).unwrap_or(&[]))
        }
        0x86dd => {
            if rest.len() < 40 {
                return false;
            }
            let mut a = [0u8; 16];
            let mut b = [0u8; 16];
            a.copy_from_slice(&rest[8..24]);
            b.copy_from_slice(&rest[24..40]);
            (IpAddr::from(a), IpAddr::from(b), rest[6], &rest[40..])
        }
        // Who has an address is asked before anything is said to it.
        0x0806 => {
            if filter.port.is_some() || rest.len() < 28 {
                return false;
            }
            let from = IpAddr::from([rest[14], rest[15], rest[16], rest[17]]);
            let to = IpAddr::from([rest[24], rest[25], rest[26], rest[27]]);
            return filter.host.is_some_and(|h| h == from || h == to);
        }
        _ => return false,
    };
    if filter.host.is_some_and(|h| h != from && h != to) {
        return false;
    }
    match filter.port {
        None => true,
        Some(port) => {
            (protocol == 6 || protocol == 17)
                && inside.len() >= 4
                && (u16::from_be_bytes([inside[0], inside[1]]) == port || u16::from_be_bytes([inside[2], inside[3]]) == port)
        }
    }
}

/// The head of a pcap file: times in microseconds, frames as Ethernet.
fn head() -> [u8; 24] {
    let mut h = [0u8; 24];
    h[0..4].copy_from_slice(&0xa1b2_c3d4u32.to_le_bytes());
    h[4..6].copy_from_slice(&2u16.to_le_bytes());
    h[6..8].copy_from_slice(&4u16.to_le_bytes());
    h[16..20].copy_from_slice(&(MOST_OF_A_FRAME as u32).to_le_bytes());
    h[20..24].copy_from_slice(&1u32.to_le_bytes());
    h
}

/// The head of one frame in it.
fn head_of_frame(at: Duration, kept: usize, whole: usize) -> [u8; 16] {
    let mut h = [0u8; 16];
    h[0..4].copy_from_slice(&(at.as_secs() as u32).to_le_bytes());
    h[4..8].copy_from_slice(&at.subsec_micros().to_le_bytes());
    h[8..12].copy_from_slice(&(kept as u32).to_le_bytes());
    h[12..16].copy_from_slice(&(whole as u32).to_le_bytes());
    h
}

/// One capture, running or finished.
pub struct Capture {
    vm: String,
    n: u8,
    tap: String,
    wanted: Wanted,
    seconds: u64,
    megabytes: u64,
    by: String,
    started: SystemTime,
    path: String,
    stop: AtomicBool,
    /// Frames written, and the bytes of the file.
    packets: AtomicU64,
    bytes: AtomicU64,
    /// Frames seen that were not among those asked for.
    passed_over: AtomicU64,
    /// Frames the kernel could not hand over in time.
    missed: AtomicU64,
    ended: Mutex<Option<(Instant, SystemTime, String)>>,
}

impl Capture {
    fn is_running(&self) -> bool {
        self.ended.lock().unwrap_or_else(|e| e.into_inner()).is_none()
    }

    fn shown(&self) -> Value {
        let ended = self.ended.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let secs = |t: SystemTime| t.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let lasted = match &ended {
            Some((_, at, _)) => at.duration_since(self.started).unwrap_or_default(),
            None => self.started.elapsed().unwrap_or_default(),
        };
        json!({
            "card": self.n,
            "tap": self.tap,
            "running": ended.is_none(),
            "startedAt": secs(self.started),
            "lastedSeconds": (lasted.as_secs_f64() * 10.0).round() / 10.0,
            "seconds": self.seconds,
            "megabytes": self.megabytes,
            "host": self.wanted.host,
            "port": self.wanted.port,
            "by": self.by,
            "packets": self.packets.load(Ordering::Relaxed),
            "bytes": self.bytes.load(Ordering::Relaxed),
            "passedOver": self.passed_over.load(Ordering::Relaxed),
            "missed": self.missed.load(Ordering::Relaxed),
            "ended": ended.as_ref().map(|(_, _, why)| why.clone()),
        })
    }
}

fn all() -> &'static Mutex<HashMap<(String, u8), Arc<Capture>>> {
    static ALL: OnceLock<Mutex<HashMap<(String, u8), Arc<Capture>>>> = OnceLock::new();
    ALL.get_or_init(|| Mutex::new(HashMap::new()))
}

fn of(vm: &str, n: u8) -> Option<Arc<Capture>> {
    all().lock().unwrap_or_else(|e| e.into_inner()).get(&(vm.to_string(), n)).cloned()
}

/// Whether what the card `n` of `vm` carries is being written down here.
pub fn is_running(vm: &str, n: u8) -> bool {
    of(vm, n).is_some_and(|c| c.is_running())
}

/// A socket that is handed every frame of `tap`, both ways.
fn open(tap: &str) -> std::io::Result<i32> {
    let index: i32 = std::fs::read_to_string(format!("{}/{tap}/ifindex", crate::networks::sys()))?
        .trim()
        .parse()
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "the card's number could not be read"))?;
    // SAFETY: plain libc calls on values owned here; the socket is closed
    // on every path that does not return it.
    unsafe {
        let protocol = (libc::ETH_P_ALL as u16).to_be();
        let fd = libc::socket(libc::AF_PACKET, libc::SOCK_RAW | libc::SOCK_CLOEXEC, protocol as i32);
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let fail = |fd: i32| {
            let e = std::io::Error::last_os_error();
            libc::close(fd);
            Err(e)
        };
        // Room for a burst while the file is being written. The kernel
        // may give less; what does not fit is counted as missed.
        let room: libc::c_int = 16 << 20;
        if libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_RCVBUFFORCE, (&room as *const libc::c_int).cast(), 4) < 0 {
            libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_RCVBUF, (&room as *const libc::c_int).cast(), 4);
        }
        let wait = libc::timeval { tv_sec: 0, tv_usec: 200_000 };
        if libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_RCVTIMEO, (&wait as *const libc::timeval).cast(), std::mem::size_of::<libc::timeval>() as u32) < 0 {
            return fail(fd);
        }
        let mut at: libc::sockaddr_ll = std::mem::zeroed();
        at.sll_family = libc::AF_PACKET as u16;
        at.sll_protocol = protocol;
        at.sll_ifindex = index;
        if libc::bind(fd, (&at as *const libc::sockaddr_ll).cast(), std::mem::size_of::<libc::sockaddr_ll>() as u32) < 0 {
            return fail(fd);
        }
        Ok(fd)
    }
}

/// How many frames the kernel dropped on `fd` since it was last asked.
fn dropped(fd: i32) -> u64 {
    let mut stats = [0u32; 2];
    let mut len = 8u32;
    // SAFETY: the kernel writes two u32 (packets, drops) into `stats`.
    let ok = unsafe { libc::getsockopt(fd, libc::SOL_PACKET, libc::PACKET_STATISTICS, stats.as_mut_ptr().cast(), &mut len) } == 0;
    if ok { stats[1] as u64 } else { 0 }
}

/// The work of one capture, on a thread of its own until it ends.
fn work(capture: Arc<Capture>, fd: i32, mut file: std::io::BufWriter<std::fs::File>, filter: Filter) {
    let began = Instant::now();
    let most = capture.megabytes * 1_000_000;
    let mut written = head().len() as u64;
    let mut buf = vec![0u8; MOST_OF_A_FRAME];
    let mut last_asked = Instant::now();
    let why = loop {
        if capture.stop.load(Ordering::Relaxed) {
            break "it was stopped".to_string();
        }
        if began.elapsed() >= Duration::from_secs(capture.seconds) {
            break format!("its {} seconds passed", capture.seconds);
        }
        if last_asked.elapsed() >= Duration::from_secs(1) {
            capture.missed.fetch_add(dropped(fd), Ordering::Relaxed);
            last_asked = Instant::now();
        }
        // SAFETY: `buf` is ours and as long as said; MSG_TRUNC makes the
        // kernel say how long the frame was, even when it did not fit.
        let got = unsafe { libc::recv(fd, buf.as_mut_ptr().cast(), buf.len(), libc::MSG_TRUNC) };
        if got < 0 {
            let e = std::io::Error::last_os_error();
            match e.kind() {
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut | std::io::ErrorKind::Interrupted => continue,
                // The tap went with its machine: stopped, or moved away.
                _ => break "the card left this node".to_string(),
            }
        }
        let whole = got as usize;
        let kept = whole.min(buf.len());
        if !matches(&filter, &buf[..kept]) {
            capture.passed_over.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        if written + 16 + kept as u64 > most {
            break format!("its file reached {} MB", capture.megabytes);
        }
        let at = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        if let Err(e) = file.write_all(&head_of_frame(at, kept, whole)).and_then(|_| file.write_all(&buf[..kept])) {
            break format!("its file could not be written: {e}");
        }
        written += 16 + kept as u64;
        capture.packets.fetch_add(1, Ordering::Relaxed);
        capture.bytes.store(written, Ordering::Relaxed);
    };
    capture.missed.fetch_add(dropped(fd), Ordering::Relaxed);
    // SAFETY: the socket is ours and used nowhere else.
    unsafe { libc::close(fd) };
    let why = match file.flush() {
        Ok(()) => why,
        Err(e) => format!("{why}; the end of its file could not be written: {e}"),
    };
    tracing::info!(
        "capture: card {} of {} ended ({why}): {} frames, {} missed",
        capture.n,
        capture.vm,
        capture.packets.load(Ordering::Relaxed),
        capture.missed.load(Ordering::Relaxed)
    );
    *capture.ended.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), SystemTime::now(), why));
}

/// What is asked for, as it will be done: refused when it makes no sense.
fn read(wanted: &Wanted) -> Result<(u64, u64, Filter)> {
    let seconds = wanted.seconds.unwrap_or(USUAL_SECONDS);
    if seconds == 0 || seconds > MOST_SECONDS {
        bail!("a capture lasts between 1 and {MOST_SECONDS} seconds; {seconds} is not");
    }
    let megabytes = wanted.megabytes.unwrap_or(MOST_MEGABYTES);
    if megabytes == 0 || megabytes > MOST_MEGABYTES {
        bail!("a capture's file holds between 1 and {MOST_MEGABYTES} megabytes; {megabytes} is not");
    }
    let host = match wanted.host.as_deref().map(str::trim).filter(|h| !h.is_empty()) {
        Some(word) => Some(word.parse::<IpAddr>().map_err(|_| anyhow::anyhow!("\"{word}\" is not an address: write one like 10.0.0.5 or fd00::5"))?),
        None => None,
    };
    if wanted.port == Some(0) {
        bail!("a port is between 1 and 65535");
    }
    Ok((seconds, megabytes, Filter { host, port: wanted.port }))
}

/// Begin writing down what the card `n` of the machine `vm` carries
/// through `tap`. `by` is who asked.
pub fn start(vm: &str, n: u8, tap: &str, wanted: &Wanted, by: &str) -> Result<Value> {
    let (seconds, megabytes, filter) = read(wanted)?;
    let mut all = all().lock().unwrap_or_else(|e| e.into_inner());
    if all.get(&(vm.to_string(), n)).is_some_and(|c| c.is_running()) {
        bail!("this card is already being captured: wait for it to end, or stop it");
    }
    if all.values().filter(|c| c.is_running()).count() >= MOST_AT_ONCE {
        bail!("{MOST_AT_ONCE} captures are already running on this node: wait for one to end, or stop one");
    }
    std::fs::create_dir_all(dir()).with_context(|| format!("{} could not be made", dir()))?;
    let path = format!("{}/{vm}-nic{n}.pcap", dir());
    let fd = open(tap).with_context(|| format!("the card's tap {tap} could not be listened to"))?;
    let made = (|| -> Result<std::io::BufWriter<std::fs::File>> {
        use std::os::unix::fs::OpenOptionsExt;
        let file = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&path).with_context(|| format!("{path} could not be made"))?;
        let mut file = std::io::BufWriter::with_capacity(1 << 20, file);
        file.write_all(&head())?;
        Ok(file)
    })();
    let file = match made {
        Ok(file) => file,
        Err(e) => {
            // SAFETY: the socket was just opened here and given to nobody.
            unsafe { libc::close(fd) };
            return Err(e);
        }
    };
    let capture = Arc::new(Capture {
        vm: vm.to_string(),
        n,
        tap: tap.to_string(),
        wanted: wanted.clone(),
        seconds,
        megabytes,
        by: by.to_string(),
        started: SystemTime::now(),
        path,
        stop: AtomicBool::new(false),
        packets: AtomicU64::new(0),
        bytes: AtomicU64::new(head().len() as u64),
        passed_over: AtomicU64::new(0),
        missed: AtomicU64::new(0),
        ended: Mutex::new(None),
    });
    all.insert((vm.to_string(), n), capture.clone());
    let shown = capture.shown();
    std::thread::Builder::new().name("capture".into()).spawn(move || work(capture, fd, file, filter)).context("no thread could be started for it")?;
    Ok(shown)
}

/// The capture of a card as it stands, running or finished.
pub fn look(vm: &str, n: u8) -> Option<Value> {
    of(vm, n).map(|c| c.shown())
}

/// Tell the capture of a card to end now, and wait for it to: its file
/// is whole when this returns.
pub fn stop(vm: &str, n: u8) -> Option<Value> {
    let capture = of(vm, n)?;
    capture.stop.store(true, Ordering::Relaxed);
    for _ in 0..40 {
        if !capture.is_running() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Some(capture.shown())
}

/// Where the finished capture of a card is, to be sent.
pub fn file_of(vm: &str, n: u8) -> Result<String> {
    let Some(capture) = of(vm, n) else {
        bail!("this card has no capture on the node that runs the machine: one is kept for an hour after it ends, and on the node where it was made");
    };
    if capture.is_running() {
        bail!("the capture is still running: wait for it to end, or stop it");
    }
    Ok(capture.path.clone())
}

/// Forget what ended long ago, with its file; and the files nobody here
/// knows of, left by an API that was restarted.
pub fn sweep() {
    let mut all = all().lock().unwrap_or_else(|e| e.into_inner());
    all.retain(|_, c| {
        let old = c.ended.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|(at, _, _)| at.elapsed() > KEPT);
        if old {
            let _ = std::fs::remove_file(&c.path);
        }
        !old
    });
    let known: Vec<String> = all.values().map(|c| c.path.clone()).collect();
    drop(all);
    let Ok(files) = std::fs::read_dir(dir()) else { return };
    for file in files.flatten() {
        let path = file.path().to_string_lossy().to_string();
        if !known.contains(&path) {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Everything of a machine that is gone: stop, forget, remove.
pub fn forget(vm: &str) {
    let mut all = all().lock().unwrap_or_else(|e| e.into_inner());
    all.retain(|(id, _), c| {
        if id == vm {
            c.stop.store(true, Ordering::Relaxed);
            let _ = std::fs::remove_file(&c.path);
        }
        id != vm
    });
}

// ---- asked through the API ---------------------------------------------------------------

use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;

fn said(status: StatusCode, why: impl std::fmt::Display) -> axum::response::Response {
    (status, Json(json!({ "error": why.to_string() }))).into_response()
}

/// `POST /api/vms/:id/nics/:n/capture`: begin one.
pub async fn start_h(Path((id, n)): Path<(String, u8)>, body: Option<Json<Wanted>>) -> axum::response::Response {
    asked(&id, Ask::Start { n, wanted: body.map(|Json(w)| w).unwrap_or_default() }).await
}

/// `GET /api/vms/:id/nics/:n/capture`: how it is going, or how it went.
pub async fn look_h(Path((id, n)): Path<(String, u8)>) -> axum::response::Response {
    asked(&id, Ask::Look { n }).await
}

/// `DELETE /api/vms/:id/nics/:n/capture`: end it now.
pub async fn stop_h(Path((id, n)): Path<(String, u8)>) -> axum::response::Response {
    asked(&id, Ask::Stop { n }).await
}

async fn asked(id: &str, ask: Ask) -> axum::response::Response {
    if let Some(answer) = crate::registry::pass_on_with(id, "capture", serde_json::to_value(&ask).ok()).await {
        return answer;
    }
    here(id, ask).await
}

/// `POST /cluster/vms/:id/capture`: the same, asked by a member of the
/// node that runs the machine.
pub async fn for_peers(headers: axum::http::HeaderMap, Path(id): Path<String>, Json(ask): Json<Ask>) -> axum::response::Response {
    if !crate::registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    here(&id, ask).await
}

async fn here(id: &str, ask: Ask) -> axum::response::Response {
    let Ok(state) = crate::vm::state::VmState::load(id) else {
        return said(StatusCode::NOT_FOUND, "not found");
    };
    let name = state.name.clone();
    match ask {
        Ask::Start { n, wanted } => {
            let Some((_, tap)) = crate::nics::taps(&state).into_iter().find(|(card, _)| *card == n) else {
                return said(StatusCode::NOT_FOUND, format!("{name} has no card {n}: see caimanos vm nic list {name}"));
            };
            if !state.is_alive() {
                return said(StatusCode::CONFLICT, format!("{name} is not running: a stopped machine's card carries nothing to capture"));
            }
            let by = crate::events::asking().unwrap_or_default();
            let vm = id.to_string();
            let begun = tokio::task::spawn_blocking(move || start(&vm, n, &tap, &wanted, &by)).await;
            match begun {
                Ok(Ok(shown)) => {
                    let of_what = match (shown["host"].as_str(), shown["port"].as_u64()) {
                        (Some(h), Some(p)) => format!("what goes to or from {h} on port {p}"),
                        (Some(h), None) => format!("what goes to or from {h}"),
                        (None, Some(p)) => format!("what goes to or from port {p}"),
                        (None, None) => "everything".to_string(),
                    };
                    crate::events::note(
                        crate::events::Level::Warn,
                        Some((id, &name)),
                        format!("What the card {n} carries is being captured for up to {} seconds: {of_what}.", shown["seconds"]),
                    );
                    Json(json!({ "capture": shown })).into_response()
                }
                Ok(Err(e)) => {
                    let text = format!("{e:#}");
                    let status = if text.contains("already") { StatusCode::CONFLICT } else { StatusCode::BAD_REQUEST };
                    said(status, text)
                }
                Err(e) => said(StatusCode::INTERNAL_SERVER_ERROR, e),
            }
        }
        Ask::Look { n } => match look(id, n) {
            Some(shown) => Json(json!({ "capture": shown })).into_response(),
            None => said(StatusCode::NOT_FOUND, format!("the card {n} of {name} has no capture on the node that runs it. One is kept for an hour after it ends, on the node where it was made; if the machine was moved while it was captured, the capture ended there and its file did not come along")),
        },
        Ask::Stop { n } => {
            let vm = id.to_string();
            let was_running = is_running(id, n);
            match tokio::task::spawn_blocking(move || stop(&vm, n)).await.ok().flatten() {
                Some(shown) => {
                    if was_running {
                        crate::events::note(crate::events::Level::Info, Some((id, &name)), format!("The capture of the card {n} was stopped."));
                    }
                    Json(json!({ "capture": shown })).into_response()
                }
                None => said(StatusCode::NOT_FOUND, format!("the card {n} of {name} has no capture to stop")),
            }
        }
    }
}

async fn file_here(id: &str, n: u8) -> axum::response::Response {
    let path = match file_of(id, n) {
        Ok(path) => path,
        Err(e) => {
            let text = format!("{e:#}");
            return said(if text.contains("still running") { StatusCode::CONFLICT } else { StatusCode::NOT_FOUND }, text);
        }
    };
    let file = match tokio::fs::File::open(&path).await {
        Ok(file) => file,
        Err(e) => return said(StatusCode::NOT_FOUND, format!("the capture's file is no longer there: {e}")),
    };
    let len = file.metadata().await.map(|m| m.len()).ok();
    let name = crate::vm::state::VmState::load(id).map(|s| s.name).unwrap_or_else(|_| id.to_string());
    crate::events::note(crate::events::Level::Info, Some((id, &name)), format!("The capture of the card {n} was fetched."));
    let mut answer = axum::response::Response::builder()
        .header(axum::http::header::CONTENT_TYPE, "application/vnd.tcpdump.pcap")
        .header(axum::http::header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}-nic{n}.pcap\""));
    if let Some(len) = len {
        answer = answer.header(axum::http::header::CONTENT_LENGTH, len);
    }
    answer.body(axum::body::Body::from_stream(tokio_util::io::ReaderStream::with_capacity(file, 1 << 20))).unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// `GET /api/vms/:id/nics/:n/capture/file`: the pcap file of a finished
/// capture, from the node that made it.
pub async fn file_h(Path((id, n)): Path<(String, u8)>) -> axum::response::Response {
    let Some(addr) = crate::registry::owner_elsewhere(&id).await else {
        return file_here(&id, n).await;
    };
    let (http, addr) = crate::cluster::to(&addr).await;
    let asked = http
        .get(format!("{addr}/cluster/vms/{id}/capture/{n}/file"))
        .header(caiman_cluster::node::SECRET_HEADER, crate::cluster::secret())
        .header(crate::events::ASKED_BY_HEADER, crate::events::asking().unwrap_or_default())
        .timeout(Duration::from_secs(600))
        .send()
        .await;
    let answer = match asked {
        Ok(answer) => answer,
        Err(_) => return said(StatusCode::BAD_GATEWAY, "the node that runs the machine did not answer"),
    };
    let status = StatusCode::from_u16(answer.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut back = axum::response::Response::builder().status(status);
    for header in [axum::http::header::CONTENT_TYPE, axum::http::header::CONTENT_DISPOSITION, axum::http::header::CONTENT_LENGTH] {
        if let Some(value) = answer.headers().get(header.as_str()).and_then(|v| v.to_str().ok()) {
            back = back.header(header, value);
        }
    }
    back.body(axum::body::Body::from_stream(answer.bytes_stream())).unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// `GET /cluster/vms/:id/capture/:n/file`: the same, for a member.
pub async fn file_for_peers(headers: axum::http::HeaderMap, Path((id, n)): Path<(String, u8)>) -> axum::response::Response {
    if !crate::registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    file_here(&id, n).await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An Ethernet frame with IPv4 and TCP or UDP in it.
    fn v4(from: [u8; 4], to: [u8; 4], protocol: u8, ports: (u16, u16), tag: Option<u16>) -> Vec<u8> {
        let mut f = vec![0u8; 12];
        if let Some(tag) = tag {
            f.extend_from_slice(&[0x81, 0x00]);
            f.extend_from_slice(&tag.to_be_bytes());
        }
        f.extend_from_slice(&[0x08, 0x00]);
        let mut ip = [0u8; 20];
        ip[0] = 0x45;
        ip[9] = protocol;
        ip[12..16].copy_from_slice(&from);
        ip[16..20].copy_from_slice(&to);
        f.extend_from_slice(&ip);
        f.extend_from_slice(&ports.0.to_be_bytes());
        f.extend_from_slice(&ports.1.to_be_bytes());
        f.extend_from_slice(&[0u8; 16]);
        f
    }

    fn only(host: Option<&str>, port: Option<u16>) -> Filter {
        Filter { host: host.map(|h| h.parse().unwrap()), port }
    }

    #[test]
    fn with_nothing_asked_every_frame_is_kept() {
        assert!(matches(&only(None, None), &[0u8; 5]));
        assert!(matches(&only(None, None), &v4([10, 0, 0, 1], [10, 0, 0, 2], 6, (40000, 443), None)));
    }

    #[test]
    fn an_address_is_matched_either_way_and_a_port_too() {
        let f = v4([10, 0, 0, 1], [10, 0, 0, 2], 6, (40000, 443), None);
        assert!(matches(&only(Some("10.0.0.1"), None), &f));
        assert!(matches(&only(Some("10.0.0.2"), None), &f));
        assert!(!matches(&only(Some("10.0.0.3"), None), &f));
        assert!(matches(&only(None, Some(443)), &f));
        assert!(matches(&only(None, Some(40000)), &f));
        assert!(!matches(&only(None, Some(80)), &f));
        assert!(matches(&only(Some("10.0.0.2"), Some(443)), &f));
        assert!(!matches(&only(Some("10.0.0.3"), Some(443)), &f));
        // What has no ports is not of any port.
        assert!(!matches(&only(None, Some(443)), &v4([10, 0, 0, 1], [10, 0, 0, 2], 1, (40000, 443), None)));
    }

    #[test]
    fn a_tag_before_the_packet_is_looked_past() {
        let f = v4([10, 0, 0, 1], [10, 0, 0, 2], 17, (53, 5353), Some(20));
        assert!(matches(&only(Some("10.0.0.2"), Some(53)), &f));
        assert!(!matches(&only(Some("10.0.0.9"), None), &f));
    }

    #[test]
    fn the_question_of_who_has_an_address_is_of_that_address() {
        let mut f = vec![0u8; 12];
        f.extend_from_slice(&[0x08, 0x06]);
        let mut arp = [0u8; 28];
        arp[14..18].copy_from_slice(&[10, 0, 0, 1]);
        arp[24..28].copy_from_slice(&[10, 0, 0, 2]);
        f.extend_from_slice(&arp);
        assert!(matches(&only(Some("10.0.0.2"), None), &f));
        assert!(!matches(&only(Some("10.0.0.7"), None), &f));
        assert!(!matches(&only(Some("10.0.0.2"), Some(80)), &f));
    }

    #[test]
    fn a_frame_too_short_to_be_read_is_not_kept_by_a_filter() {
        assert!(!matches(&only(None, Some(80)), &[0u8; 13]));
        assert!(!matches(&only(Some("10.0.0.1"), None), &v4([10, 0, 0, 1], [10, 0, 0, 2], 6, (1, 2), None)[..20]));
    }

    #[test]
    fn what_is_asked_is_read_or_refused() {
        let (seconds, megabytes, filter) = read(&Wanted::default()).unwrap();
        assert_eq!((seconds, megabytes), (USUAL_SECONDS, MOST_MEGABYTES));
        assert_eq!(filter, only(None, None));
        assert!(read(&Wanted { seconds: Some(301), ..Default::default() }).is_err());
        assert!(read(&Wanted { seconds: Some(0), ..Default::default() }).is_err());
        assert!(read(&Wanted { megabytes: Some(101), ..Default::default() }).is_err());
        assert!(read(&Wanted { host: Some("web-1".into()), ..Default::default() }).is_err());
        assert!(read(&Wanted { port: Some(0), ..Default::default() }).is_err());
        assert_eq!(read(&Wanted { host: Some("fd00::5".into()), port: Some(22), ..Default::default() }).unwrap().2, only(Some("fd00::5"), Some(22)));
    }

    #[test]
    fn only_an_administrator_captures_or_reads_a_capture() {
        use axum::http::Method;
        for path in ["/api/vms/vm-1/nics/0/capture", "/api/vms/vm-1/nics/0/capture/file", "/api/vms/vm-1/nics/0/mirror"] {
            for method in [Method::GET, Method::POST, Method::PUT, Method::DELETE] {
                assert!(crate::auth::is_allowed(crate::auth::ROLE_ADMIN, &method, path));
                assert!(!crate::auth::is_allowed("operator", &method, path), "operator {method} {path}");
                assert!(!crate::auth::is_allowed("viewer", &method, path), "viewer {method} {path}");
            }
        }
        // The cards themselves are still seen by everyone.
        assert!(crate::auth::is_allowed("viewer", &Method::GET, "/api/vms/vm-1/nics"));
    }

    #[test]
    fn the_file_begins_as_wireshark_expects() {
        let h = head();
        assert_eq!(&h[0..4], &[0xd4, 0xc3, 0xb2, 0xa1]);
        assert_eq!(u32::from_le_bytes([h[20], h[21], h[22], h[23]]), 1);
        let f = head_of_frame(Duration::new(1_700_000_000, 123_456_000), 60, 1514);
        assert_eq!(u32::from_le_bytes([f[0], f[1], f[2], f[3]]), 1_700_000_000);
        assert_eq!(u32::from_le_bytes([f[4], f[5], f[6], f[7]]), 123_456);
        assert_eq!(u32::from_le_bytes([f[8], f[9], f[10], f[11]]), 60);
        assert_eq!(u32::from_le_bytes([f[12], f[13], f[14], f[15]]), 1514);
    }
}
