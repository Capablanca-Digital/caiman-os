//! The key backups are sealed with in a store that is encrypted.
//!
//! The cluster has one key of backups, 32 bytes of its own making, kept
//! with what the cluster keeps so that a plan takes its backups with
//! nobody at hand. Whoever reads the disk of the store's server, or of a
//! vault, or the wire to either, reads nothing of a machine without it.
//! Whoever is an administrator of the cluster, or root on a node, has it.
//!
//! A key that is lost takes with it every backup sealed with it: there is
//! no other way in. So the key is written out to a file sealed with a
//! passphrase, to be kept away from the cluster, and no store is made
//! encrypted before that was done once.
//!
//! ```text
//! a piece's name   HMAC-SHA-256(names key, what the piece holds)
//! a piece's file   "CMNSEAL1" · AES-256-GCM(key of this piece, packed) · SHA-256 of all before
//! key of a piece   HMAC-SHA-256(pieces key, its name)
//! ```
//!
//! The name is keyed so that nobody without the key can tell whether a
//! backup holds a file they know. Each piece has a key of its own, made
//! from its name, so the same piece always gives the same file: sending
//! it twice writes nothing different, and a piece put under another name
//! does not open. The SHA-256 at the end lets whoever keeps the file, a
//! vault that cannot read it, say that it is whole.

use std::sync::Arc;

use anyhow::{anyhow, bail, Result};
use axum::extract::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use base64::Engine;
use chrono::{DateTime, Utc};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use ring::rand::{SecureRandom, SystemRandom};
use ring::{digest, hmac, pbkdf2};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::alerts::{keep, kept};
use crate::events::{note, Level};
use crate::registry::Refusal;

/// Where the cluster keeps its keys of backups.
const KEPT: &str = "backup/keys";
const MAGIC: &[u8; 8] = b"CMNSEAL1";
const TAG: usize = 16;
const SUM: usize = 32;
/// How a file the keys were written out to begins.
const FILE_WHAT: &str = "caimanos-backup-keys";
const ROUNDS: u32 = 600_000;
/// The fewest characters of a passphrase.
pub const PASSPHRASE_LEAST: usize = 12;

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn unb64(text: &str) -> Result<Vec<u8>> {
    base64::engine::general_purpose::STANDARD.decode(text.trim()).map_err(|_| anyhow!("it is not written as it should be"))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut out = [0u8; N];
    SystemRandom::new().fill(&mut out).map_err(|_| anyhow!("this node gave no random bytes"))?;
    Ok(out)
}

fn mac(key: &[u8], what: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    out.copy_from_slice(hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), what).as_ref());
    out
}

fn aead(key: &[u8; 32]) -> LessSafeKey {
    LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).expect("a key of 32 bytes"))
}

/// One key, ready to name and seal with.
pub struct Sealing {
    /// `bkk-1a2b3c4d`: what a backup says it was sealed with.
    pub id: String,
    names: hmac::Key,
    pieces: [u8; 32],
    words: LessSafeKey,
}

impl std::fmt::Debug for Sealing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Sealing({})", self.id)
    }
}

impl Sealing {
    pub fn of(secret: &[u8; 32]) -> Self {
        Sealing {
            id: id_of(secret),
            names: hmac::Key::new(hmac::HMAC_SHA256, &mac(secret, b"caimanos backups: names of pieces")),
            pieces: mac(secret, b"caimanos backups: keys of pieces"),
            words: aead(&mac(secret, b"caimanos backups: what is said of a backup")),
        }
    }

    /// The name of a piece that holds `data`.
    pub fn name(&self, data: &[u8]) -> String {
        hex(hmac::sign(&self.names, data).as_ref())
    }

    /// The file of the piece called `name`, from what it holds, packed.
    pub fn seal(&self, name: &str, packed: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(MAGIC.len() + packed.len() + TAG + SUM);
        out.extend_from_slice(MAGIC);
        let mut body = packed.to_vec();
        // One key a piece, so the one nonce is used once with each.
        aead(&mac(&self.pieces, name.as_bytes())).seal_in_place_append_tag(Nonce::assume_unique_for_key([0; 12]), Aad::from(name.as_bytes()), &mut body).expect("a piece is far below what one key seals");
        out.extend_from_slice(&body);
        let sum = digest::digest(&digest::SHA256, &out);
        out.extend_from_slice(sum.as_ref());
        out
    }

    /// What the piece called `name` holds, packed, from its file. None
    /// when the file is not whole, is of another name or of another key.
    pub fn open(&self, name: &str, file: &[u8]) -> Option<Vec<u8>> {
        if !whole(file) {
            return None;
        }
        let mut body = file[MAGIC.len()..file.len() - SUM].to_vec();
        let plain = aead(&mac(&self.pieces, name.as_bytes())).open_in_place(Nonce::assume_unique_for_key([0; 12]), Aad::from(name.as_bytes()), &mut body).ok()?.len();
        body.truncate(plain);
        Some(body)
    }

    /// A few words sealed, as text: what a backup says of its machine.
    /// `about` is what they are words of, and they open with nothing else.
    pub fn seal_words(&self, about: &str, words: &[u8]) -> Result<String> {
        let nonce: [u8; 12] = random()?;
        let mut body = words.to_vec();
        self.words.seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::from(about.as_bytes()), &mut body).map_err(|_| anyhow!("sealing what is said of a backup"))?;
        Ok(b64(&[&nonce[..], &body].concat()))
    }

    pub fn open_words(&self, about: &str, sealed: &str) -> Option<Vec<u8>> {
        let all = unb64(sealed).ok()?;
        if all.len() < 12 + TAG {
            return None;
        }
        let (nonce, body) = all.split_at(12);
        let mut body = body.to_vec();
        let plain = self.words.open_in_place(Nonce::try_assume_unique_for_key(nonce).ok()?, Aad::from(about.as_bytes()), &mut body).ok()?.len();
        body.truncate(plain);
        Some(body)
    }
}

/// Whether the file of a sealed piece is as it was written: what anyone
/// can tell without the key.
pub fn whole(file: &[u8]) -> bool {
    file.len() >= MAGIC.len() + TAG + SUM && file.starts_with(MAGIC) && digest::digest(&digest::SHA256, &file[..file.len() - SUM]).as_ref() == &file[file.len() - SUM..]
}

fn id_of(secret: &[u8; 32]) -> String {
    format!("bkk-{}", &hex(&mac(secret, b"caimanos backups: what this key is called"))[..8])
}

/// One key as the cluster keeps it.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Key {
    id: String,
    secret: String,
    created_at: DateTime<Utc>,
}

/// The keys the cluster has: one that new backups are sealed with, and
/// those before it, kept to open what was sealed with them.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Keys {
    #[serde(default)]
    keys: Vec<Key>,
    #[serde(default)]
    current: Option<String>,
    /// A new key that was made and waits to be written out: it takes the
    /// place of the current one when it is, and not before, so that
    /// nothing is ever sealed with a key that is nowhere but here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    next: Option<String>,
    /// When the keys as they are now were last written out, and by whom.
    #[serde(default)]
    exported_at: Option<DateTime<Utc>>,
    #[serde(default)]
    exported_by: Option<String>,
}

async fn all() -> Keys {
    kept(KEPT).await.into_iter().find(|(k, _)| k == KEPT).and_then(|(_, v)| serde_json::from_value(v).ok()).unwrap_or_default()
}

fn secret_of(key: &Key) -> Option<[u8; 32]> {
    unb64(&key.secret).ok()?.try_into().ok()
}

/// The key new backups are sealed with, if the cluster has one.
pub async fn current() -> Option<Arc<Sealing>> {
    let keys = all().await;
    let now = keys.current.as_ref()?;
    keys.keys.iter().find(|k| &k.id == now).and_then(secret_of).map(|s| Arc::new(Sealing::of(&s)))
}

/// The key called `id`, if the cluster has it.
pub async fn called(id: &str) -> Option<Arc<Sealing>> {
    all().await.keys.iter().find(|k| k.id == id).and_then(secret_of).map(|s| Arc::new(Sealing::of(&s)))
}

/// The key new backups are sealed with, and every other the cluster
/// has, to open what was sealed with them.
pub async fn ring() -> Option<(Arc<Sealing>, Vec<Arc<Sealing>>)> {
    let keys = all().await;
    let now = keys.current.clone()?;
    let current = keys.keys.iter().find(|k| k.id == now).and_then(secret_of).map(|s| Arc::new(Sealing::of(&s)))?;
    let older = keys.keys.iter().filter(|k| k.id != now).filter_map(secret_of).map(|s| Arc::new(Sealing::of(&s))).collect();
    Some((current, older))
}

/// Why a store cannot be made encrypted now, if it cannot.
pub async fn not_ready() -> Option<String> {
    let keys = all().await;
    if keys.current.is_none() {
        return Some("the cluster has no key of backups yet: make one with `caimanos backup key new`, write it out with `caimanos backup key export --to FILE`, and keep that file and its passphrase away from the cluster".into());
    }
    if keys.exported_at.is_none() {
        return Some("the key of backups was never written out: a key that is lost takes every encrypted backup with it. Write it out with `caimanos backup key export --to FILE`, keep that file and its passphrase away from the cluster, and add the store again".into());
    }
    None
}

fn shown(keys: &Keys) -> Value {
    let now = keys.current.as_ref().and_then(|id| keys.keys.iter().find(|k| &k.id == id));
    json!({
        "exists": now.is_some(),
        "id": now.map(|k| k.id.clone()),
        "createdAt": now.map(|k| k.created_at),
        "next": keys.next,
        "older": keys.keys.iter().filter(|k| Some(&k.id) != keys.current.as_ref() && Some(&k.id) != keys.next.as_ref()).map(|k| json!({ "id": k.id, "createdAt": k.created_at })).collect::<Vec<_>>(),
        "exportedAt": keys.exported_at,
        "exportedBy": keys.exported_by,
    })
}

fn refused(e: anyhow::Error) -> Response {
    (crate::registry::status_of(&e), Json(json!({ "error": format!("{e:#}") }))).into_response()
}

fn invalid(why: impl Into<String>) -> Response {
    refused(Refusal::Invalid(why.into()).into())
}

/// `GET /api/backups/key`: whether there is one, and whether it was
/// written out. Never the key.
pub async fn show() -> Response {
    Json(shown(&all().await)).into_response()
}

/// `POST /api/backups/key`: the cluster's first key of backups, or a
/// new one to take the place of the one it has. The new one waits until
/// it is written out; the one before is kept, to open what it sealed.
pub async fn make() -> Response {
    let mut keys = all().await;
    if let Some(next) = &keys.next {
        return invalid(format!("a new key of backups ({next}) was made already and waits to be written out: do it with `caimanos backup key export --to FILE`, and it takes the place of the one before"));
    }
    let secret = match random::<32>() {
        Ok(secret) => secret,
        Err(e) => return refused(e),
    };
    let key = Key { id: id_of(&secret), secret: b64(&secret), created_at: Utc::now() };
    let said = match &keys.current {
        None => {
            keys.current = Some(key.id.clone());
            (keys.exported_at, keys.exported_by) = (None, None);
            format!("The cluster has a key of backups now ({}). Write it out with `caimanos backup key export --to FILE` and keep that file and its passphrase away from the cluster: without them, an encrypted backup is lost with the cluster.", key.id)
        }
        Some(before) => {
            keys.next = Some(key.id.clone());
            format!("A new key of backups was made ({}). It takes the place of {before} once it is written out with `caimanos backup key export --to FILE`; until then backups are sealed with {before} as before.", key.id)
        }
    };
    keys.keys.push(key);
    if !keep(KEPT, serde_json::to_value(&keys).ok()).await {
        return refused(Refusal::NotNow("the key could not be written down: the cluster has no majority right now, or this node's disk refused".into()).into());
    }
    note(Level::Warn, None, said);
    (StatusCode::CREATED, Json(shown(&keys))).into_response()
}

#[derive(Deserialize)]
pub struct ExportRequest {
    pub passphrase: String,
}

fn passphrase_refused(passphrase: &str) -> Option<String> {
    (passphrase.chars().count() < PASSPHRASE_LEAST).then(|| format!("the passphrase has at least {PASSPHRASE_LEAST} characters: it is all that stands between that file and the backups"))
}

fn of_passphrase(passphrase: &str, salt: &[u8], rounds: u32) -> LessSafeKey {
    let mut key = [0u8; 32];
    pbkdf2::derive(pbkdf2::PBKDF2_HMAC_SHA256, std::num::NonZeroU32::new(rounds.max(1)).expect("not zero"), salt, passphrase.as_bytes(), &mut key);
    aead(&key)
}

/// The keys as a file sealed with `passphrase`.
fn written_out(keys: &Keys, passphrase: &str, rounds: u32) -> Result<String> {
    let (salt, nonce): ([u8; 16], [u8; 12]) = (random()?, random()?);
    // A key that waits is the current one of whoever reads the file.
    let mut body = serde_json::to_vec(&json!({ "keys": keys.keys, "current": keys.next.as_ref().or(keys.current.as_ref()) }))?;
    of_passphrase(passphrase, &salt, rounds).seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::from(FILE_WHAT.as_bytes()), &mut body).map_err(|_| anyhow!("sealing the keys"))?;
    Ok(serde_json::to_string_pretty(&json!({
        "what": FILE_WHAT,
        "say": "The keys of the backups of a Caimanos cluster, sealed with a passphrase. With the passphrase, `caimanos backup key import FILE` gives them to a cluster. Without it this file opens nothing.",
        "format": 1,
        "writtenAt": Utc::now(),
        "keys": keys.keys.iter().map(|k| k.id.clone()).collect::<Vec<_>>(),
        "kdf": "pbkdf2-hmac-sha256", "rounds": rounds, "salt": b64(&salt),
        "cipher": "aes-256-gcm", "nonce": b64(&nonce), "sealed": b64(&body),
    }))? + "\n")
}

/// The keys in a file that was written out, opened with `passphrase`.
fn read_in(file: &str, passphrase: &str) -> Result<(Vec<Key>, Option<String>)> {
    let said: Value = serde_json::from_str(file).map_err(|_| anyhow!("it is not a file that `caimanos backup key export` wrote"))?;
    if said["what"] != FILE_WHAT || said["format"] != 1 || said["kdf"] != "pbkdf2-hmac-sha256" || said["cipher"] != "aes-256-gcm" {
        bail!("it is not a file that `caimanos backup key export` wrote, or it is of a later Caimanos");
    }
    let rounds = said["rounds"].as_u64().filter(|r| (1..=10_000_000).contains(r)).ok_or_else(|| anyhow!("it is not written as it should be"))? as u32;
    let (salt, nonce, mut body) = (unb64(said["salt"].as_str().unwrap_or(""))?, unb64(said["nonce"].as_str().unwrap_or(""))?, unb64(said["sealed"].as_str().unwrap_or(""))?);
    let nonce = Nonce::try_assume_unique_for_key(&nonce).map_err(|_| anyhow!("it is not written as it should be"))?;
    let plain = of_passphrase(passphrase, &salt, rounds).open_in_place(nonce, Aad::from(FILE_WHAT.as_bytes()), &mut body).map_err(|_| anyhow!("the passphrase is not the one the file was sealed with, or the file was changed"))?.len();
    let inside: Value = serde_json::from_slice(&body[..plain])?;
    let keys: Vec<Key> = serde_json::from_value(inside["keys"].clone())?;
    for key in &keys {
        let secret = secret_of(key).ok_or_else(|| anyhow!("a key in it is not written as it should be"))?;
        if id_of(&secret) != key.id {
            bail!("a key in it is not the one its name says");
        }
    }
    Ok((keys, inside["current"].as_str().map(str::to_string)))
}

/// `POST /api/backups/key/export`: the keys as a file sealed with the
/// passphrase given. The cluster notes that it was done, and by whom.
pub async fn export(Json(req): Json<ExportRequest>) -> Response {
    if let Some(why) = passphrase_refused(&req.passphrase) {
        return invalid(why);
    }
    let mut keys = all().await;
    if keys.current.is_none() {
        return invalid("the cluster has no key of backups yet: make one with `caimanos backup key new`");
    }
    let (passphrase, sealed) = (req.passphrase, keys.clone());
    let file = match tokio::task::spawn_blocking(move || written_out(&sealed, &passphrase, ROUNDS)).await {
        Ok(Ok(file)) => file,
        Ok(Err(e)) => return refused(e),
        Err(e) => return refused(anyhow!("it ended badly: {e}")),
    };
    let by = crate::events::asking();
    (keys.exported_at, keys.exported_by) = (Some(Utc::now()), by.clone());
    // Written out, the key that waited is the one backups are sealed
    // with from now on.
    let changed = keys.next.take().map(|next| (keys.current.replace(next.clone()), next));
    if !keep(KEPT, serde_json::to_value(&keys).ok()).await {
        return refused(Refusal::NotNow("that the key was written out could not be written down: the cluster has no majority right now, or this node's disk refused".into()).into());
    }
    note(Level::Info, None, format!("The key of backups was written out{}. That file and its passphrase open every encrypted backup of this cluster: they are kept away from it.", by.map(|b| format!(" by {b}")).unwrap_or_default()));
    if let Some((before, next)) = changed {
        note(Level::Warn, None, format!("Backups are sealed with the new key {next} from now on. The one before ({}) is kept, to open what it sealed. The next backup of each machine to an encrypted store is read whole and stored whole again: nothing sealed with the old key is reused.", before.unwrap_or_default()));
    }
    Json(json!({ "file": file, "key": shown(&keys) })).into_response()
}

#[derive(Deserialize)]
pub struct ImportRequest {
    pub file: String,
    pub passphrase: String,
}

/// `POST /api/backups/key/import`: the keys of a file that was written
/// out, added to those the cluster has. A cluster with no key takes the
/// file's as its own.
pub async fn import(Json(req): Json<ImportRequest>) -> Response {
    let read = match tokio::task::spawn_blocking(move || read_in(&req.file, &req.passphrase)).await {
        Ok(read) => read,
        Err(e) => return refused(anyhow!("it ended badly: {e}")),
    };
    let (theirs, their_current) = match read {
        Ok(read) => read,
        Err(e) => return invalid(format!("the keys were not taken in: {e}")),
    };
    let mut keys = all().await;
    let mut added = Vec::new();
    for key in theirs {
        if !keys.keys.iter().any(|k| k.id == key.id) {
            added.push(key.id.clone());
            keys.keys.push(key);
        }
    }
    // A file is as good as written out: the keys it brought are in it.
    if keys.current.is_none() {
        keys.current = their_current.filter(|id| keys.keys.iter().any(|k| &k.id == id));
        if keys.current.is_some() && keys.exported_at.is_none() {
            (keys.exported_at, keys.exported_by) = (Some(Utc::now()), Some("a file taken in".into()));
        }
    }
    if !added.is_empty() && !keep(KEPT, serde_json::to_value(&keys).ok()).await {
        return refused(Refusal::NotNow("the keys could not be written down: the cluster has no majority right now, or this node's disk refused".into()).into());
    }
    if !added.is_empty() {
        note(Level::Info, None, format!("Keys of backups were taken in from a file: {}.", added.join(", ")));
    }
    Json(json!({ "added": added, "key": shown(&keys) })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_piece_is_sealed_the_same_each_time_and_opens_only_under_its_name_and_its_key() {
        let (ours, theirs) = (Sealing::of(&[7; 32]), Sealing::of(&[8; 32]));
        let data = b"what a piece holds, packed".to_vec();
        let name = ours.name(&data);
        assert_eq!(name.len(), 64, "a name as long as a SHA-256");
        assert_ne!(name, hex(digest::digest(&digest::SHA256, &data).as_ref()), "and not the SHA-256 anyone can make");
        assert_ne!(name, theirs.name(&data), "nor the name another key gives");
        let file = ours.seal(&name, &data);
        assert_eq!(file, ours.seal(&name, &data), "the same piece is the same file");
        assert!(whole(&file) && !file.windows(data.len()).any(|w| w == &data[..]), "whole, and what it holds is not in it to read");
        assert_eq!(ours.open(&name, &file).as_deref(), Some(&data[..]));
        assert!(theirs.open(&name, &file).is_none(), "not with another key");
        assert!(ours.open(&ours.name(b"another"), &file).is_none(), "not under another name");
        let mut changed = file.clone();
        changed[20] ^= 1;
        assert!(!whole(&changed) && ours.open(&name, &changed).is_none(), "a bit changed is told without the key, and it does not open");
        assert!(!whole(&file[..file.len() - 1]) && !whole(b"short"));
        let words = ours.seal_words("bk-1", b"web-1").unwrap();
        assert_eq!(ours.open_words("bk-1", &words).as_deref(), Some(&b"web-1"[..]));
        assert!(ours.open_words("bk-2", &words).is_none() && theirs.open_words("bk-1", &words).is_none());
    }

    #[test]
    fn the_keys_written_out_come_back_with_the_passphrase_and_with_nothing_else() {
        let secret = [9u8; 32];
        let keys = Keys { keys: vec![Key { id: id_of(&secret), secret: b64(&secret), created_at: Utc::now() }], current: Some(id_of(&secret)), ..Keys::default() };
        let file = written_out(&keys, "a long enough passphrase", 1000).unwrap();
        assert!(!file.contains(&b64(&secret)), "the key is not in the file to read");
        let (back, current) = read_in(&file, "a long enough passphrase").unwrap();
        assert_eq!((back.len(), back[0].id.as_str(), current.as_deref()), (1, id_of(&secret).as_str(), Some(id_of(&secret).as_str())));
        assert_eq!(secret_of(&back[0]), Some(secret));
        assert!(read_in(&file, "another passphrase!!").err().unwrap().to_string().contains("passphrase"));
        assert!(read_in(&file.replace("\"rounds\": 1000", "\"rounds\": 1001"), "a long enough passphrase").is_err(), "nor when the file was changed");
        assert!(read_in("{}", "x").is_err() && read_in("not it", "x").is_err());
        assert!(passphrase_refused("short").is_some() && passphrase_refused("twelve chars").is_none());
    }
}
