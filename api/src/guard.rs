//! What keeps two nodes from ever running one machine.
//!
//! A machine on the shared store can be started by any member, so before a
//! member takes over a machine of a node that went silent it has to know
//! that node is not still writing the disk. "It stopped answering" is not
//! knowing: a node cut off from the others may be running everything.
//!
//! The answer is on the store itself, the one thing both sides must reach
//! to do any harm.
//!
//! - **The beat.** Every member that runs machines from the store rewrites
//!   a small file there, `.nodes/<its number>`, every five seconds. The
//!   other members watch those files. A node whose file keeps changing is
//!   alive and has its storage, whatever the cluster's network says: its
//!   machines are left alone. A node whose file has stood still for
//!   the cluster's wait before taking is no longer writing anything there.
//! - **The node's own limit.** A member that has not managed to write its
//!   beat for its own limit kills its machines from the store, by itself.
//!   That limit is well under the cluster's wait before taking, so by the time anyone else
//!   may start them they are dead.
//! - **The watchdog.** The rule above is this program's to keep, and this
//!   program can hang. While it runs machines from the store it holds the
//!   kernel's watchdog and feeds it; if it stops for the watchdog's time, the
//!   kernel restarts the node, machines and all.
//! - **Maintenance.** Stopping this program on purpose releases the
//!   watchdog and says so in the cluster's record, so nobody takes for dead
//!   a node whose administrator is updating it.
//!
//! Under all of it there is still the lock `caiman-vmm` takes on the image.
//!
//! Times are measured on each node's own steady clock, between its own
//! observations. Nothing compares the clocks of two nodes.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use caiman_cluster::types::Command;
use caiman_cluster::Cluster;
use serde_json::{json, Value};
use tracing::{error, info, warn};

use crate::vm::state::VmState;

const NODES: &str = ".nodes";

// ---- the beat ----------------------------------------------------------------------

/// Write this node's beat: set the time on its file. The file is made once
/// and then only its time changes, which takes no room on the store. A
/// beat that needed room would stop on a full store, on every node at
/// once, and every node would then kill its machines.
fn write_beat(store: &Path, id: u64, addr: &str, beat: u64) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let dir = store.join(NODES);
    let file = dir.join(id.to_string());
    if !file.is_file() {
        std::fs::create_dir_all(&dir)?;
        let tmp = dir.join(format!(".{id}.new"));
        let mut new = std::fs::File::create(&tmp)?;
        new.write_all(json!({ "id": id.to_string(), "addr": addr }).to_string().as_bytes())?;
        new.sync_all()?;
        std::fs::rename(tmp, &file)?;
    }
    // The beat itself is the time written: it only has to differ each time.
    let stamp = libc::timespec { tv_sec: (beat / 1_000_000_000) as libc::time_t, tv_nsec: (beat % 1_000_000_000) as _ };
    let path = std::ffi::CString::new(file.as_os_str().as_bytes()).map_err(|_| std::io::ErrorKind::InvalidInput)?;
    if unsafe { libc::utimensat(libc::AT_FDCWD, path.as_ptr(), [stamp, stamp].as_ptr(), 0) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// What a node's beat looks like from outside, without opening it: which
/// file it is and when it was written. A new beat is a new file, so this
/// changes with every beat.
///
/// Not opening it is the point. On NFS a server may hand a client that
/// opens a file a delegation on it, and has to take it back before another
/// client may replace the file. If the client holding it is the node that
/// just died, taking it back waits for a timeout of a minute and more, and
/// for that long the *healthy* node cannot write its own beat: one node's
/// death would make the others kill their machines. Seen in the lab. So a
/// beat is only ever looked at, and the look asks the server each time
/// instead of trusting what this node remembers of the file.
fn look_at_beat(store: &Path, id: u64) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    // The part of the kernel's `struct statx` that is read here.
    #[repr(C)]
    struct Statx {
        mask: u32,
        blksize: u32,
        attributes: u64,
        nlink: u32,
        uid: u32,
        gid: u32,
        mode: u16,
        _pad: u16,
        ino: u64,
        size: u64,
        blocks: u64,
        attributes_mask: u64,
        atime: [u64; 2],
        btime: [u64; 2],
        ctime: [u64; 2],
        mtime_sec: i64,
        mtime_nsec: u32,
        _rest: [u8; 256 - 124],
    }
    const AT_STATX_FORCE_SYNC: libc::c_int = 0x2000;
    const STATX_BASIC_STATS: libc::c_uint = 0x7ff;
    let path = std::ffi::CString::new(store.join(NODES).join(id.to_string()).as_os_str().as_bytes()).ok()?;
    let mut st: Statx = unsafe { std::mem::zeroed() };
    let rc = unsafe {
        libc::syscall(libc::SYS_statx, libc::AT_FDCWD, path.as_ptr(), AT_STATX_FORCE_SYNC, STATX_BASIC_STATS, &mut st as *mut Statx)
    };
    if rc != 0 {
        return None;
    }
    // One number that differs whenever the file or its time of writing does.
    Some(st.ino.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (st.mtime_sec as u64).wrapping_mul(1_000_000_007) ^ st.mtime_nsec as u64 ^ st.size.rotate_left(48))
}

/// What this node has seen of the others' beats: the last value of each
/// and when it was first seen.
#[derive(Default)]
struct Watch {
    seen: HashMap<u64, (u64, Instant)>,
    /// When this node began watching. A node with no beat at all has been
    /// seen to have none only since then.
    began: Option<Instant>,
}

impl Watch {
    /// This node began watching, if it had not yet.
    fn begin(&mut self, now: Instant) {
        self.began.get_or_insert(now);
    }

    fn note(&mut self, beats: &HashMap<u64, u64>, now: Instant) {
        self.began.get_or_insert(now);
        for (id, beat) in beats {
            match self.seen.get(id) {
                Some((last, _)) if last == beat => {}
                _ => {
                    self.seen.insert(*id, (*beat, now));
                }
            }
        }
    }

    /// For how long `id` has been seen not to write. None: not watched long
    /// enough to say anything.
    fn still_for(&self, id: u64, now: Instant) -> Option<Duration> {
        match self.seen.get(&id) {
            Some((_, since)) => Some(now.duration_since(*since)),
            None => self.began.map(|began| now.duration_since(began)),
        }
    }
}

/// What this node knows of one store: what it has seen of the others'
/// beats there, when it last wrote its own, and what is still on its way.
#[derive(Default)]
struct AtStore {
    watch: Watch,
    /// When this node last wrote its own beat there.
    last_written: Option<Instant>,
    /// When this node first had a beat to write there.
    trying_since: Option<Instant>,
    /// One write of this node's beat at a time, and one look at each other
    /// node's: on a store that stopped answering they do not return, and
    /// must not pile up. Each is on its own, so that a look that waits on
    /// a dead node holds up neither this node's beat nor the look at the
    /// others.
    writing: bool,
    looking_at: std::collections::HashSet<u64>,
    /// Since when this node has been reaching the store without a break.
    reached_since: Option<Instant>,
}

/// Every store this node writes its beat to, by its id. Each is guarded
/// on its own: a node that loses one store has lost that one.
fn at_stores() -> &'static Mutex<std::collections::BTreeMap<String, AtStore>> {
    static AT: std::sync::OnceLock<Mutex<std::collections::BTreeMap<String, AtStore>>> = std::sync::OnceLock::new();
    AT.get_or_init(Default::default)
}

fn at<R>(store: &str, with: impl FnOnce(&mut AtStore) -> R) -> R {
    with(at_stores().lock().unwrap().entry(store.to_string()).or_default())
}

/// What is known of `store`, without beginning to keep anything of a
/// store that is only asked about.
fn seen_at<R>(store: &str, with: impl FnOnce(&AtStore) -> R) -> Option<R> {
    at_stores().lock().unwrap().get(store).map(with)
}

fn reached(at: &AtStore, now: Instant) -> bool {
    at.last_written.is_some_and(|written| now.duration_since(written) < crate::timing::now().beat * 2 + Duration::from_secs(2))
}

/// For how long this node has seen `id` write nothing to `store`.
pub fn silent_on(store: &str, id: u64) -> Option<Duration> {
    seen_at(store, |at| at.watch.still_for(id, Instant::now())).flatten()
}

/// Whether this node is itself reaching `store` right now. What it sees
/// of the others there means something only then: a node that cannot
/// reach a store sees every beat on it stand still.
pub fn i_reach(store: &str) -> bool {
    seen_at(store, |at| reached(at, Instant::now())).unwrap_or(false)
}

/// Whether `id` was seen writing to `store` just now.
pub fn writing_to(store: &str, id: u64) -> bool {
    i_reach(store) && silent_on(store, id).is_some_and(|still| still < crate::timing::now().beat * 3)
}

/// Whether this node has seen for itself that `id` is no longer writing to
/// `store`, for long enough that its machines there can be taken.
///
/// A node that has only just got the store back has not looked yet: the
/// beats it remembers are from before, and every one of them looks still.
/// What it sees counts once it has been reaching the store for a while.
pub fn gone_from(store: &str, id: u64) -> bool {
    let looked = reaching_for(store).is_some_and(|d| d >= crate::timing::now().beat * 2 + Duration::from_secs(2));
    i_reach(store) && looked && silent_on(store, id).is_some_and(|still| still >= crate::timing::now().take_after)
}

/// The stores this node is reaching right now.
fn stores_i_reach() -> Vec<String> {
    let now = Instant::now();
    at_stores().lock().unwrap().iter().filter(|(_, at)| reached(at, now)).map(|(id, _)| id.clone()).collect()
}

/// For how long this node has seen `id` write nothing to any store: the
/// shortest of what it saw on each store it reaches.
pub fn silent_on_the_store(id: u64) -> Option<Duration> {
    stores_i_reach().iter().filter_map(|store| silent_on(store, id)).min()
}

/// Whether this node is reaching any store of the cluster.
pub fn i_reach_the_store() -> bool {
    !stores_i_reach().is_empty()
}

/// Whether `id` was seen writing just now to some store: it is alive and
/// has storage, whatever the cluster's network says.
pub fn writing_to_the_store(id: u64) -> bool {
    stores_i_reach().iter().any(|store| writing_to(store, id))
}

/// Whether this node has seen `id` gone from every store it reaches
/// itself, and reaches at least one. A node that still writes to any of
/// them is not gone.
pub fn gone_from_the_store(id: u64) -> bool {
    let mine = stores_i_reach();
    !mine.is_empty() && mine.iter().all(|store| gone_from(store, id))
}

/// Whether `id` was seen writing just now to every one of `stores`; of
/// this node itself, whether it reaches them all.
pub fn has_all(stores: &[String], id: u64, me: u64) -> bool {
    stores.iter().all(|store| match crate::replicated::usable_on(store, id).or_else(|| crate::lvm::usable_on(store, id)) {
        // One on a LUN has no beats: what the node last said of it counts.
        Some(usable) => usable,
        None if id == me => i_reach(store),
        None => writing_to(store, id),
    })
}

/// The stores this guard watches for a machine: those it keeps a file on.
/// A disk that is a logical volume on a LUN is not one: there is nowhere
/// to write a beat there, and nothing here stops a machine for it. One
/// whose stores cannot be told from its disks is on the hand-mounted one.
pub fn watched_for(vm: &VmState) -> Vec<String> {
    let files = |path: &&str| crate::lvm::of_path(path).is_none() && crate::replicated::of_path(path).is_none();
    let used = crate::stores::used_by(vm.disk_path.as_deref().filter(files), vm.disks.iter().filter(|d| !d.device).map(|d| d.path.as_str()).filter(files));
    if used.is_empty() && crate::lvm::boot_of(vm).is_none() && crate::replicated::boot_of(vm).is_none() {
        return vec![crate::stores::DEFAULT.to_string()];
    }
    used
}

/// `mark` is the store's mark as the cluster knows it. This node writes its
/// beat only into a directory that holds that mark. Everything that touches
/// the store happens here, off the loop: on a store that stopped answering
/// these calls do not return, and the loop must go on counting.
fn round_at_the_store(name: String, store: PathBuf, id: u64, addr: String, mark: Option<String>) {
    static BEAT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if at(&name, |at| std::mem::replace(&mut at.writing, true)) {
        return;
    }
    tokio::task::spawn_blocking(move || {
        let writes = mark.is_some() && crate::shared::mark_at(&store) == mark;
        if writes {
            // This node's clock in nanoseconds, plus a count so that two
            // beats never carry the same value even if the clock stands.
            let beat = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0)
                + BEAT.fetch_add(1, Ordering::SeqCst);
            match write_beat(&store, id, &addr, beat) {
                Ok(()) => {
                    let now = Instant::now();
                    at(&name, |at| {
                        at.last_written = Some(now);
                        at.watch.note(&HashMap::from([(id, beat)]), now);
                    });
                }
                Err(e) => warn!("guard: this node's beat could not be written to the store {name}: {e}"),
            }
        }
        at(&name, |at| at.writing = false);
    });
}

/// Look at the beats of the other members on one store, each on its own.
fn look_at_the_others(name: &str, store: &Path, others: Vec<u64>) {
    at(name, |at| at.watch.begin(Instant::now()));
    for id in others {
        if !at(name, |at| at.looking_at.insert(id)) {
            continue; // the last look at this one has not come back
        }
        let (name, store) = (name.to_string(), store.to_path_buf());
        tokio::task::spawn_blocking(move || {
            let beat = look_at_beat(&store, id);
            at(&name, |at| {
                if let Some(beat) = beat {
                    at.watch.note(&HashMap::from([(id, beat)]), Instant::now());
                }
                at.looking_at.remove(&id);
            });
        });
    }
}

// ---- the node's own limit ----------------------------------------------------------

/// What a node does about its machines from the store, given when it last
/// wrote its beat.
#[derive(Debug, PartialEq)]
enum Verdict {
    /// Nothing from the store runs here.
    Idle,
    /// Machines run and the beat is fresh: feed the watchdog.
    Guarding,
    /// The beat is too old: these machines must die now.
    Kill,
}

/// `since_beat`: time since this node last wrote its beat, or since this
/// API started if it has not written one yet. A restarted API finds its
/// machines running and gets the same its own limit to prove it can reach
/// the store; it must not kill them for not having tried yet.
fn verdict(running: usize, since_beat: Duration, own_limit: Duration) -> Verdict {
    match running {
        0 => Verdict::Idle,
        _ if since_beat < own_limit => Verdict::Guarding,
        _ => Verdict::Kill,
    }
}

fn shared_machines_running() -> Vec<VmState> {
    VmState::list_all().into_iter().filter(|vm| vm.storage.as_deref() == Some("shared") && vm.is_alive()).collect()
}

/// Machines this guard killed. Their process ending is not the guest
/// switching itself off: they are still wanted running, somewhere else.
fn killed() -> &'static Mutex<std::collections::HashSet<String>> {
    static KILLED: std::sync::OnceLock<Mutex<std::collections::HashSet<String>>> = std::sync::OnceLock::new();
    KILLED.get_or_init(Default::default)
}

/// The machines this guard killed and nobody has started again since.
pub fn killed_and_down() -> Vec<String> {
    killed().lock().unwrap().iter().cloned().collect()
}

/// For how long this node has been reaching `store` again without a
/// break. A node that has just got a store back waits before it starts
/// anything from it: the others must first have seen its beat move, or
/// one of them could be taking the machine at that very moment.
pub fn reaching_for(store: &str) -> Option<Duration> {
    seen_at(store, |at| at.reached_since.map(|since| since.elapsed())).flatten()
}

/// How long a node that got a store back waits before it starts again a
/// machine it killed and nobody took: long enough for every other node to
/// have looked at its beat more than once.
pub fn settled_after() -> Duration {
    crate::timing::now().beat * 4 + Duration::from_secs(2)
}

/// For tests elsewhere: this node reaches `store` (or does not), and has
/// just seen `writing` write there; anyone else has been still for an hour.
#[cfg(test)]
pub(crate) fn pretend(store: &str, reached: bool, writing: &[u64]) {
    let now = Instant::now();
    let long_ago = now.checked_sub(Duration::from_secs(3600)).expect("the clock has run for an hour");
    at(store, |at| {
        at.last_written = Some(if reached { now } else { long_ago });
        at.reached_since = reached.then_some(long_ago);
        at.watch.began = Some(long_ago);
        at.watch.note(&writing.iter().map(|id| (*id, 1u64)).collect(), now);
    });
}

/// The machine is being started again: what the guard did to it before is
/// over.
pub fn starting(id: &str) {
    killed().lock().unwrap().remove(id);
}

/// A machine is being killed by its node for a store on a LUN it lost:
/// kept like one the guard killed, to be started again by this node if it
/// stays its own. True the first time it is said.
pub fn killed_here(id: &str) -> bool {
    killed().lock().unwrap().insert(id.to_string())
}

/// Whether the guard, and not its guest, ended this machine.
pub fn killed_by_the_guard(id: &str) -> bool {
    killed().lock().unwrap().contains(id)
}

// ---- the watchdog --------------------------------------------------------------------

/// The device and the seconds it was last told to wait.
struct Watchdog(std::fs::File, i32);

static WATCHDOG: Mutex<Option<Watchdog>> = Mutex::new(None);

/// WDIOC_SETTIMEOUT
const SET_TIMEOUT: u32 = 0xC004_5706;

fn watchdog_device() -> Option<PathBuf> {
    match std::env::var("CAIMAN_WATCHDOG") {
        Ok(v) if v == "off" => None,
        Ok(v) if !v.is_empty() => Some(PathBuf::from(v)),
        _ => Some(PathBuf::from("/dev/watchdog")),
    }
}

/// Take the watchdog, or feed it if it is already held.
fn feed_watchdog() {
    static SAID: AtomicBool = AtomicBool::new(false);
    let wanted = crate::timing::now().watchdog.as_secs() as i32;
    let mut held = WATCHDOG.lock().unwrap();
    if held.is_none() {
        let Some(device) = watchdog_device() else { return };
        match std::fs::OpenOptions::new().write(true).open(&device) {
            Ok(file) => {
                use std::os::fd::AsRawFd;
                let mut secs: libc::c_int = wanted;
                unsafe { libc::ioctl(file.as_raw_fd(), SET_TIMEOUT as _, &mut secs) };
                info!("guard: holding {} ({secs}s): if this API stops, the kernel restarts the node", device.display());
                *held = Some(Watchdog(file, wanted));
            }
            Err(e) => {
                if !SAID.swap(true, Ordering::SeqCst) {
                    warn!(
                        "guard: no watchdog at {} ({e}). If this API hangs while machines from the shared store run, \
                         nothing will stop them; load a watchdog (modprobe softdog) for that to be covered",
                        device.display()
                    );
                }
                return;
            }
        }
    }
    if let Some(Watchdog(file, told)) = held.as_mut() {
        // The cluster's timing changed while the watchdog was held.
        if *told != wanted {
            use std::os::fd::AsRawFd;
            let mut secs: libc::c_int = wanted;
            unsafe { libc::ioctl(file.as_raw_fd(), SET_TIMEOUT as _, &mut secs) };
            info!("guard: the watchdog now waits {secs}s");
            *told = wanted;
        }
        let _ = file.write_all(b"\0");
    }
}

/// Give the watchdog back: the letter V tells the kernel this is on
/// purpose, and it stops counting.
fn release_watchdog() {
    if let Some(Watchdog(mut file, _)) = WATCHDOG.lock().unwrap().take() {
        let _ = file.write_all(b"V");
        info!("guard: watchdog released");
    }
}

/// Once in the life of this program, the first time it has nothing to
/// guard: stop a watchdog that an earlier run of it left counting.
///
/// A run that ended without saying goodbye (it crashed, it was killed)
/// left the watchdog counting, which is the point: a node whose guard is
/// gone must not go on running machines from the store. The run that
/// follows takes the watchdog again if there are such machines. If there
/// are none (the last one was moved away just before), nobody took it,
/// and the node restarted half a minute later with nothing on it that
/// called for that, taking its other machines down. Seen in the lab.
fn calm_a_watchdog_left_counting() {
    static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if DONE.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let Some(device) = watchdog_device() else { return };
    // Opening it takes it; the letter V and closing give it back stopped.
    if let Ok(mut file) = std::fs::OpenOptions::new().write(true).open(&device) {
        let _ = file.write_all(b"V");
        info!("guard: nothing from the shared store runs here; a watchdog left counting by an earlier run, if any, is stopped");
    }
}

// ---- maintenance ----------------------------------------------------------------------

fn maintenance_key(id: u64) -> String {
    format!("node/{id}/maintenance")
}

/// Whether `id` said it was being stopped on purpose.
pub async fn in_maintenance(cluster: &Cluster, id: u64) -> bool {
    cluster.get(&maintenance_key(id)).await.is_some()
}

/// The API is being stopped on purpose (SIGTERM): say so and let go of the
/// watchdog. The machines keep running; nobody should take them for lost.
pub async fn going_down() {
    if let Some(cluster) = crate::cluster::current().await {
        let said = cluster.write(Command::Put {
            key: maintenance_key(cluster.id()),
            value: json!(chrono::Utc::now().to_rfc3339()),
        });
        match tokio::time::timeout(Duration::from_secs(3), said).await {
            Ok(Ok(_)) => {
                info!("guard: stopping on purpose; the cluster knows");
                // Written directly: this process is about to end.
                let event = json!({ "at": chrono::Utc::now(), "node": sysinfo::System::host_name().unwrap_or_default(), "level": "info",
                    "text": "Its API was stopped on purpose. The node is in maintenance: its machines go on running and nobody takes them." });
                let key = format!("event/{:013}-{:x}-stop", chrono::Utc::now().timestamp_millis(), cluster.id());
                let _ = tokio::time::timeout(Duration::from_secs(2), cluster.write(Command::Put { key, value: event })).await;
            }
            _ => warn!("guard: stopping on purpose, and the cluster could not be told"),
        }
    }
    release_watchdog();
}

/// What this node knows of a member, for whoever looks at the cluster.
pub async fn about(cluster: &Cluster, id: u64) -> Value {
    let mut stores = serde_json::Map::new();
    for store in stores_i_reach() {
        stores.insert(store.clone(), json!({ "silentSecs": silent_on(&store, id).map(|d| d.as_secs()), "gone": gone_from(&store, id) }));
    }
    json!({
        "storeSilentSecs": silent_on_the_store(id).map(|d| d.as_secs()),
        "goneFromStore": gone_from_the_store(id),
        "stores": stores,
        "maintenance": in_maintenance(cluster, id).await,
    })
}

/// What a person calls a store, in a sentence.
fn called(store: &str, names: &std::collections::BTreeMap<String, String>) -> String {
    match names.get(store) {
        _ if store == crate::stores::DEFAULT => "the shared store".to_string(),
        Some(name) => format!("the store {name}"),
        None => format!("the store {store}"),
    }
}

/// Which of the stores that machines run from here must have their
/// machines killed: those this node has not written its beat to for its
/// own limit. `since`: for each store in use, how many machines use it and
/// the time since this node last wrote its beat there.
fn stores_to_kill(since: &std::collections::BTreeMap<String, (usize, Duration)>, own_limit: Duration) -> Vec<String> {
    since.iter().filter(|(_, (running, since_beat))| verdict(*running, *since_beat, own_limit) == Verdict::Kill).map(|(store, _)| store.clone()).collect()
}

// ---- the round ---------------------------------------------------------------------------

/// Runs for the life of the API.
pub async fn run() {
    let mut back = false;
    let mut said_kill: std::collections::BTreeSet<String> = Default::default();
    loop {
        tokio::time::sleep(crate::timing::now().beat).await;
        let Some(cluster) = crate::cluster::current().await else {
            release_watchdog();
            continue;
        };
        // Back from being stopped on purpose.
        if !back && cluster.status().has_quorum {
            if in_maintenance(&cluster, cluster.id()).await {
                let _ = cluster.write(Command::Delete { key: maintenance_key(cluster.id()) }).await;
                crate::events::note(crate::events::Level::Info, None, "Its API is running again. The node is out of maintenance.");
            }
            crate::drain::after_a_restart(&cluster).await;
            crate::power::back(&cluster).await;
            back = true;
        }

        let running = shared_machines_running();
        // Every store of the cluster is guarded on its own. A machine
        // needs every store it keeps a disk on; one whose stores cannot be
        // told from its disks is taken to be on the hand-mounted one.
        let marks = crate::stores::marks(&cluster).await;
        let uses: Vec<Vec<String>> = running.iter().map(watched_for).collect();
        let mut tended: std::collections::BTreeSet<String> = marks.keys().cloned().collect();
        tended.extend(uses.iter().flatten().cloned());
        let me = cluster.id();
        let others: Vec<u64> = cluster.status().members.iter().map(|m| m.id).filter(|id| *id != me).collect();
        for store in &tended {
            // The limit counts from the first time this node had a beat to
            // write there, not from when its API started: a node that ran
            // for an hour before its cluster got a store has not been
            // failing to reach it for an hour.
            at(store, |at| {
                at.trying_since.get_or_insert_with(Instant::now);
            });
            let dir = crate::stores::dir_of(store);
            look_at_the_others(store, &dir, others.clone());
            round_at_the_store(store.clone(), dir, me, cluster.addr().to_string(), marks.get(store).cloned());
        }
        // A store that is no longer the cluster's, and that nothing here
        // runs from, is no longer watched.
        at_stores().lock().unwrap().retain(|store, _| tended.contains(store));
        {
            let now = Instant::now();
            for at in at_stores().lock().unwrap().values_mut() {
                match reached(at, now) {
                    true => {
                        at.reached_since.get_or_insert(now);
                    }
                    false => at.reached_since = None,
                }
            }
        }

        let mut since: std::collections::BTreeMap<String, (usize, Duration)> = Default::default();
        for store in uses.iter().flatten() {
            let since_beat = seen_at(store, |at| at.last_written.or(at.trying_since).map(|t| t.elapsed())).flatten().unwrap_or_default();
            since.entry(store.clone()).or_insert((0, since_beat)).0 += 1;
        }
        let lost = stores_to_kill(&since, crate::timing::now().own_limit);
        // A replicated store has no beats. What tells there is whether
        // this node still sees most of the nodes of a machine's volumes:
        // DRBD refuses its writes from the moment it does not.
        let cut: std::collections::BTreeMap<String, Duration> =
            running.iter().filter_map(|vm| crate::replicated::without_majority(vm).filter(|d| *d >= crate::replicated::KILL_AFTER).map(|d| (vm.id.clone(), d))).collect();
        if running.is_empty() {
            release_watchdog();
            calm_a_watchdog_left_counting();
            said_kill.clear();
        } else if lost.is_empty() && cut.is_empty() {
            feed_watchdog();
            said_kill.clear();
        } else {
            let names: std::collections::BTreeMap<String, String> = crate::stores::entered(&cluster).await.into_iter().map(|s| (s.id, s.name)).collect();
            said_kill.retain(|store| lost.contains(store) || cut.contains_key(store));
            for store in &lost {
                if said_kill.insert(store.clone()) {
                    let (count, since_beat) = since[store];
                    error!(
                        "guard: this node has not reached {} for {}s. Its {count} machine(s) from it are \
                         being killed, so that another node can run them safely",
                        called(store, &names),
                        since_beat.as_secs()
                    );
                }
            }
            for (mut vm, used) in running.into_iter().zip(uses) {
                if let Some(without) = cut.get(&vm.id) {
                    if said_kill.insert(vm.id.clone()) {
                        error!("guard: this node has not seen most of the nodes of the replicated volumes of {} for {}s. It is being killed, so that it can be started whole", vm.id, without.as_secs());
                    }
                    if killed().lock().unwrap().insert(vm.id.clone()) {
                        crate::events::note(
                            crate::events::Level::Error,
                            Some((&vm.id, &vm.name)),
                            format!(
                                "The node stopped seeing most of the nodes that keep this machine's disk, {} s ago, and killed it: from that moment nothing it writes is kept. It is started again here when the node sees them again, unless another node has started it by then.",
                                without.as_secs()
                            ),
                        );
                    }
                    let _ = crate::vm::runner::kill_vm(&mut vm);
                    continue;
                }
                // The first of its stores that is lost is the one named.
                let Some(store) = used.iter().find(|store| lost.contains(store)) else { continue };
                if killed().lock().unwrap().insert(vm.id.clone()) {
                    crate::events::note(
                        crate::events::Level::Error,
                        Some((&vm.id, &vm.name)),
                        format!(
                            "The node could not reach {} for {} s and killed this machine, so that nothing writes to a disk it cannot be sure of. It is started again here when the store is back.",
                            called(store, &names),
                            since[store].1.as_secs()
                        ),
                    );
                }
                let _ = crate::vm::runner::kill_vm(&mut vm);
            }
            // The watchdog is fed only once they are really gone; if they
            // cannot be killed, the kernel takes the node down.
            let left = shared_machines_running().iter().any(|vm| cut.contains_key(&vm.id) || watched_for(vm).iter().any(|store| lost.contains(store)));
            if !left {
                feed_watchdog();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_beat_looks_different_each_time_it_is_written_and_only_then() {
        let store = std::env::temp_dir().join(format!("caiman-guard-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&store).unwrap();
        assert_eq!(look_at_beat(&store, 7), None, "no beat yet");
        write_beat(&store, 7, "http://n7", 1_796_000_000_000_000_041).unwrap();
        let first = look_at_beat(&store, 7).expect("a beat is there");
        assert_eq!(look_at_beat(&store, 7), Some(first), "looking does not change it");
        write_beat(&store, 7, "http://n7", 1_796_000_000_000_000_042).unwrap();
        let second = look_at_beat(&store, 7).unwrap();
        assert_ne!(first, second, "a beat one step later looks different");
        // The file says whose it is, for a person who looks, and a beat
        // does not rewrite it.
        let text = std::fs::read_to_string(store.join(NODES).join("7")).unwrap();
        assert!(text.contains("http://n7"), "{text}");
        assert!(!store.join(NODES).join(".7.new").exists());
        assert_eq!(look_at_beat(&store, 9), None);
        let _ = std::fs::remove_dir_all(store);
    }

    #[test]
    fn a_node_is_gone_only_after_standing_still_long_enough() {
        let mut watch = Watch::default();
        let start = Instant::now();
        let at = |secs: u64| start + Duration::from_secs(secs);
        let beats = |a: u64, b: u64| HashMap::from([(1u64, a), (2u64, b)]);

        assert_eq!(watch.still_for(1, at(0)), None, "not watching yet");
        watch.note(&beats(10, 10), at(0));
        watch.note(&beats(11, 10), at(5));
        watch.note(&beats(12, 10), at(10));
        // Node 1 keeps writing; node 2 has not moved since first seen.
        assert_eq!(watch.still_for(1, at(12)), Some(Duration::from_secs(2)));
        assert_eq!(watch.still_for(2, at(12)), Some(Duration::from_secs(12)));
        let take_after = crate::timing::Times::of(crate::timing::Profile::Normal).take_after;
        assert!(watch.still_for(2, at(44)).unwrap() < take_after);
        assert!(watch.still_for(2, at(45)).unwrap() >= take_after);
        // It writes again: the count starts over.
        watch.note(&beats(12, 11), at(50));
        assert_eq!(watch.still_for(2, at(52)), Some(Duration::from_secs(2)));
        // A node with no beat at all: silent for as long as this one watched.
        assert_eq!(watch.still_for(3, at(60)), Some(Duration::from_secs(60)));
    }

    #[test]
    fn a_node_that_loses_one_store_kills_only_what_runs_from_it() {
        let limit = Duration::from_secs(20);
        let secs = Duration::from_secs;
        let since = std::collections::BTreeMap::from([
            ("shared".to_string(), (2usize, secs(3))),
            ("st-0000abcd".to_string(), (1usize, secs(25))),
        ]);
        assert_eq!(stores_to_kill(&since, limit), vec!["st-0000abcd".to_string()]);
        // Both fresh: nothing dies. Both stale: both do.
        let fresh = std::collections::BTreeMap::from([("shared".to_string(), (2usize, secs(3))), ("st-0000abcd".to_string(), (1usize, secs(4)))]);
        assert!(stores_to_kill(&fresh, limit).is_empty());
        let stale = std::collections::BTreeMap::from([("shared".to_string(), (2usize, secs(30))), ("st-0000abcd".to_string(), (1usize, secs(40)))]);
        assert_eq!(stores_to_kill(&stale, limit).len(), 2);
        assert!(stores_to_kill(&Default::default(), limit).is_empty());
    }

    #[test]
    fn each_store_is_watched_on_its_own() {
        // Names no other test uses: what is kept of stores is one for the process.
        let (a, b) = ("test-store-a", "test-store-b");
        let now = Instant::now();
        let long_ago = now.checked_sub(Duration::from_secs(3600)).expect("the clock has run for an hour");
        // This node writes to both; node 7 writes to a and has never been seen on b.
        for store in [a, b] {
            at(store, |at| {
                at.last_written = Some(now);
                at.reached_since = Some(long_ago);
                at.watch.began = Some(long_ago);
                at.watch.note(&HashMap::from([(1u64, 1u64)]), now);
            });
        }
        at(a, |at| at.watch.note(&HashMap::from([(7u64, 5u64)]), now));
        assert!(i_reach(a) && i_reach(b));
        assert!(writing_to(a, 7) && !gone_from(a, 7));
        assert!(!writing_to(b, 7) && gone_from(b, 7));
        // It has storage, so it is alive; and it is not gone, though one store lost it.
        assert!(writing_to_the_store(7));
        assert!(!gone_from_the_store(7));
        assert!(has_all(&[a.to_string()], 7, 1));
        assert!(!has_all(&[a.to_string(), b.to_string()], 7, 1));
        assert!(has_all(&[a.to_string(), b.to_string()], 1, 1));
        // A node seen on neither is gone from both.
        assert!(gone_from(a, 9) && gone_from(b, 9));
        // Having only just got a store back, this node has not looked yet.
        at(a, |at| at.reached_since = Some(now));
        assert!(i_reach(a) && !gone_from(a, 9), "what it remembers is from before");
        at(a, |at| at.reached_since = Some(long_ago));
        assert!(gone_from(a, 9));
        // A store this node cannot reach says nothing about anyone.
        at(b, |at| at.last_written = Some(long_ago));
        assert!(!i_reach(b) && !gone_from(b, 9) && !writing_to(b, 1));
        assert!(!has_all(&[b.to_string()], 1, 1));
        // And one that is only asked about is not kept.
        assert!(!i_reach("test-store-none") && silent_on("test-store-none", 7).is_none());
        assert!(seen_at("test-store-none", |_| ()).is_none());
        at_stores().lock().unwrap().retain(|store, _| store != a && store != b);
    }

    #[test]
    fn a_node_kills_its_machines_before_anyone_may_take_them() {
        let limit = Duration::from_secs(20);
        assert_eq!(verdict(0, Duration::from_secs(500), limit), Verdict::Idle);
        assert_eq!(verdict(2, Duration::from_secs(4), limit), Verdict::Guarding);
        // An API just restarted, machines running, no beat written yet.
        assert_eq!(verdict(2, Duration::from_secs(5), limit), Verdict::Guarding);
        assert_eq!(verdict(2, limit, limit), Verdict::Kill);
        // A shorter limit kills sooner. The order the whole thing rests on
        // is checked with the profiles, in `timing`.
        assert_eq!(verdict(2, Duration::from_secs(16), Duration::from_secs(15)), Verdict::Kill);
    }
}
