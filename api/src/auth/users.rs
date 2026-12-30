//! Named users, each with a role.
//!
//! The administrator the node was set up with is still there, under the
//! name `admin`, and cannot be removed: whatever is done to the users, there
//! is a way in. Everyone else is a user kept here: in the cluster's record
//! when there is a cluster, so that one made on a node is good on every
//! node, and in a file of the node's own when there is none.
//!
//! A session carries the generation of its user. Whatever should end the
//! sessions someone has open (a new password, another role, being disabled)
//! moves the generation on, and every node refuses the old ones as soon as
//! it has read the record again.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::extract::Path;
use axum::http::StatusCode;
use axum::{Extension, Json};
use caiman_cluster::types::Command;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{hash_password, is_admin_name, refuse, verify_password, Claims, ErrResp, ROLE_ADMIN, ROLE_OPERATOR, ROLE_VIEWER};
use crate::events::{self, Level};

pub const PREFIX: &str = "auth/users/";
pub const ADMIN_GENERATION_IN_RECORD: &str = "auth/admin-generation";
const FILE: &str = "/etc/caiman/users.json";
const WRONG_BEFORE_WAITING: u32 = 5;
const WAIT: Duration = Duration::from_secs(30);

type Refused = (StatusCode, Json<ErrResp>);

fn yes() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct User {
    pub name: String,
    pub role: String,
    /// The hash of it, as [`hash_password`] makes it.
    pub password: String,
    #[serde(default = "yes")]
    pub active: bool,
    /// A session that carries another number is over.
    #[serde(default)]
    pub generation: u64,
    pub created: DateTime<Utc>,
    #[serde(default)]
    pub last_login: Option<DateTime<Utc>>,
    /// The source they came in through: see [`super::sources`]. None for
    /// the users kept here, password and all. Not written when there is
    /// none, so that a user from before there were sources reads back as
    /// it was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Why their source no longer lets them in, when it does not. Gone the
    /// next time they sign in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left: Option<String>,
    /// The tenant whose user this is, which the name says too after its
    /// `@`: see [`crate::tenants`]. None for a user of the provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<String>,
}

/// Where the cluster's record keeps the user called `name`: those of
/// tenants apart, where a version from before tenants does not look.
fn key_of(name: &str) -> String {
    match crate::tenants::of_name(name) {
        Some(_) => format!("{}{name}", crate::tenants::USERS),
        None => format!("{PREFIX}{name}"),
    }
}

/// What a node that is in no cluster keeps in its file.
#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OnThisNode {
    #[serde(default)]
    pub admin_generation: u64,
    #[serde(default)]
    pub users: Vec<User>,
    #[serde(default)]
    pub sources: Vec<super::sources::Source>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tokens: Vec<super::tokens::Token>,
}

fn file() -> String {
    std::env::var("CAIMAN_USERS_FILE").unwrap_or_else(|_| FILE.into())
}

pub fn read_file() -> OnThisNode {
    std::fs::read_to_string(file()).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
}

fn write_file(all: &OnThisNode) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(all).map_err(std::io::Error::other)?;
    let path = file();
    let tmp = format!("{path}.new");
    super::write_private(&tmp, &text)?;
    std::fs::rename(tmp, path)
}

/// Change what the file holds. For a node that is in no cluster.
pub(super) fn change_file(change: impl FnOnce(&mut OnThisNode)) -> std::io::Result<()> {
    let _one_at_a_time = file_lock().lock().unwrap();
    let mut all = read_file();
    change(&mut all);
    write_file(&all)
}

/// What reads the file to write it again does so alone.
fn file_lock() -> &'static Mutex<()> {
    static LOCK: std::sync::OnceLock<Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(Default::default)
}

/// The file of a node that is now in a cluster, put aside: the cluster's
/// users are the users, and a file left in place would bring back someone
/// the cluster removed.
pub fn put_file_aside() {
    let path = file();
    if std::path::Path::new(&path).exists() {
        let _ = std::fs::rename(&path, format!("{path}.before-the-cluster"));
    }
}

/// The users in what the cluster's record holds under [`PREFIX`].
pub fn from_record(entries: Vec<(String, Value)>) -> HashMap<String, User> {
    entries
        .into_iter()
        .filter_map(|(_, value)| serde_json::from_value::<User>(value).ok())
        .map(|user| (user.name.clone(), user))
        .collect()
}

// ---- what is asked of a name and of a role --------------------------------------------

pub fn is_role(role: &str) -> bool {
    [ROLE_ADMIN, ROLE_OPERATOR, ROLE_VIEWER].contains(&role)
}

/// Why `name` cannot be a user's, if it cannot.
pub fn wrong_with_name(name: &str) -> Option<&'static str> {
    if is_admin_name(name) || name == "guest" {
        return Some("that name is taken by the system: admin, root and guest cannot be users");
    }
    wrong_with_plain_name(name)
}

/// The same, for a name that is not being taken from the system's: what a
/// name is made of.
pub fn wrong_with_plain_name(name: &str) -> Option<&'static str> {
    if !(2..=32).contains(&name.chars().count()) {
        return Some("a user name has from 2 to 32 characters");
    }
    let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    if !name.chars().all(|c| plain(c) || ".-_".contains(c)) || !name.chars().next().is_some_and(plain) {
        return Some("a user name is made of lowercase letters, digits, '.', '-' and '_', and starts with a letter or a digit");
    }
    None
}

fn wrong_with_password(password: &str) -> Option<&'static str> {
    (password.chars().count() < 12).then_some("a password must be at least 12 characters")
}

/// Whether the session `claims` describe is still good, given the users
/// and the administrator's generation as this node knows them.
pub fn still_good(claims: &Claims, users: &HashMap<String, User>, admin_generation: u64) -> bool {
    if is_admin_name(&claims.sub) {
        return claims.role == ROLE_ADMIN && claims.gen == admin_generation;
    }
    users.get(&claims.sub).is_some_and(|user| user.active && user.role == claims.role && user.generation == claims.gen && user.tenant == claims.tenant)
}

// ---- wrong passwords ------------------------------------------------------------------

#[derive(Default, Clone, Copy)]
struct Tries {
    wrong: u32,
    wait_until: Option<Instant>,
}

impl Tries {
    /// Seconds still to wait at `now`, if any.
    fn waiting(&self, now: Instant) -> Option<u64> {
        self.wait_until.filter(|until| *until > now).map(|until| (until - now).as_secs().max(1))
    }
    /// One more wrong password. True when it is the one that starts a wait.
    fn wrong(&mut self, now: Instant) -> bool {
        self.wrong += 1;
        if self.wrong >= WRONG_BEFORE_WAITING {
            self.wrong = 0;
            self.wait_until = Some(now + WAIT);
            return true;
        }
        false
    }
}

fn tries() -> &'static Mutex<HashMap<String, Tries>> {
    static TRIES: std::sync::OnceLock<Mutex<HashMap<String, Tries>>> = std::sync::OnceLock::new();
    TRIES.get_or_init(Default::default)
}

/// Seconds `name` has to wait before trying a password again.
pub fn must_wait(name: &str) -> Option<u64> {
    tries().lock().unwrap().get(name).and_then(|t| t.waiting(Instant::now()))
}

pub fn wrong_password(name: &str) {
    let started_a_wait = {
        let mut all = tries().lock().unwrap();
        // Names nobody has are tried too; they are not kept without end.
        if all.len() > 10_000 {
            all.clear();
        }
        all.entry(name.to_string()).or_default().wrong(Instant::now())
    };
    if started_a_wait {
        // Told as it is typed, but short: a name is not a place to write.
        let shown: String = name.chars().filter(|c| !c.is_control()).take(32).collect();
        events::note(
            Level::Warn,
            None,
            format!("{WRONG_BEFORE_WAITING} wrong passwords in a row for \"{shown}\" on this node: that name waits {} seconds here.", WAIT.as_secs()),
        );
    }
}

pub fn right_password(name: &str) {
    tries().lock().unwrap().remove(name);
}

// ---- keeping them ---------------------------------------------------------------------

fn known() -> HashMap<String, User> {
    super::of_the_cluster().read().unwrap().users.clone()
}

pub(super) fn all() -> Vec<User> {
    known().into_values().collect()
}

pub fn find(name: &str) -> Option<User> {
    super::of_the_cluster().read().unwrap().users.get(name).cloned()
}

fn not_now(why: impl std::fmt::Display) -> Refused {
    refuse(StatusCode::SERVICE_UNAVAILABLE, &format!("the cluster cannot be changed right now: {why}"))
}

/// Keep `user`, in place of `before` (nobody, for a new one). Refused if
/// someone else changed it meanwhile.
async fn keep(user: &User, before: Option<&User>) -> Result<(), Refused> {
    match crate::cluster::current().await {
        Some(cluster) => {
            let put = Command::Swap {
                key: key_of(&user.name),
                expect: before.map(|b| json!(b)),
                value: Some(json!(user)),
            };
            let reply = cluster.write(put).await.map_err(|e| not_now(format!("{e:#}")))?;
            if !reply.applied {
                let why = if before.is_none() { "there is already a user with that name" } else { "that user was changed meanwhile; look again" };
                return Err(refuse(StatusCode::CONFLICT, why));
            }
        }
        None => {
            if crate::cluster::is_member() {
                return Err(not_now("this node has not taken its place in the cluster yet"));
            }
            let _one_at_a_time = file_lock().lock().unwrap();
            let mut all = read_file();
            let there = all.users.iter().find(|u| u.name == user.name);
            if before.is_none() && there.is_some() {
                return Err(refuse(StatusCode::CONFLICT, "there is already a user with that name"));
            }
            // As in the cluster's record: only over what was expected.
            if before.is_some() && there != before {
                return Err(refuse(StatusCode::CONFLICT, "that user was changed meanwhile; look again"));
            }
            all.users.retain(|u| u.name != user.name);
            all.users.push(user.clone());
            write_file(&all).map_err(|e| refuse(StatusCode::INTERNAL_SERVER_ERROR, &format!("the user could not be saved: {e}")))?;
        }
    }
    super::of_the_cluster().write().unwrap().users.insert(user.name.clone(), user.clone());
    Ok(())
}

async fn forget(name: &str) -> Result<(), Refused> {
    match crate::cluster::current().await {
        Some(cluster) => {
            cluster.write(Command::Delete { key: key_of(name) }).await.map_err(|e| not_now(format!("{e:#}")))?;
        }
        None => {
            if crate::cluster::is_member() {
                return Err(not_now("this node has not taken its place in the cluster yet"));
            }
            let _one_at_a_time = file_lock().lock().unwrap();
            let mut all = read_file();
            all.users.retain(|u| u.name != name);
            write_file(&all).map_err(|e| refuse(StatusCode::INTERNAL_SERVER_ERROR, &format!("the user could not be removed: {e}")))?;
        }
    }
    super::of_the_cluster().write().unwrap().users.remove(name);
    Ok(())
}

/// The administrator's sessions end: the generation they carry moves on.
/// Returns the new one.
pub async fn end_administrator_sessions() -> Result<u64, Refused> {
    let next = super::of_the_cluster().read().unwrap().admin_generation + 1;
    match crate::cluster::current().await {
        Some(cluster) => {
            cluster
                .write(Command::Put { key: ADMIN_GENERATION_IN_RECORD.into(), value: json!(next) })
                .await
                .map_err(|e| not_now(format!("{e:#}")))?;
        }
        None => {
            let _one_at_a_time = file_lock().lock().unwrap();
            let mut all = read_file();
            all.admin_generation = next;
            write_file(&all).map_err(|e| refuse(StatusCode::INTERNAL_SERVER_ERROR, &format!("could not be saved: {e}")))?;
        }
    }
    super::of_the_cluster().write().unwrap().admin_generation = next;
    Ok(next)
}

/// Noted when someone has signed in. Nothing waits for it, and nothing
/// fails if it cannot be written.
pub fn signed_in(user: User) {
    tokio::spawn(async move {
        // Over the user as it stands, and given up at once if someone
        // changes it meanwhile: when someone last signed in matters less
        // than what an administrator is doing to them.
        let Some(before) = as_it_stands(&user.name).await else { return };
        let mut now = before.clone();
        now.last_login = Some(Utc::now());
        let _ = keep(&now, Some(&before)).await;
    });
}

async fn hashed(password: String) -> Result<String, Refused> {
    tokio::task::spawn_blocking(move || hash_password(&password))
        .await
        .map_err(|_| refuse(StatusCode::INTERNAL_SERVER_ERROR, "the password could not be stored"))
}

/// Checks `password` against a user that may not exist. As slow for a
/// name nobody has as for a real one, so the time taken tells nothing.
pub async fn password_is_of(user: Option<User>, password: String) -> bool {
    tokio::task::spawn_blocking(move || {
        static NOBODY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        match user {
            Some(user) => verify_password(&user.password, &password),
            None => {
                verify_password(NOBODY.get_or_init(|| hash_password("nobody has this password")), &password);
                false
            }
        }
    })
    .await
    .unwrap_or(false)
}

// ---- the API --------------------------------------------------------------------------

fn shown(user: &User) -> Value {
    json!({
        "name": user.name,
        "role": user.role,
        "active": user.active,
        "builtIn": false,
        "created": user.created,
        "lastLogin": user.last_login,
        "source": user.source,
        "left": user.left,
        "tenant": user.tenant,
    })
}

fn the_administrator() -> Value {
    json!({ "name": "admin", "role": ROLE_ADMIN, "active": true, "builtIn": true, "created": null, "lastLogin": null, "source": null, "left": null })
}

/// The user as it stands now. What this node knows of the cluster's users
/// is a moment old, and a user is written by more than administrators:
/// every sign-in notes its time, on whichever node it was. So what is
/// about to be changed is read from the record itself.
async fn as_it_stands(name: &str) -> Option<User> {
    match crate::cluster::current().await {
        Some(cluster) => cluster.get(&key_of(name)).await.and_then(|value| serde_json::from_value(value).ok()),
        None => find(name),
    }
}

async fn found(name: &str) -> Result<User, Refused> {
    if is_admin_name(name) {
        return Err(refuse(
            StatusCode::BAD_REQUEST,
            "admin is the administrator the node was set up with: it cannot be removed, disabled or given another role. Its password is changed with: caimanos auth passwd",
        ));
    }
    as_it_stands(name).await.ok_or_else(|| refuse(StatusCode::NOT_FOUND, &format!("there is no user {name}")))
}

/// Change a user as it stands. A sign-in on another node may write its
/// time between the reading and the writing; then it is read and changed
/// again, a few times, before anyone is told to look again.
async fn amend(name: &str, change: impl Fn(&mut User)) -> Result<(User, User), Refused> {
    let mut tries = 0;
    loop {
        let before = found(name).await?;
        let mut user = before.clone();
        change(&mut user);
        match keep(&user, Some(&before)).await {
            Ok(()) => return Ok((before, user)),
            Err((StatusCode::CONFLICT, _)) if tries < 4 => {
                tries += 1;
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            Err(refused) => return Err(refused),
        }
    }
}

// ---- who came in through a source ------------------------------------------------------

/// Someone a source vouched for, with the role its table gives them, comes
/// in: as the user they already are here, or as a new one.
pub(super) async fn came_through(name: &str, source: &str, role: &str) -> Result<User, Refused> {
    let mut tries = 0;
    loop {
        let before = as_it_stands(name).await;
        let user = match &before {
            None => User {
                name: name.into(),
                role: role.into(),
                // Nothing verifies against no hash: only the source lets them in.
                password: String::new(),
                active: true,
                generation: 0,
                created: Utc::now(),
                last_login: None,
                source: Some(source.into()),
                left: None,
                tenant: None,
            },
            // A user made here meanwhile, or someone of another source.
            Some(other) if other.source.as_deref() != Some(source) => return Err(refuse(StatusCode::UNAUTHORIZED, "Invalid credentials")),
            Some(off) if !off.active => return Err(refuse(StatusCode::FORBIDDEN, "This user is disabled: an administrator can enable it again")),
            Some(same) if same.role == role && same.left.is_none() => return Ok(same.clone()),
            Some(known) => {
                let mut user = known.clone();
                if user.role != role {
                    // What they had open under the old role ends.
                    user.generation += 1;
                    user.role = role.into();
                }
                user.left = None;
                user
            }
        };
        match keep(&user, before.as_ref()).await {
            Ok(()) => {
                match &before {
                    None => events::note(Level::Info, None, format!("{name} signed in for the first time, through the source {source}: a user was made for them, as {role}.")),
                    Some(b) if b.role != role => events::note(Level::Info, None, format!("{name} is {role} now (was {}): the source {source} says so.", b.role)),
                    _ => {}
                }
                return Ok(user);
            }
            Err((StatusCode::CONFLICT, _)) if tries < 4 => {
                tries += 1;
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            Err(refused) => return Err(refused),
        }
    }
}

/// Their source says they have another role. True if it was noted.
pub(super) async fn has_another_role(name: &str, role: &str) -> bool {
    let done = amend(name, |user| {
        if user.role != role {
            user.role = role.into();
            user.generation += 1;
        }
    })
    .await;
    match done {
        Ok((before, user)) if before.role != user.role => {
            let of = user.source.unwrap_or_default();
            events::note(Level::Info, None, format!("{name} is {role} now (was {}): the source {of} says so. Their open sessions are over.", before.role));
            true
        }
        _ => false,
    }
}

/// Their source no longer lets them in: what they have open ends. True if
/// it was noted.
pub(super) async fn left(name: &str, why: &str) -> bool {
    let done = amend(name, |user| {
        if user.left.is_none() {
            user.left = Some(why.into());
            user.generation += 1;
        }
    })
    .await;
    match done {
        Ok((before, user)) if before.left.is_none() => {
            let of = user.source.unwrap_or_default();
            events::note(Level::Warn, None, format!("The sessions of {name} are over: {why} (source {of})."));
            true
        }
        _ => false,
    }
}

pub(super) async fn forget_one(name: &str) -> Result<(), Refused> {
    forget(name).await
}

/// Why something that is done to a password cannot be done to `user`.
fn password_is_elsewhere(user: &User) -> Result<(), Refused> {
    match &user.source {
        Some(source) => Err(refuse(
            StatusCode::BAD_REQUEST,
            &format!("{} signs in through the source {source}: the password is kept there, and is changed there", user.name),
        )),
        None => Ok(()),
    }
}

fn not_oneself(me: &Claims, name: &str, doing: &str) -> Result<(), Refused> {
    if me.sub == name {
        return Err(refuse(StatusCode::BAD_REQUEST, &format!("nobody can {doing} themselves: another administrator has to")));
    }
    Ok(())
}

/// `GET /api/auth/me` -- who the token says is asking.
pub async fn me(Extension(me): Extension<Claims>) -> Json<Value> {
    let tenant = me.tenant.as_deref().and_then(crate::tenants::find);
    Json(json!({ "username": me.sub, "role": me.role, "builtIn": is_admin_name(&me.sub), "expires": me.exp, "source": find(&me.sub).and_then(|u| u.source), "tenant": me.tenant, "tenantId": tenant.map(|t| t.id) }))
}

/// `GET /api/users`
pub async fn list() -> Json<Value> {
    // Within a tenant: its users, and not the administrator of the cluster.
    let within = crate::tenants::within();
    let mut users: Vec<User> = known().into_values().filter(|user| within.is_none() || user.tenant == within).collect();
    users.sort_by(|a, b| a.name.cmp(&b.name));
    let mut all = if within.is_none() { vec![the_administrator()] } else { Vec::new() };
    all.extend(users.iter().map(shown));
    Json(json!({ "users": all, "roles": [ROLE_ADMIN, ROLE_OPERATOR, ROLE_VIEWER] }))
}

#[derive(Deserialize)]
pub struct NewUser {
    name: String,
    role: String,
    password: String,
}

/// `POST /api/users`
pub async fn create(Extension(me): Extension<Claims>, Json(mut new): Json<NewUser>) -> Result<Json<Value>, Refused> {
    // Within a tenant the user is the tenant's, and its name says so:
    // `ana` asked for within `acme` is `ana@acme`.
    let tenant = crate::tenants::within();
    if let Some(tenant) = &tenant {
        let plain = match new.name.split_once('@') {
            Some((plain, named)) if named == tenant => plain.to_string(),
            Some(_) => return Err(refuse(StatusCode::BAD_REQUEST, "the name of a user of a tenant ends with the name of that tenant")),
            None => new.name.clone(),
        };
        if !crate::tenants::is_open(tenant) {
            return Err(refuse(StatusCode::CONFLICT, "that tenant is switched off: nobody is added to it"));
        }
        if let Some(why) = wrong_with_name(&plain) {
            return Err(refuse(StatusCode::BAD_REQUEST, why));
        }
        new.name = format!("{plain}@{tenant}");
    } else if let Some(why) = wrong_with_name(&new.name) {
        return Err(refuse(StatusCode::BAD_REQUEST, why));
    }
    if !is_role(&new.role) {
        return Err(refuse(StatusCode::BAD_REQUEST, "the role is one of: admin, operator, viewer"));
    }
    if let Some(why) = wrong_with_password(&new.password) {
        return Err(refuse(StatusCode::BAD_REQUEST, why));
    }
    if find(&new.name).is_some() {
        return Err(refuse(StatusCode::CONFLICT, "there is already a user with that name"));
    }
    if super::sources::is_one(&new.name) {
        return Err(refuse(StatusCode::CONFLICT, "there is a source with that name: a user needs one of its own"));
    }
    let user = User {
        name: new.name,
        role: new.role,
        password: hashed(new.password).await?,
        active: true,
        generation: 0,
        created: Utc::now(),
        last_login: None,
        source: None,
        left: None,
        tenant,
    };
    keep(&user, None).await?;
    events::note(Level::Info, None, format!("{} added the user {} as {}.", me.sub, user.name, user.role));
    Ok(Json(shown(&user)))
}

#[derive(Deserialize)]
pub struct Change {
    role: Option<String>,
    active: Option<bool>,
}

/// `PUT /api/users/:name` -- another role, or disabled, or enabled again.
pub async fn change(Extension(me): Extension<Claims>, Path(name): Path<String>, Json(change): Json<Change>) -> Result<Json<Value>, Refused> {
    let before = found(&name).await?;
    let mut user = before.clone();
    if let Some(role) = change.role {
        if !is_role(&role) {
            return Err(refuse(StatusCode::BAD_REQUEST, "the role is one of: admin, operator, viewer"));
        }
        if let Some(source) = before.source.as_ref().filter(|_| role != before.role) {
            return Err(refuse(
                StatusCode::BAD_REQUEST,
                &format!("{name} signs in through the source {source}, and the role comes from the groups they are in there: change the group, or the role the source gives to it"),
            ));
        }
        user.role = role;
    }
    if let Some(active) = change.active {
        user.active = active;
    }
    if user == before {
        return Ok(Json(shown(&user)));
    }
    not_oneself(&me, &name, "change the role of or disable")?;
    let (role, active) = (user.role.clone(), user.active);
    let (before, user) = amend(&name, |user| {
        user.role = role.clone();
        user.active = active;
        // Whatever they have open ends here.
        user.generation += 1;
    })
    .await?;
    if user.role != before.role {
        events::note(Level::Info, None, format!("{} made the user {} {} (was {}).", me.sub, user.name, user.role, before.role));
    }
    if user.active != before.active {
        let what = if user.active { "enabled" } else { "disabled" };
        events::note(Level::Info, None, format!("{} {what} the user {}.", me.sub, user.name));
    }
    Ok(Json(shown(&user)))
}

#[derive(Deserialize)]
pub struct Given {
    password: String,
}

/// `PUT /api/users/:name/password` -- an administrator gives a user a new
/// password, without knowing the old one.
pub async fn give_password(Extension(me): Extension<Claims>, Path(name): Path<String>, Json(given): Json<Given>) -> Result<Json<Value>, Refused> {
    password_is_elsewhere(&found(&name).await?)?;
    if let Some(why) = wrong_with_password(&given.password) {
        return Err(refuse(StatusCode::BAD_REQUEST, why));
    }
    let hash = hashed(given.password).await?;
    let (_, user) = amend(&name, |user| {
        user.password = hash.clone();
        user.generation += 1;
    })
    .await?;
    events::note(Level::Info, None, format!("{} gave the user {} a new password.", me.sub, user.name));
    Ok(Json(json!({ "changed": true, "name": user.name })))
}

/// `DELETE /api/users/:name`
pub async fn remove(Extension(me): Extension<Claims>, Path(name): Path<String>) -> Result<Json<Value>, Refused> {
    let user = found(&name).await?;
    not_oneself(&me, &name, "remove")?;
    forget(&user.name).await?;
    events::note(Level::Info, None, format!("{} removed the user {}.", me.sub, user.name));
    Ok(Json(json!({ "removed": user.name })))
}

#[derive(Deserialize)]
pub struct Mine {
    current: String,
    password: String,
}

/// `PUT /api/auth/password` -- anyone changes their own, giving the one
/// they have. The sessions they had open end; the answer carries a new one.
pub async fn change_mine(Extension(me): Extension<Claims>, Json(mine): Json<Mine>) -> Result<Json<Value>, Refused> {
    if let Some(wait) = must_wait(&me.sub) {
        return Err(refuse(StatusCode::TOO_MANY_REQUESTS, &format!("too many wrong passwords: wait {wait} seconds")));
    }
    if let Some(why) = wrong_with_password(&mine.password) {
        return Err(refuse(StatusCode::BAD_REQUEST, why));
    }
    if is_admin_name(&me.sub) {
        let current = mine.current;
        if !tokio::task::spawn_blocking(move || super::admin_password_matches(&current)).await.unwrap_or(false) {
            wrong_password(&me.sub);
            return Err(refuse(StatusCode::FORBIDDEN, "the current password is not that one"));
        }
        right_password(&me.sub);
        let Json(mut answer) = super::set_admin_password(Extension(me), Json(super::NewPassword { password: mine.password })).await?;
        answer["changed"] = json!(true);
        return Ok(Json(answer));
    }
    let before = as_it_stands(&me.sub).await.ok_or_else(|| refuse(StatusCode::UNAUTHORIZED, "Missing or invalid token"))?;
    password_is_elsewhere(&before)?;
    if !password_is_of(Some(before.clone()), mine.current).await {
        wrong_password(&me.sub);
        return Err(refuse(StatusCode::FORBIDDEN, "the current password is not that one"));
    }
    right_password(&me.sub);
    let hash = hashed(mine.password).await?;
    let (_, user) = amend(&me.sub, |user| {
        user.password = hash.clone();
        user.generation += 1;
    })
    .await?;
    events::note(Level::Info, None, format!("{} changed their own password.", user.name));
    let Json(session) = super::make_token(&user.name, &user.role, "user", user.generation)?;
    Ok(Json(json!({ "changed": true, "token": session.token, "expires": session.expires })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(name: &str, role: &str) -> User {
        User { name: name.into(), role: role.into(), password: String::new(), active: true, generation: 3, created: Utc::now(), last_login: None, source: None, left: None, tenant: None }
    }

    fn session(sub: &str, role: &str, gen: u64) -> Claims {
        Claims { sub: sub.into(), role: role.into(), provider: "user".into(), gen, tenant: crate::tenants::of_name(sub).map(str::to_string), exp: 0, iat: 0 }
    }

    #[test]
    fn names_are_plain_and_the_system_s_are_not_for_users() {
        for good in ["ana", "ana.perez", "op-1", "a_b", "9lives", "ab"] {
            assert_eq!(wrong_with_name(good), None, "{good}");
        }
        for bad in ["admin", "root", "guest", "a", "Ana", "ana perez", ".ana", "-x", "ana/..", "ñu", "", &"x".repeat(33)] {
            assert!(wrong_with_name(bad).is_some(), "{bad:?}");
        }
    }

    #[test]
    fn a_session_ends_when_its_user_changes() {
        let mut users = HashMap::new();
        users.insert("ana".to_string(), user("ana", ROLE_OPERATOR));
        assert!(still_good(&session("ana", ROLE_OPERATOR, 3), &users, 0));
        // Another password, role or a disabling moved the generation on.
        assert!(!still_good(&session("ana", ROLE_OPERATOR, 2), &users, 0));
        // A session that claims more than the user has.
        assert!(!still_good(&session("ana", ROLE_ADMIN, 3), &users, 0));
        // Someone who is not a user: what any name got before users existed.
        assert!(!still_good(&session("guest", ROLE_VIEWER, 0), &users, 0));
        assert!(!still_good(&session("luis", ROLE_VIEWER, 0), &users, 0));
        users.get_mut("ana").unwrap().active = false;
        assert!(!still_good(&session("ana", ROLE_OPERATOR, 3), &users, 0));
    }

    #[test]
    fn the_administrator_s_sessions_end_with_the_password() {
        let nobody = HashMap::new();
        // Sessions from before generations existed carry none: zero.
        assert!(still_good(&session("admin", ROLE_ADMIN, 0), &nobody, 0));
        assert!(still_good(&session("root", ROLE_ADMIN, 2), &nobody, 2));
        assert!(!still_good(&session("admin", ROLE_ADMIN, 1), &nobody, 2));
        assert!(!still_good(&session("admin", ROLE_VIEWER, 2), &nobody, 2));
    }

    #[test]
    fn five_wrong_passwords_make_a_name_wait() {
        let start = Instant::now();
        let mut tries = Tries::default();
        for _ in 0..4 {
            assert!(!tries.wrong(start));
            assert_eq!(tries.waiting(start), None);
        }
        assert!(tries.wrong(start));
        assert_eq!(tries.waiting(start), Some(30));
        assert_eq!(tries.waiting(start + Duration::from_secs(29)), Some(1));
        assert_eq!(tries.waiting(start + Duration::from_secs(30)), None);
        // And the count starts again.
        assert!(!tries.wrong(start + Duration::from_secs(31)));
    }

    #[test]
    fn users_are_read_from_the_record_and_what_is_not_one_is_left() {
        let ana = user("ana", ROLE_VIEWER);
        let users = from_record(vec![("auth/users/ana".into(), json!(ana)), ("auth/users/x".into(), json!("not a user"))]);
        assert_eq!(users.len(), 1);
        assert_eq!(users["ana"], ana);
        // One written before a field existed still reads.
        let old: User = serde_json::from_value(json!({ "name": "b2", "role": "viewer", "password": "h", "created": "2026-12-16T00:00:00Z" })).unwrap();
        assert!(old.active && old.generation == 0);
    }

    #[test]
    fn a_user_from_before_there_were_sources_reads_back_as_it_was_kept() {
        // What is kept is replaced only over what was read: a field that
        // appeared on reading would make every change look like someone
        // else's.
        let kept = json!({ "name": "ana", "role": "viewer", "password": "x", "active": true, "generation": 2, "created": "2026-12-16T00:00:00Z", "lastLogin": null });
        let user: User = serde_json::from_value(kept.clone()).unwrap();
        assert_eq!((user.source.clone(), user.left.clone()), (None, None));
        assert_eq!(json!(user), kept);
    }

    #[test]
    fn nothing_typed_is_the_password_of_someone_a_source_vouches_for() {
        let mut user: User = serde_json::from_value(json!({ "name": "ana", "role": "viewer", "password": "", "created": "2026-12-16T00:00:00Z" })).unwrap();
        user.source = Some("office".into());
        assert!(!verify_password(&user.password, ""));
        assert!(!verify_password(&user.password, "anything at all"));
        assert!(password_is_elsewhere(&user).is_err());
    }
}
