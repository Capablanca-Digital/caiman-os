//! Moving a running machine into another monitor without stopping it for
//! longer than its last few pages take.
//!
//! The monitor that has the machine (the sender) copies all of its memory
//! to a monitor started to receive it (`--incoming`), while the machine
//! runs. Pages written meanwhile are noted, by KVM for the guest and by
//! `GuestMemory::write_slice` for this program's devices, and sent again,
//! round after round. When what is left would take no longer than the
//! stop allowed, the machine is stopped, the rest goes across with the
//! state of its processors and devices, and the receiver takes over: it
//! says it is ready, is told to go, and runs. Until it is told to go the
//! sender can take the machine back and go on as if nothing had happened.
//!
//! The two speak over one Unix socket, and then who carries those bytes
//! between two nodes is not this file's business; or straight to each
//! other over TCP, sealed with a key made for this move (`sealed.rs`).
//!
//! On the wire, after a greeting, one message after another:
//!
//!   PAGES addr len bytes   a run of pages
//!   ZEROS addr len         a run of pages that are all zeros
//!   PACKED addr len n bytes a run of pages, packed (lz4) into n bytes;
//!                          only to a receiver known to take them
//!   ROUND n pages          the end of a round, for the log
//!   SUMS  count sums       a checksum of every page (only when verifying)
//!   STATE len json         the machine is stopped; this is the rest of it
//!   GO                     the machine is the receiver's: run it
//!   ABORT len text         the sender keeps the machine
//!
//! and back, after STATE: a byte (1 ready, 0 not) and a text; and after
//! GO, a byte to say it was heard.
//!
//! That last byte is what makes sure the machine ends up somewhere. A GO
//! that never arrives leaves a receiver that ends without running; a
//! sender that took its own GO for delivered would end too, and the
//! machine would run nowhere. So a sender that hears nothing back finds
//! out from the disk, which the receiver holds from the moment it is
//! ready until it ends: if the disk can be taken, the receiver is gone
//! and the machine goes on here; if it cannot for longer than a receiver
//! waits for its GO, the receiver is running it.
//!
//! That is for two monitors on one disk. When the receiver has a copy of
//! its own of every disk (`apart`: a machine moving to another cluster),
//! the disk tells nothing: this side could always take its own. There a
//! sender that hears nothing back stays stopped (`unsure`) until whoever
//! runs the move has found out from the other side and says which it is:
//! better stopped a while than running in two places. And the receiver
//! waits for its GO as long as the sender says, for between ready and GO
//! the last of the disks is taken across.

use std::io::{BufReader, BufWriter, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use tracing::{info, warn};

use crate::control::Machine;
use crate::device::platform::VmEvent;
use crate::kvm::memory::{GuestMemory, PAGE};
use crate::sealed::{Behind, Key, Opened, Sealed, Wire};

const MAGIC: &[u8; 16] = b"CAIMANOS-MOVING\n";
/// The format of what goes over the wire. Kept apart from the format of
/// a saved machine, though the state inside is the same.
pub const FORMAT: u64 = 1;
/// The same on the wire, for a machine whose drivers took something a
/// monitor of before did not offer (`virtio::net::needs_newer`). Such a
/// monitor takes only [`FORMAT`], so it refuses the machine at the first
/// word instead of running it with a card it does not know how to serve.
/// A machine that took nothing new still goes as [`FORMAT`], to any monitor.
pub const FORMAT_NEWER: u64 = 2;
/// How the machine being sent now was announced.
static SENT_AS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(FORMAT);
/// The newest format this monitor sends and takes: a machine with a
/// network card that offers interrupts by message
/// (`virtio::net::level_needed` says 4; 3 is a driver that left work to
/// the card).
pub const FORMAT_LATEST: u64 = 4;

const PAGES: u8 = 1;
const ZEROS: u8 = 2;
const ROUND: u8 = 3;
const SUMS: u8 = 4;
const STATE: u8 = 5;
const GO: u8 = 6;
const ABORT: u8 = 7;
const PACKED: u8 = 8;

/// The most pages in one message.
const RUN_MAX: usize = 256;
/// Rounds after which a machine that keeps writing is not going to stop.
const ROUNDS_MAX: u64 = 40;
/// Rounds in a row without what is left getting clearly smaller.
const STALLED_AFTER: u32 = 4;
/// How long a receiver that is ready waits to be told to run before it
/// ends, letting go of the disk.
const WAITS_FOR_GO: Duration = Duration::from_secs(10);
/// How long a sender waits for the word that its GO was heard.
const HEARD_WITHIN: Duration = Duration::from_secs(2);
/// And how long it then goes on trying the disk before taking the
/// receiver to be running the machine: longer than `WAITS_FOR_GO`.
const DISK_TELLS_WITHIN: Duration = Duration::from_secs(15);
/// How long a sender whose receiver has disks of its own waits for the
/// decision, and tells that receiver to wait for its GO a little longer:
/// the last pieces of the disks cross in that time.
const DECIDED_APART: Duration = Duration::from_secs(600);
/// How long a sender told to hold waits for the decision: less than a
/// receiver waits for its GO.
const DECIDED_WITHIN: Duration = Duration::from_secs(8);
/// A round this small says little about how fast the link is.
const ENOUGH_TO_MEASURE: u64 = 4 << 20;
/// What two monitors that speak straight to each other say first, sealed:
/// one that can say it has the key of this move.
const HELLO: &[u8; 16] = b"CAIMANOS-DIRECT\n";
/// How long one that connected has to say it.
const SAYS_HELLO_WITHIN: Duration = Duration::from_secs(5);
/// Straight across the network nobody else watches the link: a sender
/// that cannot hand over a byte for this long, or a receiver that hears
/// nothing for this long, takes the other for gone.
const LINK_QUIET: Duration = Duration::from_secs(20);
const SENDER_QUIET: Duration = Duration::from_secs(60);

type Out = Box<dyn Write + Send>;
type Back = Box<dyn Read + Send>;

fn put(out: &mut (impl Write + ?Sized), word: u64) -> std::io::Result<()> {
    out.write_all(&word.to_le_bytes())
}

fn take(input: &mut (impl Read + ?Sized)) -> Result<u64> {
    let mut word = [0u8; 8];
    input.read_exact(&mut word).context("the other side went away")?;
    Ok(u64::from_le_bytes(word))
}

fn take_text(input: &mut (impl Read + ?Sized), most: u64) -> Result<Vec<u8>> {
    let len = take(input)?;
    ensure!(len <= most, "a message of {len} bytes is not one of ours");
    let mut text = vec![0u8; len as usize];
    input.read_exact(&mut text).context("the other side went away")?;
    Ok(text)
}

/// A page as one number: enough to tell two copies apart, cheap enough to
/// do for every page of a machine.
fn sum_of(page: &[u8]) -> u64 {
    page.chunks_exact(8).fold(0xcbf2_9ce4_8422_2325u64, |sum, word| {
        (sum ^ u64::from_le_bytes(word.try_into().unwrap())).wrapping_mul(0x0000_0100_0000_01b3).rotate_left(23)
    })
}

/// The sum of every page of memory, in the order of its regions.
pub fn sums(mem: &GuestMemory) -> Vec<u64> {
    mem.regions().flat_map(|(_, bytes)| bytes.chunks_exact(PAGE).map(sum_of).collect::<Vec<_>>()).collect()
}

/// The guest addresses of the pages on which two sets of sums disagree.
fn differing(mem: &GuestMemory, theirs: &[u64], mine: &[u64]) -> Vec<u64> {
    let addresses = mem.regions().flat_map(|(addr, bytes)| (0..bytes.len() / PAGE).map(move |page| addr + (page * PAGE) as u64));
    addresses.zip(theirs.iter().zip(mine)).filter(|(_, (a, b))| a != b).map(|(addr, _)| addr).collect()
}

/// How many of the pages that differ travel back to the sender whole, so
/// that it can say what differs in them.
const SHOWN: usize = 2;
/// What follows this in a refusal is for the sender's eyes, not a person's.
const ARRIVED: &str = "\n#arrived ";

/// The receiver's copy of the first pages that differ, as text to put
/// after its refusal: `address=hex` for each.
fn what_arrived(mem: &GuestMemory, wrong: &[u64]) -> String {
    let pages: Vec<String> = wrong
        .iter()
        .take(SHOWN)
        .filter_map(|addr| Some(format!("{addr:#x}={}", mem.read_slice(*addr, PAGE).ok()?.iter().map(|b| format!("{b:02x}")).collect::<String>())))
        .collect();
    if pages.is_empty() { String::new() } else { format!("{ARRIVED}{}", pages.join(" ")) }
}

/// What the sender can tell about a refusal over pages that differ: for
/// each page the receiver sent back, how the two copies differ, whether
/// this side's copy changed after its sum was taken, and whether the page
/// was among those sent last or sent again at all. That says which of
/// three things happened: something wrote here while the machine was
/// stopped, something wrote without the page being marked, or the page
/// did not travel as it was.
fn told_apart(mem: &GuestMemory, said: &str, sums_sent: &[u64], last: &[Vec<u64>], ever: &[Vec<u64>]) -> String {
    let Some((for_people, pages)) = said.split_once(ARRIVED) else { return said.to_string() };
    let mut told = for_people.to_string();
    for page in pages.split(' ') {
        let Some((addr, hex)) = page.split_once('=') else { continue };
        let Ok(addr) = u64::from_str_radix(addr.trim_start_matches("0x"), 16) else { continue };
        let theirs: Vec<u8> = (0..hex.len() / 2).filter_map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()).collect();
        let Ok(mine) = mem.read_slice(addr, PAGE) else { continue };
        if theirs.len() != PAGE {
            continue;
        }
        // Where the page is among the regions, to look it up in the sets.
        let mut place = None;
        let mut before = 0usize;
        for (index, (start, bytes)) in mem.regions().enumerate() {
            if addr >= start && addr < start + bytes.len() as u64 {
                place = Some((index, ((addr - start) as usize) / PAGE, before + ((addr - start) as usize) / PAGE));
            }
            before += bytes.len() / PAGE;
        }
        let Some((index, page, nth)) = place else { continue };
        let marked = |set: &[Vec<u64>]| set.get(index).and_then(|bits| bits.get(page / 64)).is_some_and(|word| word >> (page % 64) & 1 == 1);
        let differ: Vec<usize> = (0..PAGE).filter(|i| mine[*i] != theirs[*i]).collect();
        let first = differ.first().copied().unwrap_or(0);
        let shown = |bytes: &[u8]| bytes[first..(first + 24).min(PAGE)].iter().map(|b| format!("{b:02x}")).collect::<String>();
        let changed_since = sums_sent.get(nth).is_some_and(|sum| *sum != sum_of(&mine));
        told.push_str(&format!(
            "\n  {addr:#x}: {} bytes differ, from +{first:#x} to +{:#x}. Here: {}. There: {}. Changed here after its sum was taken: {}. Sent in the last round: {}. Sent again after the first round: {}.",
            differ.len(),
            differ.last().copied().unwrap_or(0),
            shown(&mine),
            shown(&theirs),
            if changed_since { "YES" } else { "no" },
            if marked(last) { "yes" } else { "NO" },
            if marked(ever) { "yes" } else { "NO" },
        ));
    }
    told
}

fn count(bits: &[Vec<u64>]) -> u64 {
    bits.iter().flatten().map(|word| word.count_ones() as u64).sum()
}

fn join(into: &mut [Vec<u64>], more: &[Vec<u64>]) {
    for (mine, theirs) in into.iter_mut().zip(more) {
        for (word, other) in mine.iter_mut().zip(theirs) {
            *word |= other;
        }
    }
}

/// What to do after a round, with `pending` pages changed since.
#[derive(Debug, PartialEq)]
enum Next {
    /// Little enough is left: stop the machine and send it.
    Stop,
    /// Send what changed and look again.
    Again,
    /// It is not getting smaller, and finishing was allowed whatever it takes.
    StopAnyway,
    /// It is not getting smaller: leave the machine running here.
    GiveUp,
}

/// `best` is the least that has been left so far and `stalled` the rounds
/// in a row that did not clearly improve on it; both are kept up here.
fn what_next(pending: u64, would_stop_ms: u64, round: u64, best: &mut u64, stalled: &mut u32, options: &Options) -> Next {
    if would_stop_ms <= options.aim_ms.min(options.downtime_ms) {
        return Next::Stop;
    }
    if pending < *best / 10 * 9 {
        (*best, *stalled) = (pending, 0);
    } else {
        *stalled += 1;
    }
    if round > ROUNDS_MAX || *stalled >= STALLED_AFTER {
        // As small as it is going to get. Good enough if it is within
        // what was allowed, though it is not what was aimed for.
        return if would_stop_ms <= options.downtime_ms {
            Next::Stop
        } else if options.allow_stop {
            Next::StopAnyway
        } else {
            Next::GiveUp
        };
    }
    Next::Again
}

#[derive(Default, Clone, Copy)]
struct Sent {
    pages: u64,
    bytes: u64,
    /// Microseconds spent handing bytes to whatever carries them: when
    /// that is most of a round, the way across is what holds it back.
    writing_us: u64,
    /// Bytes as they went: fewer than `bytes` when pages were packed.
    wire: u64,
    /// Microseconds spent packing them.
    packing_us: u64,
}

/// On the receiving side: microseconds spent waiting for pages to come,
/// and putting them in place. One arrival per monitor, so one count.
static WAITED_US: AtomicU64 = AtomicU64::new(0);
static PLACED_US: AtomicU64 = AtomicU64::new(0);
static ARRIVED_BYTES: AtomicU64 = AtomicU64::new(0);

/// Send pages of memory: those with their bit set in `which`, or all of
/// them. The first time round the receiver's memory is all zeros, so
/// pages of zeros need not be sent (`skip_zeros`); later a page that has
/// become zeros must be said to be.
///
/// With `pack`, each run is packed, and goes packed if that saves a
/// tenth or more: what does not pack (what is already packed, or
/// encrypted) costs the try and nothing else.
fn send_pages(out: &mut (impl Write + ?Sized), mem: &GuestMemory, which: Option<&[Vec<u64>]>, skip_zeros: bool, pack: bool, gone: &AtomicU64) -> Result<Sent> {
    let mut sent = Sent::default();
    let mut packed = if pack { vec![0u8; lz4_flex::block::get_maximum_output_size(RUN_MAX * PAGE)] } else { Vec::new() };
    // What is packed is a copy taken first, never the guest's memory as
    // it stands. Packing looks back at what it has already packed and
    // says "the same as back there": done over memory the guest is
    // writing, a page the guest left alone was put together from a
    // neighbour that changed meanwhile. The neighbour is sent again; the
    // page that stayed still is not, and stayed wrong at the receiver.
    let mut still = if pack { vec![0u8; RUN_MAX * PAGE] } else { Vec::new() };
    for (index, (guest_addr, bytes)) in mem.regions().enumerate() {
        let pages = bytes.len() / PAGE;
        let wanted = |page: usize| which.is_none_or(|bits| bits[index][page / 64] >> (page % 64) & 1 == 1);
        let empty = |page: usize| bytes[page * PAGE..(page + 1) * PAGE].iter().all(|b| *b == 0);
        let mut page = 0;
        while page < pages {
            if !wanted(page) {
                page += 1;
                continue;
            }
            let (start, zeros) = (page, empty(page));
            page += 1;
            while page < pages && page - start < RUN_MAX && wanted(page) && empty(page) == zeros {
                page += 1;
            }
            if zeros && skip_zeros {
                continue;
            }
            let len = (page - start) * PAGE;
            let run = &bytes[start * PAGE..page * PAGE];
            let (run, smaller) = if pack && !zeros {
                let began = Instant::now();
                still[..len].copy_from_slice(run);
                let size = lz4_flex::block::compress_into(&still[..len], &mut packed).unwrap_or(usize::MAX);
                sent.packing_us += began.elapsed().as_micros() as u64;
                (&still[..len], (size <= len - len / 10).then_some(&packed[..size]))
            } else {
                (run, None)
            };
            out.write_all(&[if zeros { ZEROS } else if smaller.is_some() { PACKED } else { PAGES }])?;
            put(out, guest_addr + (start * PAGE) as u64)?;
            put(out, len as u64)?;
            if !zeros {
                let going = smaller.unwrap_or(run);
                let began = Instant::now();
                if smaller.is_some() {
                    put(out, going.len() as u64)?;
                }
                out.write_all(going)?;
                sent.writing_us += began.elapsed().as_micros() as u64;
                sent.bytes += len as u64;
                sent.wire += going.len() as u64;
                gone.fetch_add(going.len() as u64, Ordering::Relaxed);
            }
            sent.pages += (page - start) as u64;
        }
    }
    Ok(sent)
}

/// What the receiver was told, once memory has been dealt with.
enum Told {
    /// Pages were put in place; there is more to come.
    More,
    Sums(Vec<u64>),
    State(Value),
    Go,
    Abort(String),
}

/// Take one message and act on it.
fn take_message(input: &mut (impl Read + ?Sized), mem: &GuestMemory, buf: &mut Vec<u8>) -> Result<Told> {
    let mut tag = [0u8; 1];
    input.read_exact(&mut tag).context("the other side went away")?;
    match tag[0] {
        PAGES | ZEROS | PACKED => {
            let (addr, len) = (take(input)?, take(input)? as usize);
            ensure!(len > 0 && len % PAGE == 0 && len <= RUN_MAX * PAGE && addr % PAGE as u64 == 0, "pages at {addr:#x} for {len} bytes are not a run of whole pages");
            if tag[0] == PACKED {
                let size = take(input)? as usize;
                ensure!(size > 0 && size <= len, "{size} bytes are not {len} bytes of pages packed");
                let began = Instant::now();
                let mut packed = vec![0u8; size];
                input.read_exact(&mut packed).context("the other side went away in the middle of a page")?;
                let came = Instant::now();
                buf.resize(len, 0);
                let unpacked = lz4_flex::block::decompress_into(&packed, buf).map_err(|e| anyhow::anyhow!("pages at {addr:#x} arrived packed and do not unpack: {e}"))?;
                ensure!(unpacked == len, "pages at {addr:#x} unpack to {unpacked} bytes, not the {len} they were said to be");
                mem.write_slice(buf, addr)?;
                WAITED_US.fetch_add(came.duration_since(began).as_micros() as u64, Ordering::Relaxed);
                PLACED_US.fetch_add(came.elapsed().as_micros() as u64, Ordering::Relaxed);
                ARRIVED_BYTES.fetch_add(len as u64, Ordering::Relaxed);
            } else if tag[0] == PAGES {
                buf.resize(len, 0);
                let began = Instant::now();
                input.read_exact(buf).context("the other side went away in the middle of a page")?;
                let came = Instant::now();
                mem.write_slice(buf, addr)?;
                WAITED_US.fetch_add(came.duration_since(began).as_micros() as u64, Ordering::Relaxed);
                PLACED_US.fetch_add(came.elapsed().as_micros() as u64, Ordering::Relaxed);
                ARRIVED_BYTES.fetch_add(len as u64, Ordering::Relaxed);
            } else {
                mem.zero_range(addr, len)?;
            }
            Ok(Told::More)
        }
        ROUND => {
            let (round, pages) = (take(input)?, take(input)?);
            info!("arriving: round {round} brought {pages} pages");
            Ok(Told::More)
        }
        SUMS => {
            let count = take(input)?;
            ensure!(count == mem.size() / PAGE as u64, "sums for {count} pages, and this machine has {}", mem.size() / PAGE as u64);
            let mut raw = vec![0u8; count as usize * 8];
            input.read_exact(&mut raw).context("the other side went away")?;
            Ok(Told::Sums(raw.chunks_exact(8).map(|w| u64::from_le_bytes(w.try_into().unwrap())).collect()))
        }
        STATE => Ok(Told::State(serde_json::from_slice(&take_text(input, 64 << 20)?).context("the state that arrived cannot be read")?)),
        GO => Ok(Told::Go),
        ABORT => Ok(Told::Abort(String::from_utf8_lossy(&take_text(input, 1 << 16)?).into_owned())),
        other => bail!("a message of kind {other} is not one of ours"),
    }
}

// -- The receiving side -----------------------------------------------------

/// A machine that has arrived whole and has not run yet.
pub struct Arrival {
    pub state: Value,
    wire: Wire,
    out: Out,
    back: Back,
    /// When the state arrived, and what has been done since and when:
    /// told to the sender with "ready", so that it can say where the
    /// time the machine was stopped went.
    arrived: Instant,
    marks: Vec<(&'static str, Instant)>,
}

/// Wait on `path` for a machine to be sent, and take it: its memory goes
/// into `mem`, its state is returned. The machine built here must have
/// the shape of the one that comes.
/// Where a machine may also arrive straight from the other monitor:
/// an address of this node to listen on, and the key of the move.
pub struct Direct {
    pub ip: IpAddr,
    pub key: Key,
}

/// Wait for a machine to arrive: on the Unix socket `path`, and, with
/// `direct`, on a TCP port of this node, whose number is left in
/// `<path>.port` for whoever tells the sender where to come.
pub fn receive(path: &Path, direct: Option<&Direct>, mem: &GuestMemory, cpus: u8, mem_mib: u64) -> Result<Arrival> {
    let _ = std::fs::remove_file(path);
    let port_file = format!("{}.port", path.display());
    let _ = std::fs::remove_file(&port_file);
    let listener = UnixListener::bind(path).with_context(|| format!("listening on {}", path.display()))?;
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    let across = match direct {
        Some(direct) => {
            let across = TcpListener::bind(SocketAddr::new(direct.ip, 0)).with_context(|| format!("listening on {}", direct.ip))?;
            let port = across.local_addr()?.port();
            let unfinished = format!("{port_file}.new");
            std::fs::write(&unfinished, port.to_string()).and_then(|()| std::fs::rename(&unfinished, &port_file)).context("saying which port to come to")?;
            info!("waiting on {} and on {}:{port} for a machine to arrive", path.display(), direct.ip);
            Some((across, &direct.key))
        }
        None => {
            info!("waiting on {} for a machine to arrive", path.display());
            None
        }
    };
    let (wire, out, mut back) = whoever_comes(&listener, across)?;
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(&port_file);
    let taken = take_machine(&mut *back, mem, cpus, mem_mib);
    let mut arrival = Arrival { state: Value::Null, wire, out, back, arrived: Instant::now(), marks: Vec::new() };
    match taken {
        Ok((state, arrived)) => {
            arrival.state = state;
            arrival.arrived = arrived;
            arrival.mark("checked");
            Ok(arrival)
        }
        Err(e) => {
            arrival.refuse(&format!("{e:#}"));
            Err(e)
        }
    }
}

/// The first to come, by either way. One that comes across the network
/// must show that it has the key before anything it says is listened to;
/// one that cannot is turned away, and the wait goes on.
fn whoever_comes(local: &UnixListener, across: Option<(TcpListener, &Key)>) -> Result<(Wire, Out, Back)> {
    loop {
        let mut fds = vec![libc::pollfd { fd: local.as_raw_fd(), events: libc::POLLIN, revents: 0 }];
        if let Some((across, _)) = &across {
            fds.push(libc::pollfd { fd: across.as_raw_fd(), events: libc::POLLIN, revents: 0 });
        }
        if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) } < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e).context("waiting for the machine to arrive");
        }
        if fds[0].revents != 0 {
            let (stream, _) = local.accept().context("waiting for the machine to arrive")?;
            let back = BufReader::with_capacity(1 << 20, stream.try_clone()?);
            return Ok((Wire::Unix(stream.try_clone()?), Box::new(stream), Box::new(back)));
        }
        let Some((across, key)) = &across else { continue };
        let Ok((stream, from)) = across.accept() else { continue };
        let greeted = (|| -> Result<(Wire, Out, Back)> {
            stream.set_nodelay(true)?;
            stream.set_read_timeout(Some(SAYS_HELLO_WITHIN))?;
            stream.set_write_timeout(Some(LINK_QUIET))?;
            let mut back = Opened::new(BufReader::with_capacity(1 << 20, stream.try_clone()?), key, 0);
            let mut out = Sealed::new(stream.try_clone()?, key, 1);
            let mut hello = [0u8; 16];
            back.read_exact(&mut hello)?;
            ensure!(&hello == HELLO, "it did not say what a sender says first");
            out.write_all(b"ok")?;
            out.flush()?;
            stream.set_read_timeout(Some(SENDER_QUIET))?;
            Ok((Wire::Tcp(stream), Box::new(out), Box::new(back)))
        })();
        match greeted {
            Ok(talking) => {
                info!("the machine comes straight from {from}");
                return Ok(talking);
            }
            Err(e) => warn!("{from} came to the port a machine is awaited on and was turned away: {e:#}"),
        }
    }
}

/// Returns the state and the moment it had arrived whole.
fn take_machine(input: &mut (impl Read + ?Sized), mem: &GuestMemory, cpus: u8, mem_mib: u64) -> Result<(Value, Instant)> {
    let mut magic = [0u8; 16];
    input.read_exact(&mut magic).context("the other side went away")?;
    ensure!(&magic == MAGIC, "what is arriving is not a machine being moved");
    let format = take(input)?;
    ensure!((FORMAT..=FORMAT_LATEST).contains(&format), "the machine is sent in format {format} and this version takes formats {FORMAT} to {FORMAT_LATEST}: this node's caiman-vmm is older than the one the machine runs under");
    let greeting: Value = serde_json::from_slice(&take_text(input, 1 << 16)?).context("the greeting cannot be read")?;
    ensure!(
        greeting["cpus"].as_u64() == Some(cpus as u64) && greeting["mem_mib"].as_u64() == Some(mem_mib),
        "a machine of {} vCPUs and {} MiB is arriving, and this one was built with {cpus} and {mem_mib}",
        greeting["cpus"],
        greeting["mem_mib"]
    );
    // Whatever the start put in memory gives way to what the machine has.
    mem.zero();
    let started = Instant::now();
    let mut buf = Vec::new();
    let mut theirs = None;
    let state = loop {
        match take_message(input, mem, &mut buf)? {
            Told::More => {}
            Told::Sums(sums) => theirs = Some(sums),
            Told::State(state) => break state,
            Told::Abort(why) => bail!("the sender gave up: {why}"),
            Told::Go => bail!("told to run before the machine had arrived"),
        }
    };
    let arrived = Instant::now();
    info!("arrived whole in {} ms", started.elapsed().as_millis());
    if let Some(theirs) = theirs {
        let wrong = differing(mem, &theirs, &sums(mem));
        ensure!(
            wrong.is_empty(),
            "{} pages arrived different from what the sender has, the first at {}{}",
            wrong.len(),
            wrong.iter().take(8).map(|a| format!("{a:#x}")).collect::<Vec<_>>().join(" "),
            what_arrived(mem, &wrong)
        );
        info!("every page checked against the sender's: all {} the same", theirs.len());
    }
    Ok((state, arrived))
}

impl Arrival {
    /// Tell the sender this machine is ready to run, and wait to be told
    /// to. An error means the sender kept it: nothing here must run.
    pub fn ready(&mut self) -> Result<()> {
        self.mark("ready");
        let took = json!({
            "steps": self.took(),
            "copy": {
                "mib": ARRIVED_BYTES.load(Ordering::Relaxed) >> 20,
                "waitingForPagesMs": WAITED_US.load(Ordering::Relaxed) / 1000,
                "puttingInPlaceMs": PLACED_US.load(Ordering::Relaxed) / 1000,
            },
        })
        .to_string();
        self.out.write_all(&[1])?;
        put(&mut *self.out, took.len() as u64)?;
        self.out.write_all(took.as_bytes())?;
        self.out.flush()?;
        // Not for ever: a sender that is gone without a word must not
        // leave this monitor holding the disk.
        // A sender whose disks are not these says how long it may be.
        let waits = self.state["apart"]["waitsForGoSecs"].as_u64().map(|secs| Duration::from_secs(secs.clamp(1, 3600))).unwrap_or(WAITS_FOR_GO);
        self.wire.set_read_timeout(Some(waits))?;
        let mut tag = [0u8; 1];
        self.back.read_exact(&mut tag).context("the sender went away, or said nothing for too long, before saying to run")?;
        match tag[0] {
            GO => {
                // Heard. The sender lets go of the machine on this word.
                let _ = self.out.write_all(&[1]);
                let _ = self.out.flush();
                Ok(())
            }
            ABORT => bail!("the sender kept the machine: {}", String::from_utf8_lossy(&take_text(&mut *self.back, 1 << 16).unwrap_or_default())),
            other => bail!("expected to be told to run, and got a message of kind {other}"),
        }
    }

    /// Note that a step of taking the machine over is done.
    pub fn mark(&mut self, step: &'static str) {
        self.marks.push((step, Instant::now()));
    }

    /// How long each step took, in microseconds, in the order done.
    fn took(&self) -> Value {
        let mut last = self.arrived;
        let steps: Vec<Value> = self
            .marks
            .iter()
            .map(|(step, at)| {
                let took = at.duration_since(last).as_micros() as u64;
                last = *at;
                json!([step, took])
            })
            .collect();
        json!(steps)
    }

    /// Tell the sender this machine cannot take over, and why.
    pub fn refuse(&mut self, why: &str) {
        let _ = self.out.write_all(&[0]);
        let _ = put(&mut *self.out, why.len() as u64);
        let _ = self.out.write_all(why.as_bytes());
        let _ = self.out.flush();
    }
}

// -- The sending side -------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Check every page against the receiver's before letting it run.
    pub verify: bool,
    /// Wait for `commit` or `abort` once the receiver is ready.
    pub hold: bool,
    /// The longest the machine may be stopped, in milliseconds.
    pub downtime_ms: u64,
    /// What is aimed for: rounds go on while they keep getting what is
    /// left clearly smaller, down to this. Never more than `downtime_ms`.
    pub aim_ms: u64,
    /// Finish even if that means stopping for longer.
    pub allow_stop: bool,
    /// Pack pages on their way. Only for a receiver known to take them.
    pub pack: bool,
    /// The receiver has a copy of its own of every disk, which whoever
    /// runs the move brings up to date between ready and go. Then the
    /// disk cannot say who has the machine: a hand-over in doubt leaves
    /// it stopped here until told (`migrate-commit` or `migrate-abort`).
    pub apart: bool,
}

/// How a move is going, for whoever asks.
#[derive(Clone, Debug, Default)]
pub struct Progress {
    /// copying | stopped | ready | handing | unsure | done | failed
    pub phase: &'static str,
    pub round: u64,
    /// Pages that changed and have not been sent again yet.
    pub pending_pages: u64,
    pub sent_mib: u64,
    pub mib_per_s: u64,
    /// How long a stop now would last, by the last measure.
    pub would_stop_ms: u64,
    /// How long the machine was stopped, once it has been.
    pub stopped_ms: u64,
    pub seconds: u64,
    pub error: Option<String>,
    /// Where the time the machine was stopped went: steps in order, each
    /// with its microseconds, and the receiver's own account.
    pub timeline: Value,
    /// Whether the two monitors speak straight to each other.
    pub direct: bool,
}

impl Progress {
    pub fn as_json(&self) -> Value {
        json!({
            "phase": self.phase, "round": self.round, "pendingPages": self.pending_pages, "sentMib": self.sent_mib,
            "mibPerS": self.mib_per_s, "wouldStopMs": self.would_stop_ms, "stoppedMs": self.stopped_ms,
            "seconds": self.seconds, "error": self.error, "timeline": self.timeline, "direct": self.direct,
        })
    }
}

/// A move under way, or over.
/// How to reach the monitor that waits for the machine: its Unix socket,
/// or `tcp:<address>:<port>` with the key of the move.
fn reach(target: &str, key: Option<&Key>) -> Result<(Wire, Out, Back)> {
    let Some(addr) = target.strip_prefix("tcp:") else {
        let stream = UnixStream::connect(target).with_context(|| format!("reaching the receiver on {target}"))?;
        return Ok((Wire::Unix(stream.try_clone()?), Box::new(Behind::new(Box::new(BufWriter::with_capacity(1 << 20, stream.try_clone()?)))), Box::new(stream)));
    };
    let key = key.context("to speak straight to the other monitor a key is needed (key=<64 hexadecimal digits>)")?;
    let addr: SocketAddr = addr.parse().with_context(|| format!("\"{addr}\" is not an address and a port"))?;
    let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(3)).with_context(|| format!("reaching the receiver on {addr}"))?;
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(LINK_QUIET))?;
    stream.set_read_timeout(Some(SAYS_HELLO_WITHIN))?;
    let mut out = Sealed::new(stream.try_clone()?, key, 0);
    let mut back = Opened::new(stream.try_clone()?, key, 1);
    out.write_all(HELLO)?;
    out.flush()?;
    let mut ok = [0u8; 2];
    back.read_exact(&mut ok).context("the receiver did not take this move's key")?;
    ensure!(&ok == b"ok", "the receiver answered something else than that it is listening");
    // From here what is sent is sealed and written by a thread of its
    // own, while this one finds and packs the pages that come next.
    Ok((Wire::Tcp(stream), Box::new(Behind::new(Box::new(out))), Box::new(back)))
}

pub struct Move {
    /// The socket under the conversation, to be able to end it.
    wire: Wire,
    progress: Arc<Mutex<Progress>>,
    /// Bytes of memory sent so far, counted as they go: a round can be
    /// long, and whoever watches must see it move.
    gone: Arc<AtomicU64>,
    decide: Mutex<Option<Sender<bool>>>,
}

impl Move {
    pub fn progress(&self) -> Progress {
        let mut progress = self.progress.lock().unwrap().clone();
        progress.sent_mib = self.gone.load(Ordering::Relaxed) >> 20;
        progress
    }

    pub fn is_over(&self) -> bool {
        matches!(self.progress().phase, "done" | "failed")
    }

    /// End the conversation with the receiver, whatever it is doing: the
    /// move fails at once and the machine goes on here. Not once it has
    /// been handed over.
    pub fn cut(&self) {
        if !matches!(self.progress().phase, "handing" | "unsure" | "done" | "failed") {
            self.wire.cut();
        }
    }

    /// With `hold`: let the receiver run (`true`) or keep the machine.
    pub fn decide(&self, go: bool) -> Result<()> {
        // Not taken away: a hand-over left in doubt is decided a second time.
        let decide = self.decide.lock().unwrap();
        decide.as_ref().context("there is nothing to decide")?.send(go).ok().context("the move is already over")
    }
}

/// Start moving `machine` to the monitor waiting at `target`. Comes back
/// once the two are talking; the move goes on in its own thread.
pub fn start(machine: Arc<Machine>, target: &str, key: Option<&Key>, options: Options) -> Result<Arc<Move>> {
    let (wire, out, back) = reach(target, key)?;
    let direct = wire.is_direct();
    let progress = Arc::new(Mutex::new(Progress { phase: "copying", direct, ..Default::default() }));
    let (decide, decided) = std::sync::mpsc::channel();
    let gone = Arc::new(AtomicU64::new(0));
    let moving = Arc::new(Move { wire: wire.try_clone()?, progress: Arc::clone(&progress), gone: Arc::clone(&gone), decide: Mutex::new(Some(decide)) });
    std::thread::Builder::new()
        .name("moving".into())
        .spawn(move || {
            let started = Instant::now();
            let ended = send(&machine, wire, out, back, &options, &progress, &gone, decided, started).map_err(why_cut);
            let mut progress = progress.lock().unwrap();
            progress.seconds = started.elapsed().as_secs();
            match ended {
                Ok(()) => {
                    progress.phase = "done";
                    info!("moved away: stopped for {} ms, {} MiB sent in {} s", progress.stopped_ms, gone.load(Ordering::Relaxed) >> 20, progress.seconds);
                }
                Err(e) => {
                    warn!("not moved, and going on here: {e:#}");
                    progress.phase = "failed";
                    progress.error = Some(format!("{e:#}"));
                }
            }
        })
        .context("starting the thread that moves the machine")?;
    Ok(moving)
}

#[allow(clippy::too_many_arguments)]
/// An older monitor that is sent a machine in a format it does not take
/// says so in its own journal and closes; here that is only a connection
/// that was cut. When the machine went in a newer format, name that as
/// one cause among others: a monitor that died there looks the same.
fn why_cut(e: anyhow::Error) -> anyhow::Error {
    use std::io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset, UnexpectedEof};
    let sent_as = SENT_AS.load(std::sync::atomic::Ordering::Acquire);
    let cut = e.chain().any(|c| {
        c.downcast_ref::<std::io::Error>().is_some_and(|io| matches!(io.kind(), BrokenPipe | ConnectionAborted | ConnectionReset | UnexpectedEof))
    });
    if sent_as > FORMAT && cut {
        return e.context(format!(
            "the other node closed the connection: the monitor that was taking the machine there ended or gave it up, and that node's own log says why. One cause it would not name here: this machine is sent in format {sent_as}, for the way its network card works, and a caiman-vmm older than this one refuses that; a machine goes to such a node only after being shut down and started"
        ));
    }
    e
}

fn send(machine: &Machine, wire: Wire, mut out: Out, mut back: Back, options: &Options, progress: &Mutex<Progress>, gone: &AtomicU64, decided: Receiver<bool>, started: Instant) -> Result<()> {
    let (vm, mem) = (machine.vm.vm_fd(), &*machine.mem);
    wire.set_read_timeout(Some(Duration::from_secs(120)))?;

    let greeting = serde_json::to_vec(&json!({ "cpus": machine.cpus, "mem_mib": machine.mem_mib, "sent_by": env!("CARGO_PKG_VERSION") }))?;
    out.write_all(MAGIC)?;
    let sent_as = crate::virtio::net::level_needed();
    SENT_AS.store(sent_as, std::sync::atomic::Ordering::Release);
    put(&mut out, sent_as)?;
    put(&mut out, greeting.len() as u64)?;
    out.write_all(&greeting)?;

    mem.follow(vm, true)?;
    let mut stopped = false;
    let ended = copy_and_hand_over(machine, &wire, &mut *out, &mut *back, options, progress, gone, &decided, started, &mut stopped);
    if let Err(e) = &ended {
        // The receiver is told, so that it ends and lets go of whatever
        // it took; then this machine goes on where it is.
        let why = format!("{e:#}");
        let _ = out.write_all(&[ABORT]).and_then(|()| put(&mut out, why.len() as u64)).and_then(|()| out.write_all(why.as_bytes())).and_then(|()| out.flush());
        drop(out);
        wire.cut();
        if stopped {
            if let Some(disk) = &machine.disk {
                // The receiver may be a moment in letting go of the disk.
                let until = Instant::now() + Duration::from_secs(10);
                while let Err(e) = disk.take() {
                    if Instant::now() >= until {
                        warn!("the disk could not be taken back: {e:#}");
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
        let _ = mem.follow(vm, false);
        if stopped {
            machine.resume();
        }
    }
    ended
}

#[allow(clippy::too_many_arguments)]
fn copy_and_hand_over(
    machine: &Machine,
    wire: &Wire,
    out: &mut dyn Write,
    back: &mut dyn Read,
    options: &Options,
    progress: &Mutex<Progress>,
    gone: &AtomicU64,
    decided: &Receiver<bool>,
    started: Instant,
    stopped: &mut bool,
) -> Result<()> {
    let (vm, mem) = (machine.vm.vm_fd(), &*machine.mem);
    // Bytes a second, by the last round big enough to tell.
    let rate = std::cell::Cell::new(0u64);
    let round_of = |out: &mut dyn Write, round: u64, which: Option<&[Vec<u64>]>| -> Result<Sent> {
        let began = Instant::now();
        let sent = send_pages(out, mem, which, round == 0, options.pack, gone)?;
        out.write_all(&[ROUND])?;
        put(out, round)?;
        put(out, sent.pages)?;
        out.flush().context("sending to the receiver")?;
        if sent.bytes >= ENOUGH_TO_MEASURE || rate.get() == 0 {
            rate.set((sent.bytes.max(PAGE as u64) as u128 * 1_000_000 / began.elapsed().as_micros().max(1)) as u64);
        }
        let mut progress = progress.lock().unwrap();
        progress.round = round;
        progress.mib_per_s = rate.get() >> 20;
        progress.seconds = started.elapsed().as_secs();
        Ok(sent)
    };

    // All of it, with the machine running. Where its time went is kept:
    // it is nearly the whole of a move.
    let began = Instant::now();
    let first = round_of(out, 0, None)?;
    let first_ms = began.elapsed().as_millis() as u64;
    let copy = json!({
        "mib": first.bytes >> 20,
        "wireMib": first.wire >> 20,
        "packingMs": first.packing_us / 1000,
        "ms": first_ms,
        "handingOverMs": first.writing_us / 1000,
        "lookingAtMemoryMs": first_ms.saturating_sub((first.writing_us + first.packing_us) / 1000),
    });

    // What changed meanwhile, again and again, until little enough is left.
    let (mut best, mut stalled) = (u64::MAX, 0u32);
    let mut left: Vec<Vec<u64>>;
    // Every page sent again after the first round, for telling what
    // happened if the receiver finds one different.
    let mut ever: Vec<Vec<u64>> = Vec::new();
    let mut round = 1;
    loop {
        left = mem.changed(vm)?;
        let pending = count(&left);
        let would_stop_ms = pending * PAGE as u64 * 1000 / rate.get().max(1);
        {
            let mut progress = progress.lock().unwrap();
            progress.pending_pages = pending;
            progress.would_stop_ms = would_stop_ms;
        }
        match what_next(pending, would_stop_ms, round, &mut best, &mut stalled, options) {
            Next::Stop => break,
            Next::Again => {}
            Next::StopAnyway => {
                info!("moving: not getting smaller ({pending} pages left after {round} rounds); stopping for about {would_stop_ms} ms, as allowed");
                break;
            }
            Next::GiveUp => bail!(
                "the machine writes to memory faster than it can be sent: after {round} rounds {} MiB were still to go, which would stop it for about {:.1} s (allowed: {} ms). It was left running here",
                pending * PAGE as u64 >> 20,
                would_stop_ms as f64 / 1000.0,
                options.downtime_ms
            ),
        }
        if ever.is_empty() { ever = left.clone() } else { join(&mut ever, &left) }
        round_of(out, round, Some(&left))?;
        round += 1;
    }

    // What the guest has written to its disk goes to the disk itself now,
    // while it still runs: after the stop only the last of it is left.
    if let Some(disk) = &machine.disk {
        disk.sync()?;
    }

    // The stop. From here until the receiver is told to go, an error
    // means this machine goes on (see `send`).
    let stop = Instant::now();
    let mut steps: Vec<Value> = Vec::new();
    let mut since = stop;
    let mut step = |name: &str| {
        let now = Instant::now();
        steps.push(json!([name, now.duration_since(since).as_micros() as u64]));
        since = now;
    };
    *stopped = true;
    let mut state = machine.state()?;
    // Announced as one any monitor can take, and a driver has since taken
    // something new (the machine restarted while its memory was going):
    // the other side may not know how to serve it. Better here than hung there.
    ensure!(
        crate::virtio::net::level_needed() <= SENT_AS.load(std::sync::atomic::Ordering::Acquire),
        "the machine changed what it agreed with its network card while it was being sent; send it again"
    );
    // What was written to each disk since its last backup goes with the
    // machine: nothing more is written here unless the move fails, and
    // then this monitor still has it all.
    state["changed"] = crate::changed::carried();
    if options.apart {
        state["apart"] = json!({ "waitsForGoSecs": DECIDED_APART.as_secs() + 30 });
    }
    step("halt and state");
    join(&mut left, &mem.changed(vm)?);
    step("ask what changed");
    let last = round_of(out, round, Some(&left))?;
    step("last pages");
    if ever.is_empty() { ever = left.clone() } else { join(&mut ever, &left) }
    let mut sums_sent = Vec::new();
    if options.verify {
        sums_sent = sums(mem);
        out.write_all(&[SUMS])?;
        put(out, sums_sent.len() as u64)?;
        for sum in &sums_sent {
            put(out, *sum)?;
        }
        step("sums");
    }
    // The receiver opens the disk when the state arrives: everything
    // written is on it by then, and this monitor no longer holds it.
    if let Some(disk) = &machine.disk {
        disk.let_go()?;
    }
    step("disk");
    let state = serde_json::to_vec(&state)?;
    out.write_all(&[STATE])?;
    put(out, state.len() as u64)?;
    out.write_all(&state)?;
    out.flush().context("sending to the receiver")?;
    step("send state");
    {
        let mut progress = progress.lock().unwrap();
        progress.phase = "stopped";
        progress.pending_pages = 0;
    }
    info!("moving: stopped; the last round took {} pages and the state {} bytes", last.pages, state.len());

    let mut ready = [0u8; 1];
    back.read_exact(&mut ready).context("the receiver went away without saying whether it could take the machine")?;
    let said = String::from_utf8_lossy(&take_text(back, 1 << 16)?).into_owned();
    if ready[0] != 1 {
        // Still stopped: what this side has is what it summed, unless
        // something is writing that should not be.
        let said = told_apart(mem, &said, &sums_sent, &left, &ever);
        warn!("moving: refused: {said}");
        bail!("the receiver could not take the machine: {said}");
    }
    step("wait for the receiver");
    // One that says where its copying went says it beside its steps.
    let said: Value = serde_json::from_str(&said).unwrap_or(Value::Null);
    let (receiver, arriving) = if said.is_object() { (said["steps"].clone(), said["copy"].clone()) } else { (said, Value::Null) };
    progress.lock().unwrap().phase = "ready";

    if options.hold {
        let within = if options.apart { DECIDED_APART } else { DECIDED_WITHIN };
        match decided.recv_timeout(within) {
            Ok(true) => {}
            Ok(false) => bail!("given up as asked, with the receiver ready"),
            Err(_) => bail!("nobody said whether to go ahead within {} s of the receiver being ready", within.as_secs()),
        }
    }
    step("wait to be told to go");
    out.write_all(&[GO])?;
    out.flush().context("telling the receiver to run")?;
    step("say go");
    // How long it was stopped, if this is where it started to run again.
    let stopped_for = stop.elapsed();
    // Was it heard? Until that is known the machine is nobody's to run.
    wire.set_read_timeout(Some(HEARD_WITHIN))?;
    let mut heard = [0u8; 1];
    let unheard = back.read_exact(&mut heard).is_err();
    if unheard && options.apart {
        // Its disks are not these: nothing here can tell. Stopped until told.
        progress.lock().unwrap().phase = "unsure";
        warn!("moving: told the receiver to run and heard nothing back; its disks are its own, so the machine waits stopped until whoever runs the move says where it is");
        match decided.recv() {
            Ok(true) => info!("moving: told that the receiver runs the machine"),
            Ok(false) => bail!("the receiver did not run the machine (so said whoever runs the move, after the word to run went unanswered)"),
            Err(_) => bail!("nobody is left to say where the machine is, after the word to run went unanswered"),
        }
    } else if unheard {
        progress.lock().unwrap().phase = "handing";
        warn!("moving: told the receiver to run and heard nothing back; asking the disk who has the machine");
        match &machine.disk {
            Some(disk) => {
                let until = Instant::now() + DISK_TELLS_WITHIN;
                loop {
                    if disk.take().is_ok() {
                        bail!("the receiver ended without running the machine (the word to run did not reach it)");
                    }
                    if Instant::now() >= until {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                warn!("moving: the receiver holds the disk after {} s: it is running the machine", DISK_TELLS_WITHIN.as_secs());
            }
            // Without a disk there is nothing to ask. The word was sent.
            None => warn!("moving: no disk to tell by; taking the machine to be running on the receiver"),
        }
    }
    step("hear that it runs");
    // From here the machine is the receiver's, whatever happens next.
    *stopped = false;
    {
        let mut progress = progress.lock().unwrap();
        progress.stopped_ms = stopped_for.as_millis() as u64;
        progress.timeline = json!({ "lastPages": last.pages, "stateBytes": state.len(), "sender": steps, "receiver": receiver, "copy": { "sending": copy, "arriving": arriving } });
        progress.phase = "done";
    }
    let _ = mem.follow(vm, false);
    // The machine runs elsewhere already. This monitor stays a moment
    // longer, for whoever asked to be able to read how it went.
    std::thread::sleep(Duration::from_millis(500));
    machine.platform.notify(VmEvent::PowerOff);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fill(mem: &GuestMemory, addr: u64, with: u8, pages: usize) {
        mem.write_slice(&vec![with; pages * PAGE], addr).unwrap();
    }

    /// Everything `sender` sends, taken by `receiver` up to the last message.
    fn carry(wire: &[u8], receiver: &GuestMemory) {
        let mut input = wire;
        let mut buf = Vec::new();
        while !input.is_empty() {
            assert!(matches!(take_message(&mut input, receiver, &mut buf).unwrap(), Told::More));
        }
    }

    /// The guest goes on writing while its memory is copied. A page it
    /// writes is sent again, so what was sent of it the first time does
    /// not matter. A page it does NOT write is never sent again, so it
    /// must arrive exactly as it is, whatever its neighbours are doing.
    /// Packing looks back at what it has already packed: packed straight
    /// out of live memory, a page that stayed still was put together
    /// from a neighbour that was changing, and arrived wrong for good.
    #[test]
    fn a_page_the_guest_leaves_alone_arrives_whole_while_its_neighbour_changes() {
        let (a, b) = (Arc::new(GuestMemory::alloc(8, false).unwrap()), GuestMemory::alloc(8, false).unwrap());
        // Two pages side by side with the same content, which nothing
        // makes smaller except "the second is the first again".
        let (busy, still) = (0x10_0000u64, 0x10_0000u64 + PAGE as u64);
        let content: Vec<u8> = (0..PAGE as u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
        a.write_slice(&content, busy).unwrap();
        a.write_slice(&content, still).unwrap();
        let (index, page) = a.regions().enumerate().find_map(|(i, (start, bytes))| (busy >= start && busy < start + bytes.len() as u64).then(|| (i, ((busy - start) as usize) / PAGE))).unwrap();
        let mut which: Vec<Vec<u64>> = a.regions().map(|(_, bytes)| vec![0u64; bytes.len().div_ceil(PAGE).div_ceil(64)]).collect();
        which[index][page / 64] |= 0b11 << (page % 64);

        // The guest, writing the first page over and over.
        let going = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let guest = {
            let (a, going, content) = (Arc::clone(&a), Arc::clone(&going), content.clone());
            std::thread::spawn(move || {
                let other: Vec<u8> = content.iter().map(|b| !b).collect();
                let mut at = 0usize;
                while going.load(Ordering::Relaxed) {
                    a.write_slice(&other[at..at + 64], busy + at as u64).unwrap();
                    a.write_slice(&content[at..at + 64], busy + at as u64).unwrap();
                    at = (at + 64) % PAGE;
                }
            })
        };
        let mut wrong = 0;
        for _ in 0..3000 {
            let mut wire = Vec::new();
            send_pages(&mut wire, &a, Some(&which), false, true, &AtomicU64::new(0)).unwrap();
            carry(&wire, &b);
            if b.read_slice(still, PAGE).unwrap() != content {
                wrong += 1;
            }
        }
        going.store(false, Ordering::Relaxed);
        guest.join().unwrap();
        assert_eq!(wrong, 0, "the page nobody wrote arrived different {wrong} times of 3000");
    }

    #[test]
    fn a_page_that_arrived_different_is_told_apart() {
        let (a, b) = (GuestMemory::alloc(8, false).unwrap(), GuestMemory::alloc(8, false).unwrap());
        fill(&a, 0x10_0000, 5, 4);
        let mut wire = Vec::new();
        send_pages(&mut wire, &a, None, true, false, &AtomicU64::new(0)).unwrap();
        carry(&wire, &b);
        let sums_sent = sums(&a);
        // One page is written on the receiver's side, as nothing should.
        b.write_slice(&[0xEE; 3], 0x10_2000 + 0x40).unwrap();
        let wrong = differing(&b, &sums_sent, &sums(&b));
        assert_eq!(wrong, [0x10_2000]);
        let refusal = format!("1 pages arrived different from what the sender has, the first at 0x102000{}", what_arrived(&b, &wrong));

        let none: Vec<Vec<u64>> = a.regions().map(|(_, bytes)| vec![0u64; bytes.len().div_ceil(PAGE).div_ceil(64)]).collect();
        let told = told_apart(&a, &refusal, &sums_sent, &none, &none);
        assert!(told.starts_with("1 pages arrived different") && !told.contains("#arrived"), "{told}");
        assert!(told.contains("0x102000: 3 bytes differ, from +0x40 to +0x42"), "{told}");
        assert!(told.contains("There: eeeeee"), "{told}");
        assert!(told.contains("Changed here after its sum was taken: no. Sent in the last round: NO. Sent again after the first round: NO."), "{told}");

        // The same page, written on the sender's side after its sum, and
        // marked as sent in the last round.
        a.write_slice(&[0x11], 0x10_2000).unwrap();
        let mut last = none.clone();
        let (index, page) = a.regions().enumerate().find_map(|(i, (start, bytes))| (0x10_2000 >= start && 0x10_2000 < start + bytes.len() as u64).then(|| (i, ((0x10_2000 - start) as usize) / PAGE))).unwrap();
        last[index][page / 64] |= 1 << (page % 64);
        let told = told_apart(&a, &refusal, &sums_sent, &last, &last);
        assert!(told.contains("Changed here after its sum was taken: YES. Sent in the last round: yes."), "{told}");
        // A refusal about something else is passed on as it is.
        assert_eq!(told_apart(&a, "no room", &sums_sent, &none, &none), "no room");
    }

    #[test]
    fn memory_goes_across_whole_and_then_only_what_changed() {
        let (a, b) = (GuestMemory::alloc(8, false).unwrap(), GuestMemory::alloc(8, false).unwrap());
        fill(&a, 0x2000, 7, 3);
        fill(&a, 0x10_0000 + 40 * PAGE as u64, 9, 300); // longer than one run
        a.write_slice(&[1], 0x7f_f000).unwrap(); // the last page

        // The first time: everything that is not zeros.
        let mut wire = Vec::new();
        let sent = send_pages(&mut wire, &a, None, true, false, &AtomicU64::new(0)).unwrap();
        assert_eq!(sent.pages, 3 + 300 + 1);
        carry(&wire, &b);
        assert_eq!(sums(&a), sums(&b));

        // Then one page changes, one becomes zeros, and only those go.
        fill(&a, 0x3000, 8, 1);
        a.zero_range(0x10_0000 + 41 * PAGE as u64, PAGE).unwrap();
        let mut which: Vec<Vec<u64>> = a.regions().map(|(_, bytes)| vec![0u64; bytes.len().div_ceil(PAGE).div_ceil(64)]).collect();
        which[0][0] |= 1 << 3;
        which[1][0] |= 1 << 41;
        let mut wire = Vec::new();
        let sent = send_pages(&mut wire, &a, Some(&which), false, false, &AtomicU64::new(0)).unwrap();
        assert_eq!((sent.pages, sent.bytes), (2, PAGE as u64));
        assert_ne!(sums(&a), sums(&b));
        carry(&wire, &b);
        assert_eq!(sums(&a), sums(&b));
    }

    #[test]
    fn a_machine_that_keeps_writing_is_left_where_it_is_unless_told_to_finish() {
        let strict = Options { downtime_ms: 300, aim_ms: 300, ..Default::default() };
        let (mut best, mut stalled) = (u64::MAX, 0);
        // Getting smaller: go on. Small enough: stop.
        assert_eq!(what_next(50_000, 2_000, 1, &mut best, &mut stalled, &strict), Next::Again);
        assert_eq!(what_next(20_000, 800, 2, &mut best, &mut stalled, &strict), Next::Again);
        assert_eq!(what_next(5_000, 200, 3, &mut best, &mut stalled, &strict), Next::Stop);

        // The same amount left round after round: given up after four,
        // and one clearly better round in between starts the count again.
        let (mut best, mut stalled) = (u64::MAX, 0);
        assert_eq!(what_next(50_000, 2_000, 1, &mut best, &mut stalled, &strict), Next::Again);
        for round in 2..=4 {
            assert_eq!(what_next(49_000, 2_000, round, &mut best, &mut stalled, &strict), Next::Again, "round {round}");
        }
        assert_eq!(what_next(30_000, 1_200, 5, &mut best, &mut stalled, &strict), Next::Again);
        for round in 6..=8 {
            assert_eq!(what_next(30_000, 1_200, round, &mut best, &mut stalled, &strict), Next::Again, "round {round}");
        }
        assert_eq!(what_next(30_000, 1_200, 9, &mut best, &mut stalled, &strict), Next::GiveUp);

        // Told to finish whatever it takes, it stops there instead.
        let lenient = Options { downtime_ms: 300, aim_ms: 300, allow_stop: true, ..Default::default() };
        let (mut best, mut stalled) = (30_000, STALLED_AFTER - 1);
        assert_eq!(what_next(30_000, 1_200, 9, &mut best, &mut stalled, &lenient), Next::StopAnyway);

        // Aiming lower than what is allowed: rounds go on past the limit
        // while they help, and when they stop helping what is within the
        // limit is taken, though the aim was not reached.
        let keen = Options { downtime_ms: 300, aim_ms: 20, ..Default::default() };
        let (mut best, mut stalled) = (u64::MAX, 0);
        assert_eq!(what_next(5_000, 200, 1, &mut best, &mut stalled, &keen), Next::Again);
        assert_eq!(what_next(400, 15, 2, &mut best, &mut stalled, &keen), Next::Stop);
        let (mut best, mut stalled) = (u64::MAX, 0);
        assert_eq!(what_next(5_000, 200, 1, &mut best, &mut stalled, &keen), Next::Again);
        for round in 2..=4 {
            assert_eq!(what_next(5_000, 200, round, &mut best, &mut stalled, &keen), Next::Again);
        }
        assert_eq!(what_next(5_000, 200, 5, &mut best, &mut stalled, &keen), Next::Stop);

        // And a machine that improves a little for ever is not followed for ever.
        let (mut best, mut stalled) = (u64::MAX, 0);
        assert_eq!(what_next(1_000, 2_000, ROUNDS_MAX + 1, &mut best, &mut stalled, &strict), Next::GiveUp);
    }

    #[test]
    fn a_page_that_did_not_make_it_is_found_and_named() {
        let (a, b) = (GuestMemory::alloc(8, false).unwrap(), GuestMemory::alloc(8, false).unwrap());
        fill(&a, 0x10_0000, 3, 4);
        fill(&b, 0x10_0000, 3, 4);
        assert!(differing(&a, &sums(&a), &sums(&b)).is_empty());
        // One byte, in the middle of a page.
        b.write_slice(&[4], 0x10_2123).unwrap();
        assert_eq!(differing(&a, &sums(&a), &sums(&b)), vec![0x10_2000]);
    }

    #[test]
    fn what_is_not_a_run_of_whole_pages_is_refused() {
        let mem = GuestMemory::alloc(8, false).unwrap();
        let mut buf = Vec::new();
        for (addr, len) in [(0x1001u64, PAGE as u64), (0x1000, 100), (0x1000, (RUN_MAX as u64 + 1) * PAGE as u64), (0x7f_f000, 2 * PAGE as u64), (0xd000_0000, PAGE as u64)] {
            let mut wire = vec![ZEROS];
            wire.extend(addr.to_le_bytes());
            wire.extend(len.to_le_bytes());
            assert!(take_message(&mut &wire[..], &mem, &mut buf).is_err(), "{addr:#x} {len}");
        }
        assert!(take_message(&mut &[99u8][..], &mem, &mut buf).is_err());
    }

    #[test]
    fn a_receiver_told_to_run_says_it_heard_and_one_told_nothing_does_not_run() {
        let arrival = |stream: UnixStream| Arrival {
            state: Value::Null,
            wire: Wire::Unix(stream.try_clone().unwrap()),
            out: Box::new(stream.try_clone().unwrap()),
            back: Box::new(stream),
            arrived: Instant::now(),
            marks: Vec::new(),
        };
        // Told to go: it answers ready, then that it heard.
        let (mine, mut theirs) = UnixStream::pair().unwrap();
        let waiting = std::thread::spawn(move || arrival(mine).ready());
        let mut ready = [0u8; 1];
        theirs.read_exact(&mut ready).unwrap();
        take_text(&mut theirs, 1 << 16).unwrap();
        theirs.write_all(&[GO]).unwrap();
        let mut heard = [0u8; 1];
        theirs.read_exact(&mut heard).unwrap();
        assert_eq!((ready[0], heard[0]), (1, 1));
        assert!(waiting.join().unwrap().is_ok());

        // The sender goes away without a word: it must not run.
        let (mine, theirs) = UnixStream::pair().unwrap();
        let waiting = std::thread::spawn(move || arrival(mine).ready());
        drop(theirs);
        assert!(waiting.join().unwrap().is_err());

        // Told the sender keeps it: nor then.
        let (mine, mut theirs) = UnixStream::pair().unwrap();
        let waiting = std::thread::spawn(move || arrival(mine).ready());
        theirs.write_all(&[ABORT]).unwrap();
        put(&mut theirs, 2).unwrap();
        theirs.write_all(b"no").unwrap();
        assert!(waiting.join().unwrap().unwrap_err().to_string().contains("kept the machine"));
    }

    #[test]
    fn a_receiver_with_disks_of_its_own_waits_for_its_go_as_long_as_the_sender_says() {
        let (mine, mut theirs) = UnixStream::pair().unwrap();
        let waiting = std::thread::spawn(move || {
            let began = Instant::now();
            let ended = Arrival {
                state: json!({ "apart": { "waitsForGoSecs": 1 } }),
                wire: Wire::Unix(mine.try_clone().unwrap()),
                out: Box::new(mine.try_clone().unwrap()),
                back: Box::new(mine),
                arrived: Instant::now(),
                marks: Vec::new(),
            }
            .ready();
            (ended, began.elapsed())
        });
        let mut ready = [0u8; 1];
        theirs.read_exact(&mut ready).unwrap();
        // The sender is there and says nothing: after the second it said, not the ten of a shared disk.
        let (ended, took) = waiting.join().unwrap();
        assert!(ended.is_err());
        assert!(took >= Duration::from_millis(900) && took < Duration::from_secs(5), "{took:?}");
        drop(theirs);
    }

    #[test]
    fn pages_that_pack_go_packed_and_arrive_the_same_and_those_that_do_not_go_as_they_are() {
        let (a, b) = (GuestMemory::alloc(8, false).unwrap(), GuestMemory::alloc(8, false).unwrap());
        // Text-like pages, which pack, and noise, which does not.
        let text: Vec<u8> = (0..200 * PAGE).map(|i| b"the quick brown fox "[i % 20]).collect();
        a.write_slice(&text, 0x10_0000).unwrap();
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let noise: Vec<u8> = (0..64 * PAGE)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed as u8
            })
            .collect();
        a.write_slice(&noise, 0x40_0000).unwrap();

        let mut wire = Vec::new();
        let sent = send_pages(&mut wire, &a, None, true, true, &AtomicU64::new(0)).unwrap();
        assert_eq!(sent.pages, 264);
        assert!(sent.wire < sent.bytes / 2, "{} of {}", sent.wire, sent.bytes);
        // The noise went whole: it is all there, unpacked.
        assert!(wire.windows(noise.len()).any(|w| w == &noise[..]));
        assert!(wire.contains(&PACKED) && (wire.len() as u64) < sent.bytes / 2);
        carry(&wire, &b);
        assert_eq!(sums(&a), sums(&b));

        // What says it is packed and is not, or unpacks to another size, is refused.
        let mut buf = Vec::new();
        for (len, packed) in [(PAGE as u64, vec![0xffu8; 40]), (2 * PAGE as u64, lz4_flex::block::compress(&vec![5u8; PAGE]))] {
            let mut wire = vec![PACKED];
            wire.extend(0x1000u64.to_le_bytes());
            wire.extend(len.to_le_bytes());
            wire.extend((packed.len() as u64).to_le_bytes());
            wire.extend(&packed);
            assert!(take_message(&mut &wire[..], &b, &mut buf).is_err());
        }
    }

    #[test]
    fn straight_across_only_one_with_the_key_of_the_move_is_listened_to() {
        let (key, other) = ([3u8; 32], [4u8; 32]);
        let path = std::env::temp_dir().join(format!("caiman-direct-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let local = UnixListener::bind(&path).unwrap();
        let across = TcpListener::bind("127.0.0.1:0").unwrap();
        let target = format!("tcp:{}", across.local_addr().unwrap());
        let waiting = std::thread::spawn(move || {
            let (wire, mut out, mut back) = whoever_comes(&local, Some((across, &key))).unwrap();
            let mut said = [0u8; 5];
            back.read_exact(&mut said).unwrap();
            out.write_all(b"heard").unwrap();
            out.flush().unwrap();
            (wire.is_direct(), said)
        });
        // One that has no key, one with another key, one that says nothing sealed.
        assert!(reach(&target, None).is_err());
        assert!(reach(&target, Some(&other)).is_err());
        TcpStream::connect(&target[4..]).unwrap().write_all(&[0u8; 64]).unwrap();
        // And the one that has it.
        let (_wire, mut out, mut back) = reach(&target, Some(&key)).unwrap();
        out.write_all(b"pages").unwrap();
        out.flush().unwrap();
        let mut answer = [0u8; 5];
        back.read_exact(&mut answer).unwrap();
        assert_eq!(&answer, b"heard");
        assert_eq!(waiting.join().unwrap(), (true, *b"pages"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_machine_of_another_shape_is_not_taken() {
        let mem = GuestMemory::alloc(8, false).unwrap();
        let greeting = serde_json::to_vec(&json!({ "cpus": 4, "mem_mib": 8 })).unwrap();
        let mut wire = MAGIC.to_vec();
        wire.extend(FORMAT.to_le_bytes());
        wire.extend((greeting.len() as u64).to_le_bytes());
        wire.extend(&greeting);
        let refused = take_machine(&mut &wire[..], &mem, 2, 8).map(|_| ()).unwrap_err().to_string();
        assert!(refused.contains("4 vCPUs"), "{refused}");
    }
}
