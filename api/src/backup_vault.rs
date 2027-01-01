//! A vault, as a cluster reaches it.
//!
//! A vault (`caiman-vault`, on a machine of its own) keeps backups and
//! has no request that deletes one. The cluster knows it by the
//! fingerprint of its certificate and shows it a token. A node keeps,
//! under `/var/lib/caiman/vaults/<store>`, what the vault says it holds:
//! the small files of each backup, so that the lists, and which backup is
//! where, are read as from any other store. The pieces stay in the vault
//! and are asked for one at a time.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio_rustls::rustls;

use crate::registry::Refusal;

/// Where a vault is and how it is known. The token is never shown again
/// once it is entered.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultAt {
    /// `https://ADDRESS:PORT`.
    pub url: String,
    /// The SHA-256 of its certificate, in hex.
    pub fingerprint: String,
    pub token: String,
}

/// What a vault says of a backup it holds.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FarKept {
    pub machine: String,
    pub backup: String,
    pub locked_until: DateTime<Utc>,
    #[serde(default)]
    pub files: Vec<String>,
}

/// Accepts the one certificate with the fingerprint the store was entered
/// with, and nothing else: its name, its dates and who signed it are not
/// looked at. The handshake still proves the other side holds its key.
#[derive(Debug)]
struct Pinned {
    fingerprint: String,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl rustls::client::danger::ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _name: &rustls::pki_types::ServerName<'_>,
        _ocsp: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> std::result::Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        let shown: String = ring::digest::digest(&ring::digest::SHA256, end_entity.as_ref()).as_ref().iter().map(|b| format!("{b:02x}")).collect();
        if shown == self.fingerprint {
            Ok(rustls::client::danger::ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::InvalidCertificate(rustls::CertificateError::ApplicationVerificationFailure))
        }
    }

    fn verify_tls12_signature(&self, _: &[u8], _: &rustls::pki_types::CertificateDer<'_>, _: &rustls::DigitallySignedStruct) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("a vault speaks TLS 1.3 only".into()))
    }

    fn verify_tls13_signature(&self, message: &[u8], cert: &rustls::pki_types::CertificateDer<'_>, dss: &rustls::DigitallySignedStruct) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

/// What is said of an address and a fingerprint that cannot be a vault's,
/// or nothing.
pub fn refused(url: &str, fingerprint: &str) -> Option<String> {
    let fine = url.strip_prefix("https://").is_some_and(|rest| !rest.is_empty() && rest.len() <= 200 && !rest.contains(['/', '?', '#', '@', ' ']));
    if !fine {
        return Some("the address of a vault is https://ADDRESS:PORT, and nothing after it".into());
    }
    if fingerprint.len() != 64 || !fingerprint.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return Some("the fingerprint of a vault is the 64 small letters and digits that `caiman-vault fingerprint` prints on its machine".into());
    }
    None
}

/// One vault, as this node reaches it.
pub struct Far {
    url: String,
    token: String,
    client: reqwest::Client,
    /// The runtime the requests run on, for the work that is done off it.
    handle: tokio::runtime::Handle,
    /// When what the vault holds was last asked.
    synced: Mutex<Option<std::time::Instant>>,
}

impl std::fmt::Debug for Far {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Far({})", self.url)
    }
}

impl Far {
    /// Must be called on the runtime.
    pub fn to(at: &VaultAt) -> Result<Arc<Far>> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let tls = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .context("TLS 1.3")?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Pinned { fingerprint: at.fingerprint.clone(), provider }))
            .with_no_client_auth();
        let client = reqwest::Client::builder().use_preconfigured_tls(tls).connect_timeout(Duration::from_secs(10)).build().context("a client for the vault")?;
        Ok(Arc::new(Far { url: at.url.trim_end_matches('/').to_string(), token: at.token.clone(), client, handle: tokio::runtime::Handle::current(), synced: Mutex::new(None) }))
    }

    /// Wait for a request from work that runs off the runtime.
    fn wait<T>(&self, asking: impl std::future::Future<Output = Result<T>>) -> Result<T> {
        self.handle.block_on(asking)
    }

    async fn ask(&self, request: reqwest::RequestBuilder, limit: Duration) -> Result<reqwest::Response> {
        let answer = request.bearer_auth(&self.token).timeout(limit).send().await.map_err(|e| {
            let why = if e.is_timeout() {
                "it did not answer in time".to_string()
            } else if root_of(&e).to_lowercase().contains("certificate") {
                // Whoever answers there is not the vault this store was
                // entered with, or the vault has another key now.
                format!("its certificate is not the one this store was added with ({}): nothing is sent to it", root_of(&e))
            } else if e.is_connect() {
                format!("it could not be reached ({})", root_of(&e))
            } else {
                root_of(&e)
            };
            anyhow::Error::from(Refusal::NotNow(format!("the vault at {} was asked and {why}", self.url)))
        })?;
        let status = answer.status();
        if status.is_success() {
            return Ok(answer);
        }
        let said = answer.json::<Value>().await.ok().and_then(|v| v["error"].as_str().map(str::to_string)).unwrap_or_else(|| format!("it answered {status}"));
        Err(match status.as_u16() {
            401 => Refusal::NotNow(format!("the vault at {} does not know this cluster's token", self.url)).into(),
            400 | 409 => Refusal::Invalid(format!("the vault refused: {said}")).into(),
            405 => Refusal::Invalid("the vault has no such request: it keeps, lists and gives back, and nothing else".into()).into(),
            _ => Refusal::NotNow(format!("the vault at {} said: {said}", self.url)).into(),
        })
    }

    /// Who the vault says it is, what it takes this cluster for, and its room.
    pub async fn hello(&self) -> Result<Value> {
        let said: Value = self.ask(self.client.get(format!("{}/v1/hello", self.url)), Duration::from_secs(15)).await?.json().await.context("what the vault said of itself")?;
        if said["vault"] != json!("caiman-vault") {
            return Err(Refusal::Invalid(format!("what answers at {} is not a caiman-vault", self.url)).into());
        }
        Ok(said)
    }

    /// Every backup the vault holds of this cluster.
    pub async fn list(&self) -> Result<Vec<FarKept>> {
        #[derive(Deserialize)]
        struct All {
            backups: Vec<FarKept>,
        }
        let all: All = self.ask(self.client.get(format!("{}/v1/backups", self.url)), Duration::from_secs(60)).await?.json().await.context("the vault's list of backups")?;
        Ok(all.backups)
    }

    /// The keys the backups the vault holds of this cluster are sealed
    /// with, `None` for those in the clear. The newest twenty are asked.
    pub async fn sealed_with(&self) -> Result<BTreeSet<Option<String>>> {
        let mut held = self.list().await?;
        held.sort_by(|a, b| b.backup.cmp(&a.backup));
        let mut keys = BTreeSet::new();
        for kept in held.iter().filter(|k| is_plain(&k.machine) && is_plain(&k.backup)).take(20) {
            let meta: Value = serde_json::from_str(&self.file(&kept.machine, &kept.backup, "meta.json").await?).unwrap_or_default();
            keys.insert(meta["key"].as_str().map(str::to_string));
        }
        Ok(keys)
    }

    async fn file(&self, machine: &str, backup: &str, file: &str) -> Result<String> {
        Ok(self.ask(self.client.get(format!("{}/v1/backups/{machine}/{backup}/files/{file}", self.url)), Duration::from_secs(120)).await?.text().await?)
    }

    /// Bring what this node keeps of the vault up to what the vault holds:
    /// the small files of each backup under `cache`, laid out as a store
    /// is. Asked at most every `every`.
    pub async fn sync(&self, cache: &Path, every: Duration) -> Result<()> {
        if self.synced.lock().unwrap().is_some_and(|at| at.elapsed() < every) {
            return Ok(());
        }
        let held = self.list().await?;
        let home = cache.join("backups");
        std::fs::create_dir_all(&home).with_context(|| format!("creating {}", home.display()))?;
        let mut there = BTreeSet::new();
        for kept in &held {
            if !is_plain(&kept.machine) || !is_plain(&kept.backup) || kept.files.iter().any(|f| !is_plain(f)) {
                continue;
            }
            there.insert((kept.machine.clone(), kept.backup.clone()));
            let dir = home.join(&kept.machine).join(&kept.backup);
            if !dir.join("meta.json").is_file() {
                let building = home.join(&kept.machine).join(format!(".{}.fetching", kept.backup));
                let _ = std::fs::remove_dir_all(&building);
                std::fs::create_dir_all(&building)?;
                for file in &kept.files {
                    std::fs::write(building.join(file), self.file(&kept.machine, &kept.backup, file).await?)?;
                }
                std::fs::rename(&building, &dir).with_context(|| format!("keeping {}", dir.display()))?;
            }
            said_here(&dir, kept.locked_until)?;
        }
        // What the vault has let go of is not shown as held.
        for machine in std::fs::read_dir(&home).into_iter().flatten().flatten() {
            let name = machine.file_name().to_string_lossy().into_owned();
            for dir in std::fs::read_dir(machine.path()).into_iter().flatten().flatten() {
                let backup = dir.file_name().to_string_lossy().into_owned();
                // One written here a moment ago was put in the vault after
                // the vault was asked: it is there.
                let fresh = dir.path().join("meta.json").metadata().and_then(|m| m.modified()).ok().and_then(|at| at.elapsed().ok()).is_some_and(|age| age < Duration::from_secs(30));
                if !backup.starts_with('.') && !fresh && !there.contains(&(name.clone(), backup)) {
                    let _ = std::fs::remove_dir_all(dir.path());
                }
            }
            let _ = std::fs::remove_dir(machine.path());
        }
        *self.synced.lock().unwrap() = Some(std::time::Instant::now());
        Ok(())
    }

    /// Of `names`, those the vault does not hold.
    pub fn lacking(&self, names: &[String]) -> Result<BTreeSet<String>> {
        #[derive(Deserialize)]
        struct Said {
            lacking: Vec<String>,
        }
        let mut all = BTreeSet::new();
        for some in names.chunks(5000) {
            let said: Said = self.wait(async { Ok(self.ask(self.client.post(format!("{}/v1/chunks/lacking", self.url)).json(&json!({ "names": some })), Duration::from_secs(120)).await?.json().await?) })?;
            all.extend(said.lacking);
        }
        Ok(all)
    }

    /// Send a piece, packed. Whether the vault did not have it.
    pub fn keep(&self, name: &str, packed: Vec<u8>) -> Result<bool> {
        let said: Value = self.wait(async { Ok(self.ask(self.client.put(format!("{}/v1/chunks/{name}", self.url)).body(packed), Duration::from_secs(300)).await?.json().await?) })?;
        Ok(said["new"] == json!(true))
    }

    /// A piece, packed as the vault keeps it; none if it does not hold it.
    pub fn chunk(&self, name: &str) -> Result<Option<Vec<u8>>> {
        self.wait(async {
            let answer = self.client.get(format!("{}/v1/chunks/{name}", self.url)).bearer_auth(&self.token).timeout(Duration::from_secs(300)).send().await;
            match answer {
                Ok(answer) if answer.status().as_u16() == 404 => Ok(None),
                Ok(answer) if answer.status().is_success() => Ok(Some(answer.bytes().await?.to_vec())),
                Ok(answer) => Err(anyhow!("the vault answered {} for the piece {name}", answer.status())),
                Err(e) => Err(anyhow!("the vault did not give the piece {name}: {}", root_of(&e))),
            }
        })
    }

    /// Give the vault a backup whose pieces it holds. Until when it keeps it.
    pub fn put_backup(&self, machine: &str, backup: &str, files: &BTreeMap<String, String>, until: Option<DateTime<Utc>>) -> Result<DateTime<Utc>> {
        let kept: FarKept = self.wait(async {
            Ok(self.ask(self.client.put(format!("{}/v1/backups/{machine}/{backup}", self.url)).json(&json!({ "files": files, "lockedUntil": until })), Duration::from_secs(300)).await?.json().await?)
        })?;
        *self.synced.lock().unwrap() = None;
        Ok(kept.locked_until)
    }

    /// Have the vault keep a backup for longer. Until when it does.
    pub fn lock(&self, machine: &str, backup: &str, until: DateTime<Utc>) -> Result<DateTime<Utc>> {
        let kept: FarKept = self.wait(async { Ok(self.ask(self.client.post(format!("{}/v1/backups/{machine}/{backup}/lock", self.url)).json(&json!({ "until": until })), Duration::from_secs(60)).await?.json().await?) })?;
        Ok(kept.locked_until)
    }

    /// Have the vault read every piece of a backup again, where it is.
    pub fn verify(&self, machine: &str, backup: &str) -> Result<Value> {
        self.wait(async { Ok(self.ask(self.client.post(format!("{}/v1/backups/{machine}/{backup}/verify", self.url)), Duration::from_secs(6 * 3600)).await?.json().await?) })
    }
}

fn root_of(e: &reqwest::Error) -> String {
    let mut cause: &dyn std::error::Error = e;
    while let Some(under) = cause.source() {
        cause = under;
    }
    cause.to_string()
}

fn is_plain(name: &str) -> bool {
    !name.is_empty() && name.len() <= 80 && !name.starts_with('.') && !name.contains("..") && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
}

/// Write in what this node keeps of a backup until when the vault keeps
/// it: the vault's word, not what the backup said when it was sent.
pub fn said_here(dir: &Path, until: DateTime<Utc>) -> Result<()> {
    let path = dir.join("meta.json");
    let mut meta: Value = serde_json::from_str(&std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?)?;
    if meta["lockedUntil"] == json!(until) {
        return Ok(());
    }
    meta["lockedUntil"] = json!(until);
    let new = dir.join(".meta.json.new");
    std::fs::write(&new, serde_json::to_string_pretty(&meta)?)?;
    std::fs::rename(&new, &path).with_context(|| format!("writing {}", path.display()))
}

/// Where this node keeps what it knows of the vaults.
pub fn root() -> PathBuf {
    std::env::var_os("CAIMAN_VAULTS_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/var/lib/caiman/vaults"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_and_a_fingerprint_are_those_of_a_vault_or_are_refused() {
        let print = "ab".repeat(32);
        assert_eq!(refused("https://10.0.0.9:8770", &print), None);
        assert_eq!(refused("https://vault.example:8770", &print), None);
        for wrong in ["http://10.0.0.9:8770", "https://", "https://10.0.0.9:8770/v1", "https://user@10.0.0.9", "10.0.0.9:8770"] {
            assert!(refused(wrong, &print).is_some(), "{wrong}");
        }
        assert!(refused("https://10.0.0.9:8770", "AB12").is_some());
        assert!(refused("https://10.0.0.9:8770", &"AB".repeat(32)).is_some(), "small letters only, as it is printed");
    }

    /// A vault of its own under `dir`, answering here; its address,
    /// fingerprint and a token for `cluster`.
    fn a_vault(rt: &tokio::runtime::Runtime, dir: &Path, cluster: &str) -> VaultAt {
        let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let url = format!("https://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let token = caiman_vault::token_for(dir, cluster).unwrap();
        let fingerprint = caiman_vault::fingerprint(dir).unwrap();
        let home = dir.to_path_buf();
        rt.spawn(async move { caiman_vault::serve_on(home, listener, 14, 0, true, Duration::from_secs(600)).await.unwrap() });
        VaultAt { url, fingerprint, token }
    }

    #[test]
    fn an_encrypted_vault_holds_what_it_cannot_read_and_gives_it_back() {
        use crate::backup_key::Sealing;
        use crate::backup_repo::{Going, Of, Repo, Source, There};
        use std::os::unix::fs::FileExt;
        let dir = std::env::temp_dir().join(format!("caiman-backup-vault-sealed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("near")).unwrap();
        std::fs::create_dir_all(dir.join("vault")).unwrap();
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let at = a_vault(&rt, &dir.join("vault"), "lab");
        let far = { let _on = rt.enter(); Far::to(&at).unwrap() };
        let key = Arc::new(Sealing::of(&[7; 32]));

        // Taken in a store in the clear, sealed on its way to the vault.
        let near = Repo::at(dir.join("near"));
        Repo::begin(near.root(), None).unwrap();
        let boot = dir.join("boot.img");
        let file = std::fs::File::create(&boot).unwrap();
        file.set_len(13 << 20).unwrap();
        file.write_all_at(&b"root:x:0:0:root:/root:/bin/bash\n".repeat(2000), 4 << 20).unwrap();
        let of = Of { machine_id: "vm-1".into(), machine_name: "payroll-db".into(), cpus: 2, mem_mib: 1024, by: None, note: Some("before the audit".into()), node: None, plan: None, store: "bs-near".into(), whole: false, running: false, machine: json!({ "name": "payroll-db" }), tenant: None };
        let going = Going::default();
        let first = near.take(of, &[Source::read_whole("boot", &boot)], &going).unwrap();
        let (_, here) = near.find(&first.id).unwrap();
        let cache = dir.join("cache");
        rt.block_on(far.sync(&cache, Duration::ZERO)).unwrap();
        assert!(rt.block_on(far.sealed_with()).unwrap().is_empty());
        let away = Repo::far(&cache, far.clone()).sealed_with(key.clone());
        let (there, copied) = near.copy_to(&first, &here, &away, "near", &There::default(), &going).unwrap();
        assert_eq!((copied.chunks, copied.sent_chunks, there.key.as_deref()), (1, 1, Some(key.id.as_str())));
        assert_eq!(rt.block_on(far.sealed_with()).unwrap(), BTreeSet::from([Some(key.id.clone())]), "what the vault holds says which key it wants");

        // Nothing on the vault's disk says the machine, the note or what the disk holds.
        fn under(dir: &Path, into: &mut Vec<(std::path::PathBuf, Vec<u8>)>) {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                match entry.path() {
                    path if path.is_dir() => under(&path, into),
                    path => into.push((path.clone(), std::fs::read(&path).unwrap_or_default())),
                }
            }
        }
        let mut held = Vec::new();
        under(&dir.join("vault").join("clusters"), &mut held);
        assert!(held.len() >= 4, "{}", held.len());
        for (path, bytes) in &held {
            for secret in [&b"payroll-db"[..], b"before the audit", b"root:x:0:0"] {
                assert!(!bytes.windows(secret.len()).any(|w| w == secret), "{} says {:?}", path.display(), String::from_utf8_lossy(secret));
            }
        }

        // From nothing but the vault and the key it comes back; without the key it does not.
        std::fs::remove_dir_all(&cache).unwrap();
        rt.block_on(far.sync(&cache, Duration::ZERO)).unwrap();
        let (kept, kept_at) = away.find(&first.id).unwrap();
        assert_eq!((kept.machine_name.as_str(), kept.note.as_deref()), ("payroll-db", Some("before the audit")));
        assert!(away.verify(&kept, &kept_at, &going).unwrap().whole());
        let out = dir.join("out.img");
        away.restore_disk(&kept, &kept_at, "boot", &out, &going).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), std::fs::read(&boot).unwrap());
        let blind = Repo::far(&cache, far.clone());
        let (told, _) = blind.find(&first.id).unwrap();
        assert!(told.machine_name.is_empty() && told.sealed.is_some());
        let _ = std::fs::remove_file(&out);
        assert!(blind.restore_disk(&told, &kept_at, "boot", &out, &going).is_err());

        // The vault tells a sealed piece that was changed on its way from one that was not.
        let (name, packed) = held.iter().find(|(p, _)| p.to_string_lossy().contains("/chunks/")).map(|(p, b)| (p.file_name().unwrap().to_string_lossy().into_owned(), b.clone())).unwrap();
        let other = format!("{}{}", if name.starts_with('0') { "1" } else { "0" }, &name[1..]);
        let mut changed = packed.clone();
        changed[20] ^= 1;
        assert!(format!("{:#}", far.keep(&other, changed).unwrap_err()).contains("is not that piece"));
        assert!(far.keep(&other, packed).unwrap(), "whole, it is kept: only the cluster can hold it to its name");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_backup_goes_to_a_vault_and_comes_back_and_nothing_asked_of_the_vault_takes_it_away() {
        use crate::backup_repo::{Going, Of, Repo, Source, There};
        use std::os::unix::fs::FileExt;
        let dir = std::env::temp_dir().join(format!("caiman-backup-vault-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("near")).unwrap();
        std::fs::create_dir_all(dir.join("vault")).unwrap();
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let at = a_vault(&rt, &dir.join("vault"), "lab");
        let far = { let _on = rt.enter(); Far::to(&at).unwrap() };
        let hello = rt.block_on(far.hello()).unwrap();
        assert_eq!((hello["cluster"].as_str(), hello["minLockDays"].as_i64()), (Some("lab"), Some(14)));

        let near = Repo::at(dir.join("near"));
        Repo::begin(near.root(), None).unwrap();
        let boot = dir.join("boot.img");
        let file = std::fs::File::create(&boot).unwrap();
        file.set_len(21 << 20).unwrap();
        let noise: Vec<u8> = (0..(5u32 << 20)).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
        file.write_all_at(&noise, 0).unwrap();
        file.write_all_at(b"the end", (21 << 20) - 7).unwrap();
        let of = || Of { machine_id: "vm-1".into(), machine_name: "web".into(), cpus: 2, mem_mib: 1024, by: None, note: None, node: None, plan: None, store: "bs-near".into(), whole: false, running: false, machine: json!({ "name": "web" }), tenant: None };
        let going = Going::default();
        let first = near.take(of(), &[Source::read_whole("boot", &boot)], &going).unwrap();
        let (_, here) = near.find(&first.id).unwrap();

        let cache = dir.join("cache");
        rt.block_on(far.sync(&cache, Duration::ZERO)).unwrap();
        let away = Repo::far(&cache, far.clone());
        assert!(away.list(None).is_empty());
        let now = Utc::now();
        // Asked for three days, the vault keeps it its fourteen.
        let given = There { plan: Some("bp-1".into()), locked_until: Some(now + chrono::Duration::days(3)) };
        let (there, copied) = near.copy_to(&first, &here, &away, "near", &given, &going).unwrap();
        assert_eq!((copied.chunks, copied.sent_chunks), (3, 3));
        let until = there.locked_until.unwrap();
        assert!(until > now + chrono::Duration::days(13) && until < now + chrono::Duration::days(15), "{until}");
        // It shows at once here, and again from nothing but the vault.
        assert_eq!(away.find(&first.id).unwrap().0.locked_until, Some(until));
        std::fs::remove_dir_all(&cache).unwrap();
        rt.block_on(far.sync(&cache, Duration::ZERO)).unwrap();
        let (kept, kept_at) = away.find(&first.id).unwrap();
        assert_eq!((kept.locked_until, kept.plan.as_deref(), kept.copied_from.as_deref()), (Some(until), Some("bp-1"), Some("near")));
        assert!(away.verify(&kept, &kept_at, &going).unwrap().whole());
        // Once, and not written over.
        assert!(near.copy_to(&first, &here, &away, "near", &given, &going).is_err());
        let files = BTreeMap::from([("meta.json".to_string(), "{}".to_string())]);
        let why = format!("{:#}", far.put_backup("vm-1", kept_at.file_name().unwrap().to_str().unwrap(), &files, None).unwrap_err());
        assert!(why.contains("the vault refused"), "{why}");

        // A second backup sends the one piece that changed.
        std::fs::File::options().write(true).open(&boot).unwrap().write_all_at(b"changed", 100).unwrap();
        let second = near.take(of(), &[Source::read_whole("boot", &boot)], &going).unwrap();
        let (_, here2) = near.find(&second.id).unwrap();
        let (_, copied) = near.copy_to(&second, &here2, &away, "near", &There::default(), &going).unwrap();
        assert_eq!((copied.chunks, copied.sent_chunks), (3, 1));

        // Nothing of Caimanos takes it away or keeps it for less.
        for why in [away.delete(&kept_at).unwrap_err(), away.protect(&kept_at, true).unwrap_err(), away.clean(Duration::ZERO, false, &going).unwrap_err()] {
            assert!(format!("{why:#}").contains("a vault keeps each backup until its day"), "{why:#}");
        }
        assert!(away.take(of(), &[Source::read_whole("boot", &boot)], &going).is_err());
        let shorter = away.lock(&kept_at, now + chrono::Duration::days(2)).unwrap_err();
        assert!(format!("{shorter:#}").contains("the vault refused"), "{shorter:#}");
        let longer = away.lock(&kept_at, now + chrono::Duration::days(30)).unwrap();
        assert!(longer.locked_until.unwrap() > now + chrono::Duration::days(29));
        // And nothing asked of the vault itself does: it has no such request.
        let name = kept_at.file_name().unwrap().to_str().unwrap().to_string();
        let piece = std::fs::read_to_string(kept_at.join("boot.idx")).unwrap().lines().nth(1).unwrap().to_string();
        rt.block_on(async {
            for (method, path) in [
                (reqwest::Method::DELETE, format!("/v1/backups/vm-1/{name}")),
                (reqwest::Method::DELETE, format!("/v1/chunks/{piece}")),
                (reqwest::Method::DELETE, "/v1/backups".to_string()),
                (reqwest::Method::PUT, format!("/v1/backups/vm-1/{name}/files/meta.json")),
                (reqwest::Method::POST, format!("/v1/backups/vm-1/{name}/unlock")),
            ] {
                let answer = far.client.request(method.clone(), format!("{}{path}", far.url)).bearer_auth(&far.token).send().await.unwrap();
                assert!(matches!(answer.status().as_u16(), 404 | 405), "{method} {path}: {}", answer.status());
            }
            // A piece under a name that is not its own is not kept, and
            // one that is held is not written again.
            let wrong = far.client.put(format!("{}/v1/chunks/{}", far.url, "0".repeat(64))).bearer_auth(&far.token).body(zstd::bulk::compress(b"other", 3).unwrap()).send().await.unwrap();
            assert_eq!(wrong.status().as_u16(), 400);
        });
        assert!(!far.keep(&piece, zstd::bulk::compress(b"other", 3).unwrap()).unwrap(), "held already: left as it is");

        // The store it came from can go: what the vault gives back is the disk.
        std::fs::remove_dir_all(near.root()).unwrap();
        let (kept2, kept2_at) = away.find(&second.id).unwrap();
        let back = dir.join("back.img");
        away.restore_disk(&kept2, &kept2_at, "boot", &back, &going).unwrap();
        assert_eq!(std::fs::read(&back).unwrap(), std::fs::read(&boot).unwrap());

        // Another token is not this cluster, and another certificate is not this vault.
        let stranger = { let _on = rt.enter(); Far::to(&VaultAt { token: "cvt_".to_string() + &"0".repeat(64), ..at.clone() }).unwrap() };
        assert!(format!("{:#}", rt.block_on(stranger.hello()).unwrap_err()).contains("does not know this cluster's token"));
        let other = { let _on = rt.enter(); Far::to(&VaultAt { fingerprint: "ab".repeat(32), ..at.clone() }).unwrap() };
        let why = format!("{:#}", rt.block_on(other.hello()).unwrap_err());
        assert!(why.contains("its certificate is not the one this store was added with") && !why.contains("could not be reached"), "{why}");
        // A second cluster sees nothing of the first.
        let token = caiman_vault::token_for(&dir.join("vault"), "other").unwrap();
        let second_cluster = { let _on = rt.enter(); Far::to(&VaultAt { token, ..at.clone() }).unwrap() };
        assert!(rt.block_on(second_cluster.list()).unwrap().is_empty());
        assert_eq!(second_cluster.chunk(&piece).unwrap(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
