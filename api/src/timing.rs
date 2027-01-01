//! How long the cluster waits before it acts on a node that went silent.
//!
//! Three times decide how fast a machine comes back and how much trouble
//! the cluster rides out without acting: how long a node may fail to write
//! to the shared store before it kills its own machines, how long its API
//! may hang before the kernel restarts it, and how long the others wait
//! before they take its machines. They come as a profile, one for the
//! whole cluster, kept in the cluster's record.
//!
//! Everything rests on one order: a node has killed its machines before
//! anyone may take them. Two nodes that apply different profiles could
//! break it, so a change is made in two steps. First the new profile is
//! written as asked for; every node that sees it applies the careful side
//! of both (the shorter limits for itself, the longer wait before taking
//! from others) and says so in the record. Only when every member has said
//! so does the new profile become the cluster's, and each node applies it
//! whole. A member that is down holds the change at the careful step.

use std::sync::RwLock;
use std::time::Duration;

use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use caiman_cluster::types::Command;
use caiman_cluster::Cluster;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::{info, warn};

use crate::events::{note, Level};

const KEY: &str = "cluster/timing";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    /// Rides out long stalls of the store; machines come back slowly.
    Patient,
    Normal,
    /// Machines come back sooner; a short stall of the store is enough for
    /// a node to kill its machines.
    Fast,
}

pub const PROFILES: [Profile; 3] = [Profile::Patient, Profile::Normal, Profile::Fast];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Times {
    /// How often a node writes its beat and reads the others'.
    #[serde(serialize_with = "secs")]
    pub beat: Duration,
    /// A node that has not written its beat for this long kills its
    /// machines from the store.
    #[serde(serialize_with = "secs")]
    pub own_limit: Duration,
    /// The kernel restarts a node whose API stopped feeding it for this long.
    #[serde(serialize_with = "secs")]
    pub watchdog: Duration,
    /// A node whose beat has not changed for this long is taken for lost.
    #[serde(serialize_with = "secs")]
    pub take_after: Duration,
}

fn secs<S: serde::Serializer>(d: &Duration, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_u64(d.as_secs())
}

impl Times {
    pub const fn of(profile: Profile) -> Times {
        let (beat, own, dog, take) = match profile {
            Profile::Patient => (5, 40, 60, 90),
            Profile::Normal => (5, 20, 30, 45),
            Profile::Fast => (2, 15, 20, 30),
        };
        Times {
            beat: Duration::from_secs(beat),
            own_limit: Duration::from_secs(own),
            watchdog: Duration::from_secs(dog),
            take_after: Duration::from_secs(take),
        }
    }

    /// The careful side of both: this node gives up its machines as early
    /// as either says, and takes another's as late as either says.
    pub fn careful(self, other: Times) -> Times {
        Times {
            beat: self.beat.min(other.beat),
            own_limit: self.own_limit.min(other.own_limit),
            watchdog: self.watchdog.min(other.watchdog),
            take_after: self.take_after.max(other.take_after),
        }
    }

    /// What a node applies before it has read the record: careful against
    /// whatever the cluster turns out to be using.
    fn before_knowing() -> Times {
        PROFILES.iter().map(|p| Times::of(*p)).reduce(Times::careful).unwrap()
    }

    /// Whether a node on `self` has killed its machines, or been restarted,
    /// before a node on `taker` may take them.
    #[cfg(test)]
    fn safe_against(self, taker: Times) -> bool {
        let slack = self.beat.max(taker.beat) * 2;
        self.own_limit + slack < taker.take_after && self.watchdog + slack <= taker.take_after
    }
}

/// What the record holds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Setting {
    pub current: Profile,
    /// Asked for, and not yet every member's.
    #[serde(default)]
    pub next: Option<Profile>,
    /// Counts the changes asked for, so that a member's "seen" for an
    /// earlier change is not taken for this one.
    #[serde(default)]
    pub change: u64,
}

impl Default for Setting {
    fn default() -> Self {
        Setting { current: Profile::Normal, next: None, change: 0 }
    }
}

impl Setting {
    pub fn times(&self) -> Times {
        match self.next {
            Some(next) => Times::of(self.current).careful(Times::of(next)),
            None => Times::of(self.current),
        }
    }
}

static NOW: RwLock<Option<Times>> = RwLock::new(None);

/// The times this node applies right now.
pub fn now() -> Times {
    NOW.read().unwrap().unwrap_or_else(Times::before_knowing)
}

fn seen_key(id: u64) -> String {
    format!("node/{id}/timing")
}

fn name_key(id: u64) -> String {
    format!("node/{id}/name")
}

async fn stored(cluster: &Cluster) -> (Option<Value>, Setting) {
    let raw = cluster.get(KEY).await;
    let setting = raw.clone().and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
    (raw, setting)
}

/// The members that have not yet said they saw the change asked for.
async fn waiting_for(cluster: &Cluster, setting: &Setting) -> Vec<u64> {
    let mut waiting = Vec::new();
    for member in cluster.status().members {
        let seen = cluster.get(&seen_key(member.id)).await.and_then(|v| v.as_u64());
        if seen != Some(setting.change) {
            waiting.push(member.id);
        }
    }
    waiting
}

/// A member as a person names it: the name it gave, or the host in its
/// address if it gave none.
pub async fn name_of(cluster: &Cluster, id: u64) -> String {
    if let Some(name) = cluster.get(&name_key(id)).await.and_then(|v| v.as_str().map(str::to_string)) {
        return name;
    }
    cluster
        .status()
        .members
        .into_iter()
        .find(|m| m.id == id)
        .map(|m| {
            let rest = m.addr.split_once("://").map(|(_, r)| r.to_string()).unwrap_or(m.addr.clone());
            rest.rsplit_once(':').map(|(h, _)| h.to_string()).unwrap_or(rest)
        })
        .unwrap_or_else(|| format!("node {id}"))
}

fn word(profile: Profile) -> &'static str {
    match profile {
        Profile::Patient => "Patient",
        Profile::Normal => "Normal",
        Profile::Fast => "Fast",
    }
}

/// Runs for the life of the API: keeps this node on the cluster's times.
pub async fn run() {
    let mut named = false;
    let mut warned = false;
    loop {
        match crate::cluster::current().await {
            None => *NOW.write().unwrap() = Some(Times::of(Profile::Normal)),
            Some(cluster) => {
                let (raw, setting) = stored(&cluster).await;
                let times = setting.times();
                let before = NOW.write().unwrap().replace(times);
                if before.is_some_and(|b| b != times) {
                    info!("timing: this node now applies {times:?}");
                }
                let me = cluster.id();
                if !named && cluster.status().has_quorum {
                    let mut said = true;
                    let name = sysinfo::System::host_name().unwrap_or_default();
                    if !name.is_empty() && cluster.get(&name_key(me)).await.and_then(|v| v.as_str().map(str::to_string)).as_deref() != Some(&name) {
                        // A node that has just joined may not be heard yet:
                        // what is not written is tried again the next time.
                        if let Err(e) = cluster.write(Command::Put { key: name_key(me), value: json!(name) }).await {
                            if !warned {
                                warn!("timing: this node could not give the cluster its name yet, and will go on trying: {e:#}");
                                warned = true;
                            }
                            said = false;
                        }
                    }
                    // And what it has, for whoever decides where machines go.
                    if let Some(has) = crate::placement::of_this_node() {
                        let key = crate::placement::capacity_key(me);
                        if cluster.get(&key).await != Some(json!(has)) {
                            said &= cluster.write(Command::Put { key, value: json!(has) }).await.is_ok();
                        }
                    }
                    named = said;
                }
                if let Some(next) = setting.next {
                    // This node applies the careful times as of the line
                    // above; only now may it say it saw the change.
                    if cluster.get(&seen_key(me)).await.and_then(|v| v.as_u64()) != Some(setting.change) {
                        let _ = cluster.write(Command::Put { key: seen_key(me), value: json!(setting.change) }).await;
                    }
                    if cluster.status().leader == Some(me) && waiting_for(&cluster, &setting).await.is_empty() {
                        let done = Setting { current: next, next: None, change: setting.change };
                        let swap = Command::Swap { key: KEY.into(), expect: raw, value: serde_json::to_value(&done).ok() };
                        match cluster.write(swap).await {
                            Ok(reply) if reply.applied => {
                                let t = Times::of(next);
                                note(
                                    Level::Info,
                                    None,
                                    format!(
                                        "Every member has seen the change. The cluster now uses the {} timing: a node kills its machines after {} s without the shared store, and a silent node is taken for lost after {} s.",
                                        word(next),
                                        t.own_limit.as_secs(),
                                        t.take_after.as_secs()
                                    ),
                                );
                            }
                            Ok(_) => {}
                            Err(e) => warn!("timing: the change could not be finished yet: {e:#}"),
                        }
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

async fn described(cluster: &Cluster) -> Value {
    let (_, setting) = stored(cluster).await;
    let mut waiting = Vec::new();
    if setting.next.is_some() {
        for id in waiting_for(cluster, &setting).await {
            waiting.push(name_of(cluster, id).await);
        }
    }
    json!({
        "clustered": true,
        "profile": setting.current,
        "changingTo": setting.next,
        "waitingFor": waiting,
        "applied": now(),
        "profiles": PROFILES.iter().map(|p| json!({ "id": p, "times": Times::of(*p) })).collect::<Vec<_>>(),
    })
}

/// `GET /api/cluster/timing`
pub async fn get() -> Json<Value> {
    match crate::cluster::current().await {
        Some(cluster) => Json(described(&cluster).await),
        None => Json(json!({ "clustered": false, "applied": now() })),
    }
}

#[derive(Deserialize)]
pub struct Ask {
    profile: Profile,
}

/// What asking for `asked` makes of `setting`; `None` if nothing changes.
fn asked_for(setting: &Setting, asked: Profile) -> Option<Setting> {
    match setting.next {
        None if asked == setting.current => None,
        Some(next) if next == asked => None,
        // Back to what the cluster uses: the change under way is dropped.
        Some(_) if asked == setting.current => Some(Setting { current: setting.current, next: None, change: setting.change + 1 }),
        _ => Some(Setting { current: setting.current, next: Some(asked), change: setting.change + 1 }),
    }
}

/// `PUT /api/cluster/timing`
pub async fn put(Json(ask): Json<Ask>) -> axum::response::Response {
    let Some(cluster) = crate::cluster::current().await else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "this node is in no cluster; the timing is a cluster's" }))).into_response();
    };
    let (raw, setting) = stored(&cluster).await;
    if let Some(new) = asked_for(&setting, ask.profile) {
        let swap = Command::Swap { key: KEY.into(), expect: raw, value: serde_json::to_value(&new).ok() };
        match cluster.write(swap).await {
            Ok(reply) if reply.applied => match new.next {
                Some(next) => note(
                    Level::Info,
                    None,
                    format!(
                        "An administrator asked for the {} timing (it was {}). Until every member has seen it, each applies the careful side of both.",
                        word(next),
                        word(new.current)
                    ),
                ),
                None => note(Level::Info, None, format!("An administrator dropped the change of timing. The cluster stays on {}.", word(new.current))),
            },
            Ok(_) => {
                return (StatusCode::CONFLICT, Json(json!({ "error": "the timing was changed by someone else just now; look again" }))).into_response()
            }
            Err(e) => {
                return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({ "error": format!("the cluster cannot be changed right now: {e:#}") })))
                    .into_response()
            }
        }
    }
    Json(described(&cluster).await).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_profile_keeps_the_order_by_itself() {
        for p in PROFILES {
            let t = Times::of(p);
            assert!(t.safe_against(t), "{p:?}");
            assert!(t.own_limit < t.watchdog && t.watchdog < t.take_after, "{p:?}");
        }
    }

    #[test]
    fn a_change_is_safe_at_every_step_between_any_two_profiles() {
        for from in PROFILES {
            for to in PROFILES {
                let (old, new) = (Times::of(from), Times::of(to));
                let careful = old.careful(new);
                // Step one: some nodes still on the old, some careful.
                assert!(old.safe_against(careful) && careful.safe_against(old), "{from:?} to {to:?}, first step");
                // Step two: some careful, some already on the new.
                assert!(new.safe_against(careful) && careful.safe_against(new), "{from:?} to {to:?}, second step");
                assert!(careful.safe_against(careful));
            }
        }
    }

    #[test]
    fn going_straight_from_one_profile_to_another_would_not_be_safe() {
        // Why the careful step exists: a node still Patient next to one
        // already Fast would be taken from while its machines still run.
        assert!(!Times::of(Profile::Patient).safe_against(Times::of(Profile::Fast)));
    }

    #[test]
    fn a_node_that_knows_nothing_yet_is_safe_next_to_anything() {
        let unknown = Times::before_knowing();
        for a in PROFILES {
            for b in PROFILES {
                let other = Times::of(a).careful(Times::of(b));
                assert!(unknown.safe_against(other) && other.safe_against(unknown), "{a:?}/{b:?}");
            }
        }
    }

    #[test]
    fn a_change_replaced_by_another_stays_safe() {
        // Some nodes careful between current and Y, others between current and X.
        for current in PROFILES {
            for x in PROFILES {
                for y in PROFILES {
                    let a = Times::of(current).careful(Times::of(x));
                    let b = Times::of(current).careful(Times::of(y));
                    assert!(a.safe_against(b) && b.safe_against(a), "{current:?}: {x:?} against {y:?}");
                }
            }
        }
    }

    #[test]
    fn asking() {
        let normal = Setting::default();
        assert_eq!(asked_for(&normal, Profile::Normal), None);
        let to_fast = asked_for(&normal, Profile::Fast).unwrap();
        assert_eq!((to_fast.current, to_fast.next, to_fast.change), (Profile::Normal, Some(Profile::Fast), 1));
        assert_eq!(asked_for(&to_fast, Profile::Fast), None, "already under way");
        // Another profile replaces the change, with a new number.
        let to_patient = asked_for(&to_fast, Profile::Patient).unwrap();
        assert_eq!((to_patient.next, to_patient.change), (Some(Profile::Patient), 2));
        // Back to the current one drops it.
        let dropped = asked_for(&to_fast, Profile::Normal).unwrap();
        assert_eq!((dropped.current, dropped.next, dropped.change), (Profile::Normal, None, 2));
    }

    #[test]
    fn a_record_from_before_reads_as_normal() {
        let old: Setting = serde_json::from_value(json!({ "current": "patient" })).unwrap();
        assert_eq!(old, Setting { current: Profile::Patient, next: None, change: 0 });
        assert_eq!(Setting::default().times(), Times::of(Profile::Normal));
    }
}
