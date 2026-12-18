//! Where a password is checked, besides here.
//!
//! A source is a directory that knows people and the groups they are in.
//! Caimanos asks it two things: whether a password is that person's, and
//! which groups they belong to. What someone may do is still decided here:
//! each source carries a table that gives a role to a group, and whoever is
//! in no group of the table does not come in. Nothing is ever written to a
//! directory.
//!
//! The users Caimanos keeps itself come first. A name that is one of them
//! is checked against what is kept here and nowhere else: its password is
//! never sent to a directory. And the administrator the node was set up
//! with never depends on one, so a directory that is down locks nobody out
//! of the cluster.
//!
//! Someone who comes in through a source gets a user of their own, without
//! a password, that remembers the source and the role. That is what an
//! administrator sees and can disable, and what the sessions hang on: the
//! node that leads asks the directory again every few minutes, and whoever
//! is gone from it, or has another role now, has their sessions ended.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::Path;
use axum::http::StatusCode;
use axum::{Extension, Json};
use caiman_cluster::types::Command;
use chrono::{DateTime, Utc};
use ldap3::{LdapConnAsync, LdapConnSettings, Scope, SearchEntry};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::users::{self, User};
use super::{refuse, Claims, ErrResp, ROLE_ADMIN, ROLE_OPERATOR, ROLE_VIEWER};
use crate::events::{self, Level};

pub const PREFIX: &str = "auth/sources/";
pub const KIND_LDAP: &str = "ldap";
/// An Active Directory domain: asked over LDAP as any directory is, with
/// what a domain has that a plain directory has not. People are found by
/// their logon name, groups count through the groups they are in, and the
/// domain says when an account is disabled, locked or expired.
pub const KIND_AD: &str = "ad";
/// The accounts of the node itself, asked through PAM: whatever the
/// system checks a password against. It is each node's own: an account
/// signs in on the nodes that have it. caiman-api is one static
/// executable and cannot load PAM, so a small program beside it asks.
pub const KIND_PAM: &str = "pam";
const PAM_HELPERS: [&str; 3] = ["/usr/local/bin/caiman-pam", "/usr/libexec/caiman-pam", "/usr/lib/caiman/caiman-pam"];
/// What PAM is asked as. Made the first time, for the system's usual
/// checks, and left alone if an administrator wrote another.
const PAM_SERVICE_FILE: &str = "/etc/pam.d/caiman";
const PAM_SERVICE: &str = "# Written by Caimanos: how the accounts of this node sign in to it.\n@include common-auth\n@include common-account\n";
const LOGON_NAME: &str = "sAMAccountName";
/// "In this group, directly or through groups that are in it."
const IN_CHAIN: &str = "1.2.840.113556.1.4.1941";
/// The bit of `userAccountControl` that says an account is disabled.
const ACCOUNT_DISABLED: u32 = 2;
const BY_MEMBER_OF: &str = "memberof";
const BY_SEARCH: &str = "search";
const TO_CONNECT: Duration = Duration::from_secs(5);
const TO_ANSWER: Duration = Duration::from_secs(10);
/// How often the directories are asked again about who is signed in.
const ASKED_AGAIN_EVERY: Duration = Duration::from_secs(300);
/// Someone who has not signed in for this long has no session left.
const A_SESSION_LASTS: i64 = 24;

type Refused = (StatusCode, Json<ErrResp>);

fn yes() -> bool {
    true
}
fn uid() -> String {
    "uid".into()
}
fn member_of() -> String {
    "memberOf".into()
}
fn by_member_of() -> String {
    BY_MEMBER_OF.into()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupRole {
    /// The group's name, or all of its DN.
    pub group: String,
    pub role: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Source {
    pub name: String,
    pub kind: String,
    /// Sources are asked in this order, the lowest first.
    #[serde(default)]
    pub order: u32,
    #[serde(default = "yes")]
    pub active: bool,
    /// `ldaps://host[:port]` or `ldap://host[:port]`, tried in turn.
    pub servers: Vec<String>,
    /// Over `ldap://`: encrypt before anything is sent.
    #[serde(default)]
    pub start_tls: bool,
    /// Over `ldap://`: send everything, passwords too, as it is. Only when
    /// an administrator asked for it in so many words.
    #[serde(default)]
    pub plaintext: bool,
    /// Under which entry people are looked for.
    pub base: String,
    /// The attribute that holds what someone types as their name.
    #[serde(default = "uid")]
    pub name_attr: String,
    /// The account Caimanos looks people up with. None: without one.
    #[serde(default)]
    pub bind_dn: Option<String>,
    /// Never given back by the API.
    #[serde(default)]
    pub bind_password: Option<String>,
    /// How someone's groups are found: `memberof` reads them from the
    /// person, `search` looks for the groups that name the person.
    #[serde(default = "by_member_of")]
    pub groups_by: String,
    #[serde(default = "member_of")]
    pub group_attr: String,
    /// With `search`: under which entry groups are looked for.
    #[serde(default)]
    pub group_base: Option<String>,
    /// The authority that signs the servers' certificates, in PEM. None:
    /// the authorities the node already trusts.
    #[serde(default)]
    pub ca: Option<String>,
    #[serde(default)]
    pub roles: Vec<GroupRole>,
    /// Of an Active Directory: the domain, as in `ana@example.org`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    /// Of an Active Directory: its short name, as in `EXAMPLE\ana`. None:
    /// the first part of the domain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub netbios: Option<String>,
    pub created: DateTime<Utc>,
}

fn rank(role: &str) -> u8 {
    match role {
        ROLE_ADMIN => 3,
        ROLE_OPERATOR => 2,
        ROLE_VIEWER => 1,
        _ => 0,
    }
}

/// What a DN is called for short: the value of its first part.
fn short_name(dn: &str) -> &str {
    let first = dn.split(',').next().unwrap_or(dn);
    first.split_once('=').map_or(first, |(_, value)| value).trim()
}

impl Source {
    /// The role of someone who is in `groups`: the highest the table gives
    /// to any of them. None when the table gives them nothing.
    pub fn role_for(&self, groups: &[String]) -> Option<&str> {
        let same = |a: &str, b: &str| a.trim().eq_ignore_ascii_case(b.trim());
        self.roles
            .iter()
            .filter(|row| groups.iter().any(|g| same(g, &row.group) || same(short_name(g), &row.group)))
            .map(|row| row.role.as_str())
            .max_by_key(|role| rank(role))
    }

    fn is_the_node_s(&self) -> bool {
        self.kind == KIND_PAM
    }

    fn is_a_domain(&self) -> bool {
        self.kind == KIND_AD
    }

    /// The short name of the domain, as someone types it before a `\`.
    fn short_domain(&self) -> Option<&str> {
        self.netbios.as_deref().or_else(|| self.domain.as_deref().and_then(|d| d.split('.').next()))
    }

    fn sends_passwords_in_the_clear(&self) -> bool {
        self.plaintext && self.servers.iter().any(|s| s.starts_with("ldap://"))
    }
}

/// The sources in what the cluster's record holds under [`PREFIX`].
pub fn from_record(entries: Vec<(String, Value)>) -> HashMap<String, Source> {
    entries
        .into_iter()
        .filter_map(|(_, value)| serde_json::from_value::<Source>(value).ok())
        .map(|source| (source.name.clone(), source))
        .collect()
}

fn known() -> Vec<Source> {
    let mut all: Vec<Source> = super::of_the_cluster().read().unwrap().sources.values().cloned().collect();
    all.sort_by(|a, b| (a.order, &a.name).cmp(&(b.order, &b.name)));
    all
}

/// Whether `name` is the name of a source.
pub fn is_one(name: &str) -> bool {
    find(name).is_some()
}

fn find(name: &str) -> Option<Source> {
    super::of_the_cluster().read().unwrap().sources.get(name).cloned()
}

/// The source as the cluster's record has it this moment. What a node
/// remembers of the record can be a couple of seconds old, and a role
/// taken from a group a moment ago must not be given by another node.
async fn as_it_is_now(name: &str) -> Option<Source> {
    match crate::cluster::current().await {
        Some(cluster) => cluster.get(&format!("{PREFIX}{name}")).await.and_then(|value| serde_json::from_value(value).ok()),
        None => find(name),
    }
}

// ---- what is asked of a source before it is kept ---------------------------------------

fn is_attribute(text: &str) -> bool {
    !text.is_empty() && text.len() <= 64 && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
}

fn authorities(pem: &str) -> Result<tokio_rustls::rustls::RootCertStore, String> {
    use tokio_rustls::rustls::pki_types::{pem::PemObject, CertificateDer};
    let mut store = tokio_rustls::rustls::RootCertStore::empty();
    for cert in CertificateDer::pem_slice_iter(pem.as_bytes()) {
        let cert = cert.map_err(|e| format!("the certificate of the authority cannot be read: {e}"))?;
        store.add(cert).map_err(|e| format!("the certificate of the authority is not one that can be trusted: {e}"))?;
    }
    if store.is_empty() {
        return Err("the certificate of the authority holds no certificate: it is expected in PEM, from -----BEGIN CERTIFICATE-----".into());
    }
    Ok(store)
}

/// Why `source` cannot be kept, if it cannot.
fn wrong_with(source: &Source) -> Option<String> {
    if let Some(why) = users::wrong_with_plain_name(&source.name) {
        return Some(format!("the name of a source: {why}"));
    }
    if source.name == "local" {
        return Some("local is the name of the users Caimanos keeps itself".into());
    }
    if ![KIND_LDAP, KIND_AD, KIND_PAM].contains(&source.kind.as_str()) {
        return Some(format!("a source is of kind {KIND_LDAP}, {KIND_AD} or {KIND_PAM}; \"{}\" is none of them", source.kind));
    }
    if source.is_the_node_s() {
        // Nothing of a directory: there is no server to reach.
        let of_a_directory = !source.servers.is_empty()
            || source.start_tls
            || source.plaintext
            || !source.base.is_empty()
            || source.bind_dn.is_some()
            || source.bind_password.is_some()
            || source.ca.is_some()
            || source.domain.is_some()
            || source.netbios.is_some()
            || source.group_base.is_some();
        if of_a_directory {
            return Some("the accounts of the node have no server, base, account or certificate: only the roles of their groups".into());
        }
        return wrong_with_the_roles(source);
    }
    if source.is_a_domain() {
        let is_label = |l: &str| !l.is_empty() && l.len() <= 63 && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
        if !source.domain.as_deref().is_some_and(|d| d.len() <= 253 && d.contains('.') && d.split('.').all(is_label)) {
            return Some("an Active Directory source is given its domain, such as example.org".into());
        }
        if source.netbios.as_deref().is_some_and(|n| !is_label(n) || n.len() > 15) {
            return Some("the short name of a domain has up to 15 letters, digits and '-'".into());
        }
        if source.plaintext {
            return Some("a domain is not asked in the clear: it would refuse a password sent that way. Use ldaps://, or StartTLS".into());
        }
        if source.bind_dn.is_none() {
            return Some("a domain does not let anyone look people up without an account: give one that can only read, such as reader@example.org".into());
        }
    } else if source.domain.is_some() || source.netbios.is_some() {
        return Some("a domain and its short name are of an Active Directory source".into());
    }
    if source.servers.is_empty() || source.servers.len() > 8 {
        return Some("a source has from 1 to 8 servers".into());
    }
    for server in &source.servers {
        let rest = server.strip_prefix("ldaps://").or_else(|| server.strip_prefix("ldap://"));
        let fine = rest.is_some_and(|host| !host.is_empty() && host.chars().all(|c| c.is_ascii_alphanumeric() || ".-:[]".contains(c)));
        if !fine {
            return Some(format!("\"{server}\" is not a server: it is written ldaps://host, ldaps://host:port or ldap://host"));
        }
    }
    if source.servers.iter().any(|s| s.starts_with("ldap://")) {
        if source.start_tls && source.plaintext {
            return Some("over ldap:// it is either StartTLS or sending everything in the clear, not both".into());
        }
        if !source.start_tls && !source.plaintext {
            return Some(
                "over ldap:// every password would cross the network as it is typed. Use ldaps://, or ask for StartTLS; to send them in the clear all the same, it has to be asked for in so many words".into(),
            );
        }
    } else if source.start_tls || source.plaintext {
        return Some("StartTLS and sending in the clear are for ldap:// servers; ldaps:// is encrypted from the start".into());
    }
    if source.base.trim().is_empty() || !source.base.contains('=') {
        return Some("the base is the entry people are looked for under, such as ou=people,dc=example,dc=org".into());
    }
    if !is_attribute(&source.name_attr) || !is_attribute(&source.group_attr) {
        return Some("an attribute is named with letters, digits, '-' and '.'".into());
    }
    if ![BY_MEMBER_OF, BY_SEARCH].contains(&source.groups_by.as_str()) {
        return Some(format!("groups are found by {BY_MEMBER_OF} or by {BY_SEARCH}"));
    }
    match (&source.bind_dn, &source.bind_password) {
        (Some(dn), Some(password)) if !dn.trim().is_empty() && !password.is_empty() => {}
        (None, None) => {}
        _ => return Some("the account that looks people up takes a DN and a password, both or neither".into()),
    }
    if let Some(pem) = &source.ca {
        if let Err(why) = authorities(pem) {
            return Some(why);
        }
    }
    wrong_with_the_roles(source)
}

fn wrong_with_the_roles(source: &Source) -> Option<String> {
    for row in &source.roles {
        if row.group.trim().is_empty() {
            return Some("a group has a name".into());
        }
        if !users::is_role(&row.role) {
            return Some(format!("\"{}\" is not a role: there are {ROLE_ADMIN}, {ROLE_OPERATOR} and {ROLE_VIEWER}", row.role));
        }
    }
    None
}

// ---- asking the node itself ------------------------------------------------------------

fn pam_helper() -> Option<String> {
    if let Ok(given) = std::env::var("CAIMAN_PAM_HELPER") {
        return Some(given).filter(|path| std::path::Path::new(path).is_file());
    }
    PAM_HELPERS.iter().find(|path| std::path::Path::new(path).is_file()).map(|path| path.to_string())
}

const NO_HELPER: &str = "this node has no caiman-pam, the program that asks PAM: it comes with Caimanos on Debian, beside caiman-api";

/// Ask this node's PAM about `name`, through the program that can.
async fn ask_the_node(name: &str, password: Option<&str>) -> Result<Answer, String> {
    use tokio::io::AsyncWriteExt;
    let helper = pam_helper().ok_or(NO_HELPER)?;
    if !std::path::Path::new(PAM_SERVICE_FILE).exists() {
        std::fs::write(PAM_SERVICE_FILE, PAM_SERVICE).map_err(|e| format!("{PAM_SERVICE_FILE} could not be written: {e}"))?;
    }
    // The name is an argument, and by now made of letters, digits, '.',
    // '-' and '_' and not starting with '-'. The password never is one:
    // anyone on the node can read a command line.
    let mut child = tokio::process::Command::new(&helper)
        .arg(if password.is_some() { "check" } else { "groups" })
        .arg(name)
        .env_clear()
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("{helper} could not be started: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        // One that ended already (nobody of that name) reads nothing.
        let _ = stdin.write_all(format!("{}\n", password.unwrap_or_default()).as_bytes()).await;
    }
    let done = tokio::time::timeout(Duration::from_secs(30), child.wait_with_output())
        .await
        .map_err(|_| "PAM did not answer in 30 seconds".to_string())?
        .map_err(|e| format!("{helper} could not be waited for: {e}"))?;
    match done.status.code() {
        Some(0) => {
            let groups = String::from_utf8_lossy(&done.stdout).lines().map(str::trim).filter(|g| !g.is_empty()).map(str::to_string).collect();
            Ok(Answer::Known { dn: name.to_string(), groups })
        }
        Some(1) => Ok(Answer::Wrong),
        Some(2) => Ok(Answer::Unknown),
        Some(3) => Ok(Answer::Shut("the node keeps the account out: it is expired or locked there")),
        other => Err(format!("PAM could not be asked on this node (caiman-pam ended with {other:?})")),
    }
}

// ---- asking a directory ----------------------------------------------------------------

/// What a directory says of a name, and of a password if one was given.
#[derive(Debug, PartialEq)]
pub enum Answer {
    /// It has nobody of that name.
    Unknown,
    /// It has, and the password is not theirs.
    Wrong,
    /// It has, the password (if any was given) is theirs, and these are
    /// the groups they are in.
    Known { dn: String, groups: Vec<String> },
    /// It has, and it does not let them in, whatever the password: the
    /// account is disabled, locked or expired there. Why, in words.
    Shut(&'static str),
}

/// What an Active Directory means by the code it gives with a refused
/// password. None: the password is not theirs, or there is nobody.
fn why_shut(text: &str) -> Option<&'static str> {
    let code = text.split("data ").nth(1)?.split(|c: char| !c.is_ascii_hexdigit()).next()?;
    match code {
        "533" => Some("the account is disabled in the directory"),
        "775" => Some("the account is locked in the directory, after too many wrong passwords there"),
        "532" => Some("the password has expired in the directory: it is changed there"),
        "773" => Some("the directory wants the password changed before it lets the account in: it is changed there"),
        "701" => Some("the account has expired in the directory"),
        "530" | "531" => Some("the directory does not let the account in at this hour or from this machine"),
        _ => None,
    }
}

fn told(e: ldap3::LdapError) -> String {
    match e {
        ldap3::LdapError::LdapResult { result } => format!("the directory answered {} ({})", result.rc, result.text.trim()),
        other => other.to_string(),
    }
}

async fn connected(source: &Source) -> Result<ldap3::Ldap, String> {
    let mut why_not = Vec::new();
    for server in &source.servers {
        let plain = server.starts_with("ldap://");
        if plain && !source.start_tls && !source.plaintext {
            why_not.push(format!("{server}: not asked without encryption"));
            continue;
        }
        let mut settings = LdapConnSettings::new().set_conn_timeout(TO_CONNECT).set_starttls(plain && source.start_tls);
        if let Some(pem) = &source.ca {
            let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
            let config = tokio_rustls::rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map_err(|e| e.to_string())?
                .with_root_certificates(authorities(pem)?)
                .with_no_client_auth();
            settings = settings.set_config(Arc::new(config));
        }
        match LdapConnAsync::with_settings(settings, server).await {
            Ok((conn, ldap)) => {
                ldap3::drive!(conn);
                return Ok(ldap);
            }
            Err(e) => why_not.push(format!("{server}: {e}")),
        }
    }
    Err(why_not.join("; "))
}

/// Ask `source` about `name`. With a password, also whether it is theirs;
/// it is never tried empty, which many directories take for nobody at all
/// and let in.
pub async fn ask(source: &Source, name: &str, password: Option<&str>) -> Result<Answer, String> {
    if password.is_some_and(str::is_empty) {
        return Ok(Answer::Wrong);
    }
    if source.is_the_node_s() {
        return ask_the_node(name, password).await;
    }
    let mut ldap = connected(source).await?;
    let answer = asked(&mut ldap, source, name, password).await;
    let _ = ldap.unbind().await;
    answer
}

async fn asked(ldap: &mut ldap3::Ldap, source: &Source, name: &str, password: Option<&str>) -> Result<Answer, String> {
    if let (Some(dn), Some(secret)) = (&source.bind_dn, &source.bind_password) {
        let bound = ldap.with_timeout(TO_ANSWER).simple_bind(dn, secret).await.map_err(told)?;
        if bound.rc != 0 {
            return Err(format!("the directory refused the account that looks people up ({})", bound.rc));
        }
    }
    // What was typed goes into the question escaped: it is a name, never
    // a piece of the question.
    let who = if source.is_a_domain() {
        format!("(&(objectCategory=person)(objectClass=user)({LOGON_NAME}={}))", ldap3::ldap_escape(name))
    } else {
        format!("({}={})", source.name_attr, ldap3::ldap_escape(name))
    };
    let mut wanted = vec![source.name_attr.as_str()];
    if source.is_a_domain() {
        wanted = vec![LOGON_NAME, "userAccountControl"];
    } else if source.groups_by == BY_MEMBER_OF {
        wanted.push(source.group_attr.as_str());
    }
    let (found, _) = ldap
        .with_timeout(TO_ANSWER)
        .search(&source.base, Scope::Subtree, &who, wanted)
        .await
        .map_err(told)?
        .success()
        .map_err(told)?;
    let mut people: Vec<SearchEntry> = found.into_iter().filter(|entry| !entry.is_ref()).map(SearchEntry::construct).collect();
    let person = match people.len() {
        0 => return Ok(Answer::Unknown),
        1 => people.remove(0),
        more => return Err(format!("{more} entries of the directory have that name: the base or the attribute of the name is too wide")),
    };
    let disabled = source.is_a_domain()
        && person
            .attrs
            .iter()
            .filter(|(attr, _)| attr.eq_ignore_ascii_case("userAccountControl"))
            .flat_map(|(_, values)| values.iter())
            .filter_map(|v| v.parse::<u32>().ok())
            .any(|flags| flags & ACCOUNT_DISABLED != 0);
    let groups = if source.is_a_domain() {
        // Every group they are in, directly or through another group. The
        // one a domain puts everyone in ("Domain Users") is not among
        // them: it is not a membership the directory lists.
        let through = format!("(&(objectClass=group)(member:{IN_CHAIN}:={}))", ldap3::ldap_escape(person.dn.as_str()));
        let (found, _) = ldap.with_timeout(TO_ANSWER).search(&source.base, Scope::Subtree, &through, vec!["cn"]).await.map_err(told)?.success().map_err(told)?;
        found.into_iter().filter(|entry| !entry.is_ref()).map(|entry| SearchEntry::construct(entry).dn).collect()
    } else if source.groups_by == BY_MEMBER_OF {
        person.attrs.iter().filter(|(attr, _)| attr.eq_ignore_ascii_case(&source.group_attr)).flat_map(|(_, values)| values.clone()).collect()
    } else {
        let dn = ldap3::ldap_escape(person.dn.as_str());
        let names = format!("(|(member={dn})(uniqueMember={dn})(memberUid={}))", ldap3::ldap_escape(name));
        let under = source.group_base.as_deref().unwrap_or(&source.base);
        let (found, _) = ldap.with_timeout(TO_ANSWER).search(under, Scope::Subtree, &names, vec!["cn"]).await.map_err(told)?.success().map_err(told)?;
        found.into_iter().filter(|entry| !entry.is_ref()).map(|entry| SearchEntry::construct(entry).dn).collect()
    };
    if let Some(password) = password {
        // The same connection, now as the person: it is theirs if the
        // directory lets them in with it.
        let bound = ldap.with_timeout(TO_ANSWER).simple_bind(&person.dn, password).await.map_err(told)?;
        match bound.rc {
            0 => {}
            49 => return Ok(why_shut(&bound.text).filter(|_| source.is_a_domain()).map_or(Answer::Wrong, Answer::Shut)),
            other => return Err(format!("the directory would not say whether the password is right: it answered {other} ({})", bound.text.trim())),
        }
    }
    if disabled {
        return Ok(Answer::Shut("the account is disabled in the directory"));
    }
    Ok(Answer::Known { dn: person.dn, groups })
}

// ---- signing in ------------------------------------------------------------------------

/// Whether there is any source to ask.
pub fn any() -> bool {
    super::of_the_cluster().read().unwrap().sources.values().any(|s| s.active)
}

/// Who was typed, and the source they named if they named one:
/// `name@source`, or of a domain `name@example.org` and `EXAMPLE\name`.
fn named(typed: &str) -> (String, Option<Source>) {
    named_among(typed, &known())
}

fn named_among(typed: &str, sources: &[Source]) -> (String, Option<Source>) {
    let same = |a: Option<&str>, b: &str| a.is_some_and(|a| a.eq_ignore_ascii_case(b));
    if let Some((name, after)) = typed.rsplit_once('@') {
        let of = sources.iter().find(|s| s.name == after.to_lowercase()).or_else(|| sources.iter().find(|s| s.is_a_domain() && same(s.domain.as_deref(), after)));
        if let Some(source) = of {
            return (name.to_lowercase(), Some(source.clone()));
        }
    }
    if let Some((before, name)) = typed.split_once('\\') {
        if let Some(source) = sources.iter().find(|s| s.is_a_domain() && same(s.short_domain(), before)) {
            return (name.to_lowercase(), Some(source.clone()));
        }
    }
    (typed.to_lowercase(), None)
}

fn does_not_answer(source: &Source, why: &str) {
    static LAST: std::sync::OnceLock<std::sync::Mutex<HashMap<String, std::time::Instant>>> = std::sync::OnceLock::new();
    tracing::warn!("the directory {} does not answer: {why}", source.name);
    let mut last = LAST.get_or_init(Default::default).lock().unwrap();
    let now = std::time::Instant::now();
    // Said in what happened, but not at every attempt of everyone.
    if last.get(&source.name).is_none_or(|at| now.duration_since(*at) > ASKED_AGAIN_EVERY) {
        last.insert(source.name.clone(), now);
        let short: String = why.chars().take(200).collect();
        events::note(
            Level::Warn,
            None,
            format!("The source {} does not answer this node: whoever signs in through it cannot come in now. Sessions already open go on. ({short})", source.name),
        );
    }
}

/// Sign in someone who is not a user Caimanos keeps itself. None: no
/// source has anyone of that name.
pub async fn sign_in(typed: &str, password: &str) -> Option<Result<User, Refused>> {
    let wrong = || refuse(StatusCode::UNAUTHORIZED, "Invalid credentials");
    let (name, wanted) = named(typed);
    // A name that could not be a user's is nobody's.
    if users::wrong_with_plain_name(&name).is_some() {
        return None;
    }
    if password.is_empty() {
        return Some(Err(wrong()));
    }
    // Whoever came in through a source once is that source's: the same
    // name in another directory is someone else.
    let theirs = users::find(&name).and_then(|user| user.source);
    let to_ask: Vec<Source> = match (theirs, wanted) {
        (Some(theirs), wanted) => {
            if wanted.is_some_and(|w| w.name != theirs) {
                return Some(Err(wrong()));
            }
            find(&theirs).into_iter().filter(|s| s.active).collect()
        }
        (None, Some(wanted)) => Some(wanted).into_iter().filter(|s| s.active).collect(),
        (None, None) => known().into_iter().filter(|s| s.active).collect(),
    };
    let mut silent = None;
    for source in to_ask {
        match ask(&source, &name, Some(password)).await {
            Ok(Answer::Unknown) => {}
            Ok(Answer::Wrong) => {
                users::wrong_password(typed);
                return Some(Err(wrong()));
            }
            Ok(Answer::Known { groups, .. }) => {
                users::right_password(typed);
                // The roles are read again, from the record itself.
                let Some(source) = as_it_is_now(&source.name).await.filter(|s| s.active) else {
                    return Some(Err(wrong()));
                };
                // Only someone with the right password is told.
                let Some(role) = source.role_for(&groups) else {
                    return Some(Err(refuse(
                        StatusCode::FORBIDDEN,
                        "This account is valid, but it has no role in Caimanos: an administrator gives a role to one of the groups it is in",
                    )));
                };
                return Some(users::came_through(&name, &source.name, role).await);
            }
            Ok(Answer::Shut(why)) => {
                let said: String = why.chars().next().map(|c| c.to_uppercase().collect::<String>() + &why[c.len_utf8()..]).unwrap_or_default();
                return Some(Err(refuse(StatusCode::FORBIDDEN, &said)));
            }
            Err(why) => {
                does_not_answer(&source, &why);
                silent = Some(source.name);
            }
        }
    }
    silent.map(|source| {
        Err(refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            &format!("The source {source} does not answer: whoever signs in through it cannot come in right now"),
        ))
    })
}

// ---- asking again ----------------------------------------------------------------------

/// Ask the directories again about everyone who came in through them and
/// may still have a session: whoever is gone, or has no role left, has
/// their sessions ended, and whoever has another role gets it. A directory
/// that does not answer ends nobody's session.
///
/// Returns how many were asked about, how many changed, and the sources
/// that did not answer.
pub async fn ask_again(only: Option<&str>) -> (usize, usize, Vec<String>) {
    let (mut asked, mut changed, mut silent) = (0, 0, Vec::<String>::new());
    let since = Utc::now() - chrono::Duration::hours(A_SESSION_LASTS);
    let mut people: Vec<User> = users::all().into_iter().filter(|u| u.source.is_some() && u.active && u.left.is_none()).collect();
    people.sort_by(|a, b| a.name.cmp(&b.name));
    for user in people {
        let of = user.source.clone().unwrap_or_default();
        if only.is_some_and(|only| only != of) || silent.contains(&of) {
            continue;
        }
        if user.last_login.unwrap_or(user.created) < since {
            continue;
        }
        // The node's own accounts are each node's: the one that leads
        // cannot speak for the node someone signed in on.
        let Some(source) = find(&of).filter(|s| s.active && !s.is_the_node_s()) else { continue };
        asked += 1;
        let now = match ask(&source, &user.name, None).await {
            Err(why) => {
                does_not_answer(&source, &why);
                silent.push(of);
                continue;
            }
            Ok(Answer::Known { groups, .. }) => source.role_for(&groups).map(str::to_string).ok_or("it is in no group that has a role any more"),
            Ok(Answer::Shut(why)) => Err(why),
            Ok(_) => Err("it is no longer in the directory"),
        };
        match now {
            Ok(role) if role == user.role => {}
            Ok(role) => changed += usize::from(users::has_another_role(&user.name, &role).await),
            Err(why) => changed += usize::from(users::left(&user.name, why).await),
        }
    }
    (asked, changed, silent)
}

/// Every few minutes, on the node that leads, or on a node that is alone.
pub async fn run() {
    loop {
        tokio::time::sleep(ASKED_AGAIN_EVERY).await;
        let mine = match crate::cluster::current().await {
            Some(cluster) => cluster.status().leader == Some(cluster.id()),
            None => !crate::cluster::is_member(),
        };
        if mine && any() {
            ask_again(None).await;
        }
    }
}

// ---- keeping them ----------------------------------------------------------------------

fn not_now(why: impl std::fmt::Display) -> Refused {
    refuse(StatusCode::SERVICE_UNAVAILABLE, &format!("the cluster cannot be changed right now: {why}"))
}

async fn keep(source: &Source) -> Result<(), Refused> {
    match crate::cluster::current().await {
        Some(cluster) => {
            let put = Command::Put { key: format!("{PREFIX}{}", source.name), value: json!(source) };
            cluster.write(put).await.map_err(|e| not_now(format!("{e:#}")))?;
        }
        None => {
            if crate::cluster::is_member() {
                return Err(not_now("this node has not taken its place in the cluster yet"));
            }
            users::change_file(|all| {
                all.sources.retain(|s| s.name != source.name);
                all.sources.push(source.clone());
            })
            .map_err(|e| refuse(StatusCode::INTERNAL_SERVER_ERROR, &format!("the source could not be saved: {e}")))?;
        }
    }
    super::of_the_cluster().write().unwrap().sources.insert(source.name.clone(), source.clone());
    Ok(())
}

async fn forget(name: &str) -> Result<(), Refused> {
    match crate::cluster::current().await {
        Some(cluster) => {
            cluster.write(Command::Delete { key: format!("{PREFIX}{name}") }).await.map_err(|e| not_now(format!("{e:#}")))?;
        }
        None => {
            if crate::cluster::is_member() {
                return Err(not_now("this node has not taken its place in the cluster yet"));
            }
            users::change_file(|all| all.sources.retain(|s| s.name != name))
                .map_err(|e| refuse(StatusCode::INTERNAL_SERVER_ERROR, &format!("the source could not be removed: {e}")))?;
        }
    }
    super::of_the_cluster().write().unwrap().sources.remove(name);
    Ok(())
}

// ---- the API ---------------------------------------------------------------------------

fn shown(source: &Source) -> Value {
    let users = users::all().into_iter().filter(|u| u.source.as_deref() == Some(&source.name)).count();
    json!({
        "name": source.name,
        "kind": source.kind,
        "order": source.order,
        "active": source.active,
        "servers": source.servers,
        "startTls": source.start_tls,
        "plaintext": source.plaintext,
        "passwordsInTheClear": source.sends_passwords_in_the_clear(),
        "base": source.base,
        "nameAttr": source.name_attr,
        "bindDn": source.bind_dn,
        // Whether there is one. Which one is never said.
        "bindPassword": source.bind_password.is_some(),
        "groupsBy": source.groups_by,
        "groupAttr": source.group_attr,
        "groupBase": source.group_base,
        "ca": source.ca.is_some(),
        "domain": source.domain,
        "netbios": source.short_domain().filter(|_| source.is_a_domain()),
        "roles": source.roles,
        "users": users,
        "created": source.created,
    })
}

fn there_is(name: &str) -> Result<Source, Refused> {
    find(name).ok_or_else(|| refuse(StatusCode::NOT_FOUND, &format!("there is no source {name}")))
}

/// `GET /api/auth/sources`
pub async fn list() -> Json<Value> {
    Json(json!({ "sources": known().iter().map(shown).collect::<Vec<_>>() }))
}

/// What can be said of a source when it is made, and changed afterwards.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Said {
    pub name: Option<String>,
    pub kind: Option<String>,
    pub order: Option<u32>,
    pub active: Option<bool>,
    pub servers: Option<Vec<String>>,
    pub start_tls: Option<bool>,
    pub plaintext: Option<bool>,
    pub base: Option<String>,
    pub name_attr: Option<String>,
    /// An empty one: look people up without an account.
    pub bind_dn: Option<String>,
    pub bind_password: Option<String>,
    pub groups_by: Option<String>,
    pub group_attr: Option<String>,
    pub group_base: Option<String>,
    /// An empty one: the authorities the node already trusts.
    pub ca: Option<String>,
    pub roles: Option<Vec<GroupRole>>,
    pub domain: Option<String>,
    pub netbios: Option<String>,
}

fn with(mut source: Source, said: Said) -> Source {
    let some = |text: String| Some(text.trim().to_string()).filter(|t| !t.is_empty());
    if let Some(order) = said.order {
        source.order = order;
    }
    if let Some(active) = said.active {
        source.active = active;
    }
    if let Some(servers) = said.servers {
        source.servers = servers.into_iter().map(|s| s.trim().trim_end_matches('/').to_string()).collect();
    }
    if let Some(start_tls) = said.start_tls {
        source.start_tls = start_tls;
    }
    if let Some(plaintext) = said.plaintext {
        source.plaintext = plaintext;
    }
    if let Some(base) = said.base {
        source.base = base.trim().to_string();
    }
    if let Some(attr) = said.name_attr {
        source.name_attr = attr.trim().to_string();
    }
    if let Some(dn) = said.bind_dn {
        source.bind_dn = some(dn);
        if source.bind_dn.is_none() {
            source.bind_password = None;
        }
    }
    if let Some(password) = said.bind_password {
        source.bind_password = Some(password).filter(|p| !p.is_empty());
    }
    if let Some(by) = said.groups_by {
        source.groups_by = by.trim().to_lowercase();
    }
    if let Some(attr) = said.group_attr {
        source.group_attr = attr.trim().to_string();
    }
    if let Some(base) = said.group_base {
        source.group_base = some(base);
    }
    if let Some(ca) = said.ca {
        source.ca = some(ca);
    }
    if let Some(domain) = said.domain {
        source.domain = some(domain.to_lowercase());
    }
    if let Some(netbios) = said.netbios {
        source.netbios = some(netbios);
    }
    if source.kind == KIND_AD {
        // A domain is asked the way domains are.
        source.name_attr = LOGON_NAME.into();
        if source.base.is_empty() {
            if let Some(domain) = &source.domain {
                source.base = domain.split('.').map(|part| format!("dc={part}")).collect::<Vec<_>>().join(",");
            }
        }
    }
    if let Some(roles) = said.roles {
        source.roles = roles.into_iter().map(|r| GroupRole { group: r.group.trim().to_string(), role: r.role.trim().to_lowercase() }).collect();
    }
    source
}

fn in_the_clear_said(source: &Source, by: &str) {
    if source.sends_passwords_in_the_clear() {
        events::note(
            Level::Warn,
            None,
            format!("The source {} asks its directory without encryption, because {by} asked for it: the password of whoever signs in through it crosses the network as it is typed.", source.name),
        );
    }
}

/// `POST /api/auth/sources`
pub async fn create(Extension(me): Extension<Claims>, Json(mut said): Json<Said>) -> Result<Json<Value>, Refused> {
    let name = said.name.take().unwrap_or_default().trim().to_string();
    let kind = said.kind.take().unwrap_or_else(|| KIND_LDAP.into());
    if find(&name).is_some() {
        return Err(refuse(StatusCode::CONFLICT, "there is already a source with that name"));
    }
    if users::find(&name).is_some() {
        // `name@source` would be read two ways.
        return Err(refuse(StatusCode::CONFLICT, "there is a user with that name: a source needs one of its own"));
    }
    let blank = Source {
        name,
        kind,
        order: known().iter().map(|s| s.order + 1).max().unwrap_or(1),
        active: true,
        servers: vec![],
        start_tls: false,
        plaintext: false,
        base: String::new(),
        name_attr: uid(),
        bind_dn: None,
        bind_password: None,
        groups_by: by_member_of(),
        group_attr: member_of(),
        group_base: None,
        ca: None,
        roles: vec![],
        domain: None,
        netbios: None,
        created: Utc::now(),
    };
    let roles_said = said.roles.is_some();
    let mut source = with(blank, said);
    if source.is_the_node_s() {
        source.groups_by = "node".into();
        source.name_attr = "name".into();
        source.group_attr = "group".into();
        if !roles_said {
            // The groups an administrator makes on the nodes for this.
            source.roles = [("caiman-admins", ROLE_ADMIN), ("caiman-operators", ROLE_OPERATOR), ("caiman-viewers", ROLE_VIEWER)]
                .map(|(group, role)| GroupRole { group: group.into(), role: role.into() })
                .to_vec();
        }
        if known().iter().any(Source::is_the_node_s) {
            return Err(refuse(StatusCode::CONFLICT, "the accounts of the nodes are a source already: there is one PAM on each node"));
        }
        if pam_helper().is_none() {
            return Err(refuse(StatusCode::BAD_REQUEST, NO_HELPER));
        }
    }
    if let Some(why) = wrong_with(&source) {
        return Err(refuse(StatusCode::BAD_REQUEST, &why));
    }
    keep(&source).await?;
    let whose = if source.is_the_node_s() { "has an account on the node they sign in on" } else { "its directory knows" };
    events::note(Level::Info, None, format!("{} added the source {}: whoever {whose}, and is in a group with a role, can sign in.", me.sub, source.name));
    in_the_clear_said(&source, &me.sub);
    Ok(Json(shown(&source)))
}

/// `PUT /api/auth/sources/:name`
pub async fn change(Extension(me): Extension<Claims>, Path(name): Path<String>, Json(said): Json<Said>) -> Result<Json<Value>, Refused> {
    let before = there_is(&name)?;
    if said.name.is_some() || said.kind.is_some() {
        return Err(refuse(StatusCode::BAD_REQUEST, "a source keeps its name and its kind: remove it and add another"));
    }
    let source = with(before.clone(), said);
    if let Some(why) = wrong_with(&source) {
        return Err(refuse(StatusCode::BAD_REQUEST, &why));
    }
    keep(&source).await?;
    events::note(Level::Info, None, format!("{} changed the source {}.", me.sub, source.name));
    if source.is_the_node_s() && source.active && before.roles != source.roles {
        // Nobody can be asked about again from here: whoever came in
        // under the old table comes in again under the new one.
        let mut ended = 0;
        for user in users::all().into_iter().filter(|u| u.source.as_deref() == Some(&source.name) && u.left.is_none()) {
            ended += usize::from(users::left(&user.name, "the roles of its source were changed").await);
        }
        let mut answer = shown(&source);
        answer["sessionsLookedAt"] = json!(ended);
        return Ok(Json(answer));
    }
    if !before.sends_passwords_in_the_clear() {
        in_the_clear_said(&source, &me.sub);
    }
    // Another table of roles, or a source that is off: who is signed in
    // through it is looked at again now, not in a few minutes.
    let mut ended = 0;
    if !source.active {
        for user in users::all().into_iter().filter(|u| u.source.as_deref() == Some(&source.name) && u.left.is_none()) {
            ended += usize::from(users::left(&user.name, "its source was turned off").await);
        }
    } else if before.roles != source.roles {
        ended = ask_again(Some(&source.name)).await.1;
    }
    let mut answer = shown(&source);
    answer["sessionsLookedAt"] = json!(ended);
    Ok(Json(answer))
}

/// `DELETE /api/auth/sources/:name` -- the source goes, and with it the
/// users that came in through it: their sessions end.
pub async fn remove(Extension(me): Extension<Claims>, Path(name): Path<String>) -> Result<Json<Value>, Refused> {
    let source = there_is(&name)?;
    let mut gone = Vec::new();
    for user in users::all().into_iter().filter(|u| u.source.as_deref() == Some(&source.name)) {
        users::forget_one(&user.name).await?;
        gone.push(user.name);
    }
    forget(&name).await?;
    events::note(
        Level::Warn,
        None,
        match gone.len() {
            0 => format!("{} removed the source {name}. Nobody had come in through it.", me.sub),
            1 => format!("{} removed the source {name}. The 1 user that came in through it is removed too, and their sessions are over.", me.sub),
            n => format!("{} removed the source {name}. The {n} users that came in through it are removed too, and their sessions are over.", me.sub),
        },
    );
    Ok(Json(json!({ "removed": name, "users": gone })))
}

#[derive(Debug, Default, Deserialize)]
pub struct Tried {
    /// Someone to look for. Nobody is signed in.
    pub username: Option<String>,
}

/// `POST /api/auth/sources/:name/test` -- whether this node reaches the
/// directory and, for a name, who it says they are and what role they
/// would have. No password is asked for and nobody is signed in.
pub async fn test(Path(name): Path<String>, body: Option<Json<Tried>>) -> Result<Json<Value>, Refused> {
    let source = there_is(&name)?;
    let who = body.and_then(|Json(tried)| tried.username).map(|n| n.trim().to_lowercase()).filter(|n| !n.is_empty());
    // A name nobody has is still a question the directory must answer.
    let asked = who.clone().unwrap_or_else(|| "caimanos-looks-whether-it-answers".into());
    let answer = match ask(&source, &asked, None).await {
        Err(why) => return Ok(Json(json!({ "source": name, "kind": source.kind, "answers": false, "why": why }))),
        Ok(answer) => answer,
    };
    let mut said = json!({ "source": name, "kind": source.kind, "answers": true });
    if let Some(who) = who {
        said["username"] = json!(who);
        match answer {
            Answer::Known { dn, groups } => {
                said["found"] = json!(true);
                said["dn"] = json!(dn);
                said["role"] = json!(source.role_for(&groups));
                said["groups"] = json!(groups);
            }
            // Found, and the directory itself keeps them out.
            Answer::Shut(why) => {
                said["found"] = json!(true);
                said["shut"] = json!(why);
            }
            _ => said["found"] = json!(false),
        }
    }
    Ok(Json(said))
}

/// `POST /api/auth/sources/:name/recheck` -- ask the directory again now.
pub async fn recheck(Path(name): Path<String>) -> Result<Json<Value>, Refused> {
    let source = there_is(&name)?;
    if source.is_the_node_s() {
        return Err(refuse(
            StatusCode::BAD_REQUEST,
            "The accounts of the nodes are not asked about again: each node has its own, and a session ends by itself after a day, or at once when the roles of the source change or the user is disabled",
        ));
    }
    let (asked, changed, silent) = ask_again(Some(&name)).await;
    Ok(Json(json!({ "source": name, "askedAbout": asked, "changed": changed, "answers": silent.is_empty() })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a_source() -> Source {
        Source {
            name: "office".into(),
            kind: KIND_LDAP.into(),
            order: 1,
            active: true,
            servers: vec!["ldaps://directory.example.org".into()],
            start_tls: false,
            plaintext: false,
            base: "ou=people,dc=example,dc=org".into(),
            name_attr: uid(),
            bind_dn: None,
            bind_password: None,
            groups_by: by_member_of(),
            group_attr: member_of(),
            group_base: None,
            ca: None,
            roles: vec![
                GroupRole { group: "watchers".into(), role: ROLE_VIEWER.into() },
                GroupRole { group: "cn=Platform,ou=groups,dc=example,dc=org".into(), role: ROLE_ADMIN.into() },
                GroupRole { group: "runners".into(), role: ROLE_OPERATOR.into() },
            ],
            domain: None,
            netbios: None,
            created: Utc::now(),
        }
    }

    #[test]
    fn the_highest_role_of_one_s_groups_and_none_without_a_group_of_the_table() {
        let source = a_source();
        let groups = |all: &[&str]| all.iter().map(|g| g.to_string()).collect::<Vec<_>>();
        assert_eq!(source.role_for(&groups(&["cn=watchers,ou=groups,dc=example,dc=org"])), Some(ROLE_VIEWER));
        assert_eq!(source.role_for(&groups(&["cn=Watchers,ou=groups,dc=example,dc=org", "cn=runners,ou=groups,dc=example,dc=org"])), Some(ROLE_OPERATOR));
        // By all of its DN, whatever the case.
        assert_eq!(source.role_for(&groups(&["CN=platform,OU=groups,DC=example,DC=org", "cn=watchers,ou=x"])), Some(ROLE_ADMIN));
        // A group that only starts like one of the table is another group.
        assert_eq!(source.role_for(&groups(&["cn=watchers-of-nothing,ou=groups,dc=example,dc=org"])), None);
        // The same short name under another branch is not the DN the table names.
        assert_eq!(source.role_for(&groups(&["cn=platform,ou=elsewhere,dc=example,dc=org"])), None);
        assert_eq!(source.role_for(&[]), None);
    }

    #[test]
    fn nothing_crosses_the_network_in_the_clear_unless_it_was_asked_for() {
        let mut source = a_source();
        assert_eq!(wrong_with(&source), None);
        source.servers = vec!["ldap://directory.example.org".into()];
        assert!(wrong_with(&source).unwrap().contains("in so many words"));
        source.start_tls = true;
        assert_eq!(wrong_with(&source), None);
        assert!(!source.sends_passwords_in_the_clear());
        source.plaintext = true;
        assert!(wrong_with(&source).unwrap().contains("not both"));
        source.start_tls = false;
        assert_eq!(wrong_with(&source), None);
        assert!(source.sends_passwords_in_the_clear());
        // Neither means anything over ldaps://.
        source.servers = vec!["ldaps://directory.example.org:636".into()];
        assert!(wrong_with(&source).is_some());
    }

    #[test]
    fn what_cannot_be_a_source_is_refused_saying_why() {
        let wrong = |change: fn(&mut Source)| {
            let mut source = a_source();
            change(&mut source);
            wrong_with(&source)
        };
        assert!(wrong(|s| s.name = "Office".into()).is_some());
        assert!(wrong(|s| s.name = "local".into()).is_some());
        assert!(wrong(|s| s.kind = "kerberos".into()).is_some());
        // The node's accounts have nothing of a directory.
        assert!(wrong(|s| s.kind = KIND_PAM.into()).is_some());
        assert!(wrong(|s| s.domain = Some("example.org".into())).is_some());
        assert!(wrong(|s| s.servers.clear()).is_some());
        assert!(wrong(|s| s.servers = vec!["directory.example.org".into()]).is_some());
        assert!(wrong(|s| s.servers = vec!["ldaps://".into()]).is_some());
        assert!(wrong(|s| s.base = "people".into()).is_some());
        assert!(wrong(|s| s.name_attr = "uid)(objectClass=*".into()).is_some());
        assert!(wrong(|s| s.groups_by = "guess".into()).is_some());
        assert!(wrong(|s| s.bind_dn = Some("cn=reader,dc=example,dc=org".into())).is_some());
        assert!(wrong(|s| s.ca = Some("not a certificate".into())).is_some());
        assert!(wrong(|s| s.roles.push(GroupRole { group: "x".into(), role: "owner".into() })).is_some());
        assert!(wrong(|s| s.roles.push(GroupRole { group: " ".into(), role: ROLE_VIEWER.into() })).is_some());
    }

    #[test]
    fn the_password_of_the_account_that_looks_people_up_is_never_shown() {
        let mut source = a_source();
        source.bind_dn = Some("cn=reader,dc=example,dc=org".into());
        source.bind_password = Some("a secret nobody should read".into());
        let shown = shown(&source).to_string();
        assert!(!shown.contains("a secret nobody should read"));
        assert!(shown.contains("\"bindPassword\":true"));
    }

    #[test]
    fn a_change_touches_only_what_it_says() {
        let mut before = a_source();
        before.bind_dn = Some("cn=reader,dc=example,dc=org".into());
        before.bind_password = Some("kept".into());
        let after = with(before.clone(), Said { order: Some(7), ..Default::default() });
        assert_eq!(after.order, 7);
        assert_eq!(after.bind_password.as_deref(), Some("kept"));
        assert_eq!(after.roles, before.roles);
        // Without an account, its password goes too.
        let after = with(before, Said { bind_dn: Some(String::new()), ..Default::default() });
        assert_eq!((after.bind_dn, after.bind_password), (None, None));
    }

    fn a_domain() -> Source {
        let mut source = with(
            Source { name: "corp".into(), kind: KIND_AD.into(), base: String::new(), roles: vec![], ..a_source() },
            Said { domain: Some("Example.ORG".into()), bind_dn: Some("reader@example.org".into()), bind_password: Some("its password".into()), ..Default::default() },
        );
        source.order = 2;
        source
    }

    #[test]
    fn a_domain_is_asked_the_way_domains_are() {
        let source = a_domain();
        assert_eq!(wrong_with(&source), None);
        assert_eq!((source.base.as_str(), source.name_attr.as_str(), source.short_domain()), ("dc=example,dc=org", LOGON_NAME, Some("example")));
        let wrong = |change: fn(&mut Source)| {
            let mut source = a_domain();
            change(&mut source);
            wrong_with(&source)
        };
        assert!(wrong(|s| s.domain = None).is_some());
        assert!(wrong(|s| s.domain = Some("example".into())).is_some());
        assert!(wrong(|s| s.netbios = Some("a name far too long for a domain".into())).is_some());
        // Never in the clear, and never without an account to look with.
        assert!(wrong(|s| {
            s.servers = vec!["ldap://dc.example.org".into()];
            s.plaintext = true;
        })
        .is_some());
        assert!(wrong(|s| {
            s.bind_dn = None;
            s.bind_password = None;
        })
        .is_some());
        assert_eq!(wrong(|s| {
            s.servers = vec!["ldap://dc.example.org".into()];
            s.start_tls = true;
        }), None);
    }

    #[test]
    fn someone_names_their_source_the_way_they_are_used_to() {
        let mut other = a_domain();
        other.name = "lab".into();
        other.domain = Some("lab.example.net".into());
        other.netbios = Some("LABNET".into());
        let sources = [a_source(), a_domain(), other];
        let of = |typed: &str| {
            let (name, source) = named_among(typed, &sources);
            (name, source.map(|s| s.name))
        };
        assert_eq!(of("Ana"), ("ana".into(), None));
        assert_eq!(of("ana@office"), ("ana".into(), Some("office".into())));
        assert_eq!(of("ana@corp"), ("ana".into(), Some("corp".into())));
        assert_eq!(of("Ana@EXAMPLE.org"), ("ana".into(), Some("corp".into())));
        assert_eq!(of("EXAMPLE\\Ana"), ("ana".into(), Some("corp".into())));
        assert_eq!(of("labnet\\ana"), ("ana".into(), Some("lab".into())));
        // The first part of a domain that has a short name of its own is not it.
        assert_eq!(of("lab\\ana").1, None);
        // A plain directory has no domain to be named by.
        assert_eq!(of("office\\ana").1, None);
        // What names no source is all of it the name, and nobody's.
        assert_eq!(of("ana@elsewhere.org"), ("ana@elsewhere.org".into(), None));
    }

    #[test]
    fn a_domain_says_why_it_shuts_someone_out_and_a_wrong_password_is_only_wrong() {
        let said = |code: &str| format!("80090308: LdapErr: DSID-0C0903A9, comment: AcceptSecurityContext error, data {code}, v1db1");
        assert!(why_shut(&said("533")).unwrap().contains("disabled"));
        assert!(why_shut(&said("775")).unwrap().contains("locked"));
        assert!(why_shut(&said("532")).unwrap().contains("expired"));
        assert!(why_shut(&said("773")).unwrap().contains("changed"));
        assert!(why_shut(&said("701")).unwrap().contains("expired"));
        assert_eq!(why_shut(&said("52e")), None);
        assert_eq!(why_shut(&said("525")), None);
        assert_eq!(why_shut("Invalid credentials"), None);
        assert_eq!(why_shut(""), None);
    }

    #[test]
    fn the_accounts_of_the_node_are_a_source_with_only_roles() {
        let node = Source {
            name: "node".into(),
            kind: KIND_PAM.into(),
            servers: vec![],
            base: String::new(),
            roles: vec![GroupRole { group: "caiman-viewers".into(), role: ROLE_VIEWER.into() }, GroupRole { group: "sudo".into(), role: ROLE_ADMIN.into() }],
            ..a_source()
        };
        assert_eq!(wrong_with(&node), None);
        assert!(!node.sends_passwords_in_the_clear());
        // Unix groups have no DN: the name is all there is.
        let groups = |all: &[&str]| all.iter().map(|g| g.to_string()).collect::<Vec<_>>();
        assert_eq!(node.role_for(&groups(&["ana", "caiman-viewers"])), Some(ROLE_VIEWER));
        assert_eq!(node.role_for(&groups(&["ana", "caiman-viewers", "sudo"])), Some(ROLE_ADMIN));
        assert_eq!(node.role_for(&groups(&["ana"])), None);
        let mut wrong = node.clone();
        wrong.roles.push(GroupRole { group: "wheel".into(), role: "root".into() });
        assert!(wrong_with(&wrong).is_some());
    }

    #[tokio::test]
    async fn an_empty_password_is_wrong_without_asking_anyone() {
        // The server does not exist: had it been asked, this would be an error.
        let mut source = a_source();
        source.servers = vec!["ldaps://127.0.0.1:1".into()];
        assert_eq!(ask(&source, "someone", Some("")).await, Ok(Answer::Wrong));
    }
}
