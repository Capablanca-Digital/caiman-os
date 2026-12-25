//! caiman-vault: keeps the backups a cluster sends it.
//!
//! It runs on a machine of its own, one that mounts nothing of the
//! cluster and that the cluster does not log in to. A cluster reaches it
//! over HTTPS, knows it by the fingerprint of its certificate, and shows
//! a token. What it can ask is to keep a piece, to keep a backup, to
//! list, to read, to have a backup read again, and to have one kept for
//! longer. There is no request that deletes, writes over, or keeps for
//! less: a token in other hands cannot ask for what the vault does not
//! do. The vault lets go of a backup by itself when its day has passed.

pub mod store;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use axum::extract::{DefaultBodyLimit, Path as UrlPath, Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Extension, Json, Router};
use chrono::{DateTime, Utc};
use clap::{Parser, Subcommand};
use serde::Deserialize;
use serde_json::{json, Value};

use store::{Vault, Wrong};

#[derive(Parser)]
#[command(name = "caiman-vault", version, about = "Keeps the backups a Caimanos cluster sends it, and has no order to delete them.")]
struct Args {
    /// Where the vault keeps everything: its key, its tokens and the backups.
    #[arg(long, global = true, default_value = "/var/lib/caiman-vault", value_name = "DIR")]
    dir: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the vault.
    Serve {
        #[arg(long, default_value = "0.0.0.0:8770", value_name = "ADDRESS:PORT")]
        listen: SocketAddr,
        /// The fewest days a backup is kept for, whatever the cluster asks.
        #[arg(long, default_value_t = 14, value_name = "N", value_parser = clap::value_parser!(i64).range(0..=3650))]
        min_lock_days: i64,
        /// Take nothing more with less than this many GiB free.
        #[arg(long, default_value_t = 5, value_name = "N")]
        keep_free_gib: u64,
        /// Run where files cannot be marked immutable (chattr +i). What is
        /// kept is then protected from the cluster, and not from this
        /// machine's own users.
        #[arg(long)]
        without_immutable: bool,
        /// How often the vault looks for backups whose day has passed.
        #[arg(long, default_value_t = 600, value_name = "SECONDS", value_parser = clap::value_parser!(u64).range(10..=86400))]
        sweep_every: u64,
    },
    /// The fingerprint of this vault's certificate: what a cluster is
    /// given to know it by.
    Fingerprint,
    /// The tokens clusters show.
    #[command(subcommand)]
    Token(Token),
    /// What the vault holds, cluster by cluster.
    List,
}

#[derive(Subcommand)]
enum Token {
    /// Make a token for a cluster and print it, once. Each cluster has its
    /// own, and sees only what it sent.
    Add { cluster: String },
    /// The clusters that have a token.
    List,
    /// Take a cluster's token away. What it sent stays until its day.
    Remove { cluster: String },
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// ---- the key ----------------------------------------------------------------------

struct Identity {
    certificate: Vec<u8>,
    key: Vec<u8>,
}

impl Identity {
    /// The one kept under `dir`, made the first time.
    fn open(dir: &Path) -> Result<Self> {
        let (cert_path, key_path) = (dir.join("vault.crt"), dir.join("vault.key"));
        if let (Ok(certificate), Ok(key)) = (std::fs::read(&cert_path), std::fs::read(&key_path)) {
            return Ok(Identity { certificate, key });
        }
        let made = rcgen::generate_simple_self_signed(vec!["caiman-vault".to_string()]).context("making the vault's key")?;
        let (certificate, key) = (made.cert.der().to_vec(), made.key_pair.serialize_der());
        std::fs::create_dir_all(dir)?;
        {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            let mut file = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&key_path)?;
            file.write_all(&key)?;
            file.sync_all()?;
        }
        std::fs::write(&cert_path, &certificate).with_context(|| format!("writing {}", cert_path.display()))?;
        Ok(Identity { certificate, key })
    }

    fn fingerprint(&self) -> String {
        store::sha256(&self.certificate)
    }

    fn server(&self) -> Result<rustls::ServerConfig> {
        use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        rustls::ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .context("TLS 1.3")?
            .with_no_client_auth()
            .with_single_cert(vec![CertificateDer::from(self.certificate.clone())], PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key.clone())))
            .context("the vault's certificate")
    }
}

// ---- the tokens -------------------------------------------------------------------

/// Cluster name to the SHA-256 of its token: the token itself is nowhere
/// on this disk.
fn tokens(dir: &Path) -> BTreeMap<String, String> {
    std::fs::read_to_string(dir.join("tokens.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn write_tokens(dir: &Path, all: &BTreeMap<String, String>) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::create_dir_all(dir)?;
    let (path, new) = (dir.join("tokens.json"), dir.join(".tokens.json.new"));
    let mut file = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&new)?;
    file.write_all(serde_json::to_string_pretty(all)?.as_bytes())?;
    file.sync_all()?;
    std::fs::rename(&new, &path).with_context(|| format!("writing {}", path.display()))
}

fn is_a_cluster(name: &str) -> bool {
    !name.is_empty() && name.len() <= 40 && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Whose token it is, if it is anyone's.
fn whose(all: &BTreeMap<String, String>, token: &str) -> Option<String> {
    let shown = store::sha256(token.as_bytes());
    // Every one is looked at, and each in the same time whatever it holds.
    let mut found = None;
    for (cluster, kept) in all {
        let differ = kept.len() != shown.len() || kept.bytes().zip(shown.bytes()).fold(0u8, |all, (a, b)| all | (a ^ b)) != 0;
        if !differ {
            found = Some(cluster.clone());
        }
    }
    found
}

// ---- over HTTPS -------------------------------------------------------------------

struct App {
    vault: Vault,
    dir: PathBuf,
}

/// The cluster whose token came with the request.
#[derive(Clone)]
struct Cluster(String);

fn said(status: StatusCode, why: impl std::fmt::Display) -> Response {
    (status, Json(json!({ "error": why.to_string() }))).into_response()
}

fn refused(wrong: Wrong) -> Response {
    let status = match &wrong {
        Wrong::Bad(_) => StatusCode::BAD_REQUEST,
        Wrong::Exists(_) => StatusCode::CONFLICT,
        Wrong::Missing(_) => StatusCode::NOT_FOUND,
        Wrong::Full(_) => StatusCode::INSUFFICIENT_STORAGE,
        Wrong::Inside(e) => {
            tracing::error!("vault: {e:#}");
            StatusCode::INTERNAL_SERVER_ERROR
        }
    };
    said(status, wrong)
}

async fn known(State(app): State<Arc<App>>, mut request: Request, next: Next) -> Response {
    let token = request.headers().get("authorization").and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")).unwrap_or_default().to_string();
    let dir = app.dir.clone();
    let cluster = tokio::task::spawn_blocking(move || whose(&tokens(&dir), &token)).await.ok().flatten();
    match cluster {
        Some(cluster) => {
            request.extensions_mut().insert(Cluster(cluster));
            next.run(request).await
        }
        None => said(StatusCode::UNAUTHORIZED, "the vault does not know that token"),
    }
}

/// Run what reads or writes the disk off the threads that answer.
async fn off<T: Send + 'static>(app: &Arc<App>, work: impl FnOnce(&Vault) -> Result<T, Wrong> + Send + 'static) -> Result<T, Response> {
    let app = app.clone();
    match tokio::task::spawn_blocking(move || work(&app.vault)).await {
        Ok(Ok(done)) => Ok(done),
        Ok(Err(wrong)) => Err(refused(wrong)),
        Err(e) => Err(said(StatusCode::INTERNAL_SERVER_ERROR, format!("it ended badly: {e}"))),
    }
}

async fn hello(State(app): State<Arc<App>>, Extension(Cluster(cluster)): Extension<Cluster>) -> Json<Value> {
    let (total, free) = app.vault.room();
    Json(json!({
        "vault": "caiman-vault", "version": env!("CARGO_PKG_VERSION"), "cluster": cluster, "now": Utc::now(),
        "totalBytes": total, "freeBytes": free, "minLockDays": app.vault.min_days(), "immutable": app.vault.immutable(),
    }))
}

#[derive(Deserialize)]
struct Names {
    names: Vec<String>,
}

async fn lacking(State(app): State<Arc<App>>, Extension(Cluster(cluster)): Extension<Cluster>, Json(asked): Json<Names>) -> Response {
    match off(&app, move |vault| vault.lacking(&cluster, &asked.names)).await {
        Ok(lacking) => Json(json!({ "lacking": lacking })).into_response(),
        Err(no) => no,
    }
}

async fn keep_chunk(State(app): State<Arc<App>>, Extension(Cluster(cluster)): Extension<Cluster>, UrlPath(name): UrlPath<String>, body: axum::body::Bytes) -> Response {
    match off(&app, move |vault| vault.keep(&cluster, &name, &body)).await {
        Ok(new) => Json(json!({ "kept": true, "new": new })).into_response(),
        Err(no) => no,
    }
}

async fn chunk(State(app): State<Arc<App>>, Extension(Cluster(cluster)): Extension<Cluster>, UrlPath(name): UrlPath<String>) -> Response {
    match off(&app, move |vault| vault.chunk(&cluster, &name)).await {
        Ok(packed) => packed.into_response(),
        Err(no) => no,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Sent {
    files: BTreeMap<String, String>,
    #[serde(default)]
    locked_until: Option<DateTime<Utc>>,
}

async fn keep_backup(State(app): State<Arc<App>>, Extension(Cluster(cluster)): Extension<Cluster>, UrlPath((machine, backup)): UrlPath<(String, String)>, Json(sent): Json<Sent>) -> Response {
    let who = cluster.clone();
    match off(&app, move |vault| vault.put_backup(&cluster, &machine, &backup, &sent.files, sent.locked_until, Utc::now())).await {
        Ok(kept) => {
            tracing::info!("vault: took the backup {} of {} from the cluster {who}, kept until {}", kept.backup, kept.machine, kept.locked_until);
            Json(kept).into_response()
        }
        Err(no) => no,
    }
}

async fn backups(State(app): State<Arc<App>>, Extension(Cluster(cluster)): Extension<Cluster>) -> Response {
    match off(&app, move |vault| Ok(vault.list(&cluster))).await {
        Ok(all) => Json(json!({ "backups": all, "now": Utc::now() })).into_response(),
        Err(no) => no,
    }
}

async fn file(State(app): State<Arc<App>>, Extension(Cluster(cluster)): Extension<Cluster>, UrlPath((machine, backup, file)): UrlPath<(String, String, String)>) -> Response {
    match off(&app, move |vault| vault.file(&cluster, &machine, &backup, &file)).await {
        Ok(text) => text.into_response(),
        Err(no) => no,
    }
}

#[derive(Deserialize)]
struct Longer {
    until: DateTime<Utc>,
}

async fn lock(State(app): State<Arc<App>>, Extension(Cluster(cluster)): Extension<Cluster>, UrlPath((machine, backup)): UrlPath<(String, String)>, Json(asked): Json<Longer>) -> Response {
    match off(&app, move |vault| vault.lock(&cluster, &machine, &backup, asked.until, Utc::now())).await {
        Ok(kept) => Json(kept).into_response(),
        Err(no) => no,
    }
}

async fn verify(State(app): State<Arc<App>>, Extension(Cluster(cluster)): Extension<Cluster>, UrlPath((machine, backup)): UrlPath<(String, String)>) -> Response {
    match off(&app, move |vault| vault.verify(&cluster, &machine, &backup)).await {
        Ok(found) => Json(found).into_response(),
        Err(no) => no,
    }
}

/// Everything a cluster can ask. What is not here cannot be asked: there
/// is no route that deletes and none that writes over.
fn routes(app: Arc<App>) -> Router {
    Router::new()
        .route("/v1/hello", get(hello))
        .route("/v1/chunks/lacking", post(lacking))
        .route("/v1/chunks/:name", put(keep_chunk).get(chunk))
        .route("/v1/backups", get(backups))
        .route("/v1/backups/:machine/:backup", put(keep_backup))
        .route("/v1/backups/:machine/:backup/lock", post(lock))
        .route("/v1/backups/:machine/:backup/verify", post(verify))
        .route("/v1/backups/:machine/:backup/files/:file", get(file))
        // The lists of pieces of a large disk are long: one line a piece.
        .layer(DefaultBodyLimit::max(256 << 20))
        .layer(axum::middleware::from_fn_with_state(app.clone(), known))
        .with_state(app)
}

async fn serve(dir: PathBuf, listen: SocketAddr, min_lock_days: i64, keep_free_gib: u64, without_immutable: bool, sweep_every: u64) -> Result<()> {
    let listener = tokio::net::TcpListener::bind(listen).await.with_context(|| format!("listening at {listen}"))?;
    serve_on(dir, listener, min_lock_days, keep_free_gib << 30, without_immutable, Duration::from_secs(sweep_every)).await
}

/// The fingerprint of the certificate of the vault kept under `dir`,
/// made the first time.
pub fn fingerprint(dir: &Path) -> Result<String> {
    Ok(Identity::open(&dir.join("tls"))?.fingerprint())
}

/// A token for a cluster on the vault kept under `dir`. It is given this
/// once: what is kept of it is its SHA-256.
pub fn token_for(dir: &Path, cluster: &str) -> Result<String> {
    if !is_a_cluster(cluster) {
        bail!("a cluster is named with 1 to 40 small letters, digits and hyphens");
    }
    let mut all = tokens(dir);
    if all.contains_key(cluster) {
        bail!("the cluster {cluster} has a token already: take it away first (caiman-vault token remove {cluster}), and what it sent stays");
    }
    let mut random = [0u8; 32];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut random).map_err(|_| anyhow::anyhow!("no random bytes from the system"))?;
    let token = format!("cvt_{}", hex(&random));
    all.insert(cluster.to_string(), store::sha256(token.as_bytes()));
    write_tokens(dir, &all)?;
    Ok(token)
}

/// Be the vault kept under `dir` for whoever comes to `listener`, for as
/// long as this runs.
pub async fn serve_on(dir: PathBuf, listener: tokio::net::TcpListener, min_lock_days: i64, keep_free: u64, without_immutable: bool, sweep_every: Duration) -> Result<()> {
    use hyper_util::rt::{TokioExecutor, TokioIo};
    use tower::ServiceExt;
    let listen = listener.local_addr()?;
    let identity = Identity::open(&dir.join("tls"))?;
    if !without_immutable {
        if let Err(e) = store::can_mark(&dir.join("clusters")) {
            bail!(
                "files under {} cannot be marked immutable: {e}. That takes a file system that has the mark (ext4, XFS) and the right to set it (root, or CAP_LINUX_IMMUTABLE). To run without it, protected from the cluster and not from this machine's own users: --without-immutable",
                dir.display()
            );
        }
    }
    let vault = Vault::open(&dir, !without_immutable, min_lock_days, keep_free)?;
    let app = Arc::new(App { vault, dir: dir.clone() });
    tracing::info!("caiman-vault at {listen}, keeping under {}. Its fingerprint: {}", dir.display(), identity.fingerprint());
    if without_immutable {
        tracing::warn!("vault: what is kept is not marked immutable on disk (--without-immutable)");
    }
    if tokens(&dir).is_empty() {
        tracing::warn!("vault: no cluster has a token yet: caiman-vault token add CLUSTER");
    }
    // What only the vault does, and by its own clock.
    let sweeping = app.clone();
    tokio::spawn(async move {
        loop {
            let app = sweeping.clone();
            if let Ok(swept) = tokio::task::spawn_blocking(move || app.vault.sweep(Utc::now())).await {
                if swept.backups + swept.pieces > 0 {
                    tracing::info!("vault: let go of {} backup(s) whose day had passed and of {} piece(s) none names, {} MiB", swept.backups, swept.pieces, swept.bytes >> 20);
                }
            }
            tokio::time::sleep(sweep_every).await;
        }
    });
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(identity.server()?));
    let router = routes(app);
    loop {
        let (tcp, _) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(e) => {
                tracing::warn!("vault: accepting a connection: {e}");
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
        };
        let (acceptor, router) = (acceptor.clone(), router.clone());
        tokio::spawn(async move {
            let Ok(Ok(tls)) = tokio::time::timeout(Duration::from_secs(10), acceptor.accept(tcp)).await else { return };
            let service = hyper::service::service_fn(move |request: hyper::Request<hyper::body::Incoming>| router.clone().oneshot(request.map(axum::body::Body::new)));
            let _ = hyper_util::server::conn::auto::Builder::new(TokioExecutor::new()).serve_connection(TokioIo::new(tls), service).await;
        });
    }
}

/// What the program does, as it was called.
pub fn run() -> Result<()> {
    let args = Args::parse();
    match args.command {
        Command::Serve { listen, min_lock_days, keep_free_gib, without_immutable, sweep_every } => {
            tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into())).init();
            tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(serve(args.dir, listen, min_lock_days, keep_free_gib, without_immutable, sweep_every))
        }
        Command::Fingerprint => {
            println!("{}", fingerprint(&args.dir)?);
            Ok(())
        }
        Command::Token(Token::Add { cluster }) => {
            let token = token_for(&args.dir, &cluster)?;
            eprintln!("The token of the cluster {cluster}. It is shown this once and kept nowhere here:");
            println!("{token}");
            Ok(())
        }
        Command::Token(Token::List) => {
            for cluster in tokens(&args.dir).keys() {
                println!("{cluster}");
            }
            Ok(())
        }
        Command::Token(Token::Remove { cluster }) => {
            let mut all = tokens(&args.dir);
            if all.remove(&cluster).is_none() {
                bail!("the cluster {cluster} has no token");
            }
            write_tokens(&args.dir, &all)?;
            eprintln!("The cluster {cluster} has no token any more. What it sent stays until its day.");
            Ok(())
        }
        Command::List => {
            let vault = Vault::open(&args.dir, false, 0, 0)?;
            let clusters: Vec<String> = std::fs::read_dir(args.dir.join("clusters")).into_iter().flatten().flatten().map(|c| c.file_name().to_string_lossy().into_owned()).filter(|c| !c.starts_with('.')).collect();
            for cluster in clusters {
                for kept in vault.list(&cluster) {
                    println!("{cluster}\t{}\t{}\tuntil {}", kept.machine, kept.backup, kept.locked_until.format("%Y-%m-%d %H:%M UTC"));
                }
            }
            Ok(())
        }
    }
}
