//! A disk's requests handed to the node all at once.
//!
//! The guest may have many requests waiting. Taken one at a time, each
//! waits for the one before it and the disk under the node never sees
//! more than one. Here every request that is waiting is given to the
//! kernel through an `io_uring` of the disk's own, and each is answered
//! when it finishes, in whatever order that is.
//!
//! Two things keep their order:
//! - A flush is a wall. One that arrives while others are in flight is
//!   held, nothing more is taken, and it goes to the disk when those have
//!   finished: what it promises is that everything before it is on the
//!   disk.
//! - Nothing is taken while the machine is being saved or moved. That is
//!   the caller's to see to, with [`AtOnce::busy`].

use std::os::fd::AsRawFd;
use std::sync::Arc;

use io_uring::{opcode, types, IoUring};
use tracing::warn;
use vmm_sys_util::eventfd::EventFd;

use super::blk::{answer, process_request, Answer, SECTOR_SIZE, S_IOERR, S_OK, T_FLUSH, T_IN, T_OUT};
use super::queue::{Descriptor, VIRTQ_DESC_F_WRITE};
use crate::disk::{Aligned, Backing, MOST_AT_ONCE};
use crate::kvm::memory::GuestMemory;

/// How many requests of one disk are with the kernel at a time. The
/// queue holds more; the rest wait their turn in it.
pub const MOST_FLYING: usize = 64;
/// The token of the wait for the guest's kick, which is no request.
const KICK: u64 = u64::MAX;

enum What {
    Read,
    Write,
    Flush,
}

/// A request that is with the kernel.
struct Flight {
    head: u16,
    chain: Vec<Descriptor>,
    what: What,
    /// The request's data, in memory the kernel reads or fills. It must
    /// stay where it is until the kernel is done with it.
    buf: Aligned,
    offset: u64,
    /// How much of it the kernel has done so far.
    done: usize,
}

pub struct AtOnce {
    ring: IoUring,
    disk: Arc<Backing>,
    serial: String,
    flying: Vec<Option<Flight>>,
    free: Vec<usize>,
    in_flight: usize,
    /// A flush waiting for what is in flight to finish.
    held: Option<(u16, Vec<Descriptor>)>,
    kick_asked: bool,
}

impl AtOnce {
    /// Fails where the node gives no ring: a kernel too old, or one told
    /// to give none. The disk is then served one request at a time.
    pub fn new(disk: Arc<Backing>, serial: String) -> std::io::Result<Self> {
        Ok(Self {
            // Room for every flight, the wait for the kick, and a request
            // the kernel did in part and is asked to go on with.
            ring: IoUring::new(2 * MOST_FLYING as u32)?,
            disk,
            serial,
            flying: (0..MOST_FLYING).map(|_| None).collect(),
            free: (0..MOST_FLYING).rev().collect(),
            in_flight: 0,
            held: None,
            kick_asked: false,
        })
    }

    /// Whether one more request can be taken now.
    pub fn room(&self) -> bool {
        self.held.is_none() && self.in_flight < MOST_FLYING
    }

    /// Whether any request was taken and is not answered yet.
    pub fn busy(&self) -> bool {
        self.in_flight > 0 || self.held.is_some()
    }

    /// Take one request. `Some` when it could be answered on the spot;
    /// `None` when it is with the kernel, or held, and [`wait`] will give
    /// its answer.
    ///
    /// [`wait`]: AtOnce::wait
    pub fn take(&mut self, mem: &GuestMemory, head: u16, chain: Vec<Descriptor>) -> Option<Answer> {
        let now = |mem: &GuestMemory, disk: &Backing, serial: &str, chain: &[Descriptor]| {
            let (status, written) = process_request(mem, disk, chain, serial);
            Some(answer(mem, head, chain, status, written))
        };
        if chain.len() < 2 {
            return now(mem, &self.disk, &self.serial, &chain);
        }
        let Ok(hdr) = mem.read_slice(chain[0].addr, 16) else { return now(mem, &self.disk, &self.serial, &chain) };
        let kind = u32::from_le_bytes(hdr[0..4].try_into().unwrap());
        let sector = u64::from_le_bytes(hdr[8..16].try_into().unwrap());
        let data = &chain[1..chain.len() - 1];
        let total: u64 = data.iter().map(|d| d.len as u64).sum();
        let offset = sector.wrapping_mul(SECTOR_SIZE);
        let fits = total > 0
            && total <= MOST_AT_ONCE
            && sector.checked_mul(SECTOR_SIZE).and_then(|o| o.checked_add(total)).is_some_and(|end| end <= self.disk.bytes)
            // A disk read past the node's cache takes whole blocks. The
            // rare request that is not goes the slow way, which copies.
            && self.disk.whole_blocks_at(total as usize, offset);

        match kind {
            T_IN if fits && data.iter().all(|d| d.flags & VIRTQ_DESC_F_WRITE != 0) => {
                let buf = Aligned::new(total as usize);
                self.fly(Flight { head, chain, what: What::Read, buf, offset, done: 0 });
                None
            }
            T_OUT if fits && !self.disk.read_only && data.iter().all(|d| d.flags & VIRTQ_DESC_F_WRITE == 0) => {
                let mut buf = Aligned::new(total as usize);
                let mut at = 0usize;
                for d in data {
                    if mem.read_into(d.addr, &mut buf[at..at + d.len as usize]).is_err() {
                        return Some(answer(mem, head, &chain, S_IOERR, 0));
                    }
                    at += d.len as usize;
                }
                // Noted before it is handed over, as every write is.
                if !self.disk.note_write(offset, total) {
                    return Some(answer(mem, head, &chain, S_IOERR, 0));
                }
                self.fly(Flight { head, chain, what: What::Write, buf, offset, done: 0 });
                None
            }
            T_FLUSH if self.in_flight > 0 => {
                self.held = Some((head, chain));
                None
            }
            T_FLUSH => {
                self.fly(Flight { head, chain, what: What::Flush, buf: Aligned::new(0), offset: 0, done: 0 });
                None
            }
            // Everything else is answered here: what is refused, what
            // asks nothing of the disk, and what does not fit a block.
            _ => now(mem, &self.disk, &self.serial, &chain),
        }
    }

    fn fly(&mut self, flight: Flight) {
        let at = self.free.pop().expect("room was asked about first");
        self.flying[at] = Some(flight);
        self.in_flight += 1;
        self.ask(at);
    }

    /// Hand to the kernel what is left to do of the flight at `at`.
    fn ask(&mut self, at: usize) {
        let flight = self.flying[at].as_mut().expect("a flight that is there");
        let fd = types::Fd(self.disk.raw_fd());
        let left = (flight.buf.len() - flight.done) as u32;
        let from = unsafe { flight.buf.as_mut_ptr().add(flight.done) };
        let offset = flight.offset + flight.done as u64;
        let entry = match flight.what {
            What::Read => opcode::Read::new(fd, from, left).offset(offset).build(),
            What::Write => opcode::Write::new(fd, from, left).offset(offset).build(),
            What::Flush => opcode::Fsync::new(fd).flags(types::FsyncFlags::DATASYNC).build(),
        }
        .user_data(at as u64);
        self.push(entry);
    }

    fn push(&mut self, entry: io_uring::squeue::Entry) {
        // Safe: what the entry points at is a flight's memory, which is
        // kept until the kernel says it is done, or the kick's own fd.
        if unsafe { self.ring.submission().push(&entry) }.is_err() {
            // Full: hand over what is there and there is room again.
            let _ = self.ring.submit();
            let _ = unsafe { self.ring.submission().push(&entry) };
        }
    }

    /// Sleep until a request finishes or the guest kicks, and give the
    /// answers of those that finished. With nothing in flight this is the
    /// disk at rest, waiting for the guest.
    pub fn wait(&mut self, mem: &GuestMemory, kick: &EventFd) -> std::io::Result<Vec<Answer>> {
        if !self.kick_asked {
            let entry = opcode::PollAdd::new(types::Fd(kick.as_raw_fd()), libc::POLLIN as u32).build().user_data(KICK);
            self.push(entry);
            self.kick_asked = true;
        }
        loop {
            match self.ring.submit_and_wait(1) {
                Ok(_) => break,
                Err(e) if e.raw_os_error() == Some(libc::EINTR) => continue,
                Err(e) => return Err(e),
            }
        }
        let finished: Vec<(u64, i32)> = self.ring.completion().map(|c| (c.user_data(), c.result())).collect();
        let mut answers = Vec::new();
        for (token, result) in finished {
            if token == KICK {
                self.kick_asked = false;
                let _ = kick.read();
                continue;
            }
            if let Some(done) = self.finished(mem, token as usize, result) {
                answers.push(done);
            }
        }
        if self.in_flight == 0 {
            if let Some((head, chain)) = self.held.take() {
                self.fly(Flight { head, chain, what: What::Flush, buf: Aligned::new(0), offset: 0, done: 0 });
            }
        }
        Ok(answers)
    }

    /// The kernel is done with the flight at `at`, or with part of it.
    fn finished(&mut self, mem: &GuestMemory, at: usize, result: i32) -> Option<Answer> {
        let flight = self.flying[at].as_mut()?;
        let (status, written) = match flight.what {
            _ if result < 0 => {
                warn!("blk: {} at {:#x} failed: {}", self.disk.path(), flight.offset, std::io::Error::from_raw_os_error(-result));
                (S_IOERR, 0)
            }
            What::Flush => (S_OK, 0),
            What::Read | What::Write => {
                flight.done += result as usize;
                if result == 0 {
                    warn!("blk: {} at {:#x}: the disk gave nothing of what was asked", self.disk.path(), flight.offset);
                    (S_IOERR, 0)
                } else if flight.done < flight.buf.len() {
                    // Done in part, which a disk may: ask for the rest.
                    self.ask(at);
                    return None;
                } else if matches!(flight.what, What::Read) {
                    let (mut from, mut written, mut status) = (0usize, 0u32, S_OK);
                    for d in &flight.chain[1..flight.chain.len() - 1] {
                        if mem.write_slice(&flight.buf[from..from + d.len as usize], d.addr).is_err() {
                            status = S_IOERR;
                            break;
                        }
                        from += d.len as usize;
                        written += d.len;
                    }
                    (status, written)
                } else {
                    (S_OK, 0)
                }
            }
        };
        let flight = self.flying[at].take()?;
        self.free.push(at);
        self.in_flight -= 1;
        Some(answer(mem, flight.head, &flight.chain, status, written))
    }
}

impl Drop for AtOnce {
    fn drop(&mut self) {
        // The kernel may still be writing into the memory of a flight
        // that never finished. That memory is not given back.
        for flight in self.flying.drain(..).flatten() {
            std::mem::forget(flight);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disk::Spec;
    use std::os::unix::fs::FileExt;

    const BLOCK: u32 = 4096;

    /// A disk of `blocks` blocks of 4096 bytes on a real file system, and
    /// the same file to look at behind its back.
    fn disk(name: &str, blocks: u64, options: &str) -> (Arc<Backing>, std::fs::File, std::path::PathBuf) {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/disk-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("at-once-{name}-{}", std::process::id()));
        let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
        file.set_len(blocks * BLOCK as u64).unwrap();
        let spec: Spec = format!("{}{options}", path.display()).parse().unwrap();
        (Arc::new(Backing::open(&spec).unwrap()), file, path)
    }

    /// Request number `n` laid out in guest memory: its header, one data
    /// buffer of `len` bytes and its status byte, each in a place of its own.
    fn request(mem: &GuestMemory, n: u64, kind: u32, sector: u64, len: u32) -> Vec<Descriptor> {
        let (hdr, data, status) = (0x1000 + n * 0x20, 0x10_0000 + n * 0x2000, 0x8000 + n);
        let mut h = [0u8; 16];
        h[0..4].copy_from_slice(&kind.to_le_bytes());
        h[8..16].copy_from_slice(&sector.to_le_bytes());
        mem.write_slice(&h, hdr).unwrap();
        mem.write_slice(&[0xFF], status).unwrap();
        let mut chain = vec![Descriptor { addr: hdr, len: 16, flags: 0, next: 0 }];
        if len > 0 {
            chain.push(Descriptor { addr: data, len, flags: if kind == T_IN { VIRTQ_DESC_F_WRITE } else { 0 }, next: 0 });
        }
        chain.push(Descriptor { addr: status, len: 1, flags: VIRTQ_DESC_F_WRITE, next: 0 });
        chain
    }
    fn data_of(n: u64) -> u64 { 0x10_0000 + n * 0x2000 }
    fn status_of(mem: &GuestMemory, n: u64) -> u8 { mem.read_slice(0x8000 + n, 1).unwrap()[0] }

    /// Wait until `count` answers have come, and give their heads in the
    /// order they came.
    fn until(engine: &mut AtOnce, mem: &GuestMemory, kick: &EventFd, count: usize) -> Vec<u16> {
        let mut heads = Vec::new();
        while heads.len() < count {
            heads.extend(engine.wait(mem, kick).unwrap().into_iter().map(|a| a.head));
        }
        heads
    }

    #[test]
    fn a_write_handed_to_the_kernel_is_noted_for_the_next_backup_and_none_passes_a_seal() {
        let mem = GuestMemory::alloc(16, false).unwrap();
        // 16 MiB: four pieces of a backup.
        let (disk, file, path) = disk("noted", 4096, "");
        let kick = EventFd::new(0).unwrap();
        let changed = Arc::clone(disk.changed().expect("a file the machine may write has its maps"));
        changed.cut("s").unwrap();
        changed.keep("s", "bk-1").unwrap();
        let mut engine = AtOnce::new(disk, "s".into()).unwrap();

        mem.write_slice(&[7u8; BLOCK as usize], data_of(0)).unwrap();
        // The second block of the disk, and one in its third piece.
        assert!(engine.take(&mem, 0, request(&mem, 0, T_OUT, 8, BLOCK)).is_none());
        assert!(engine.take(&mem, 1, request(&mem, 0, T_OUT, 2 * 4096 * 2 + 8, BLOCK)).is_none());
        let said = changed.status();
        assert_eq!(said["maps"][0]["changed"], 2, "noted before the kernel is done with them");
        until(&mut engine, &mem, &kick, 2);
        // A read notes nothing.
        assert!(engine.take(&mem, 2, request(&mem, 1, T_IN, 3 * 4096 * 2, BLOCK)).is_none());
        until(&mut engine, &mem, &kick, 1);
        let cut = changed.cut("s").unwrap().since.unwrap().1;
        assert_eq!(cut[0], 0b101);

        changed.seal();
        let refused = engine.take(&mem, 3, request(&mem, 3, T_OUT, 16, BLOCK)).expect("answered on the spot");
        assert_eq!(refused.head, 3);
        assert_eq!(status_of(&mem, 3), S_IOERR);
        let mut on_disk = [0u8; BLOCK as usize];
        file.read_exact_at(&mut on_disk, 2 * BLOCK as u64).unwrap();
        assert_eq!(on_disk, [0u8; BLOCK as usize], "and nothing of it reached the disk");
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn many_requests_are_with_the_kernel_at_once_and_each_gets_its_own_answer() {
        let mem = GuestMemory::alloc(16, false).unwrap();
        let (disk, file, path) = disk("many", 64, "");
        let kick = EventFd::new(0).unwrap();
        let mut engine = AtOnce::new(disk, "s".into()).unwrap();

        // Forty writes, each of its own pattern to its own block.
        for n in 0..40u64 {
            mem.write_slice(&vec![n as u8 + 1; BLOCK as usize], data_of(n)).unwrap();
            assert!(engine.take(&mem, n as u16, request(&mem, n, T_OUT, n * 8, BLOCK)).is_none(), "a write is not answered on the spot");
        }
        assert_eq!(engine.in_flight, 40, "all of them are with the kernel, none waited for another");
        let mut heads = until(&mut engine, &mem, &kick, 40);
        heads.sort();
        assert_eq!(heads, (0..40).collect::<Vec<u16>>());
        assert!(!engine.busy());
        for n in 0..40u64 {
            assert_eq!(status_of(&mem, n), S_OK);
            let mut on_disk = vec![0u8; BLOCK as usize];
            file.read_exact_at(&mut on_disk, n * BLOCK as u64).unwrap();
            assert!(on_disk.iter().all(|b| *b == n as u8 + 1), "block {n}");
        }

        // Read back, each into the place of another request.
        for n in 0..40u64 {
            mem.write_slice(&vec![0u8; BLOCK as usize], data_of(n)).unwrap();
            assert!(engine.take(&mem, n as u16, request(&mem, n, T_IN, (39 - n) * 8, BLOCK)).is_none());
        }
        until(&mut engine, &mem, &kick, 40);
        for n in 0..40u64 {
            assert_eq!(status_of(&mem, n), S_OK);
            assert!(mem.read_slice(data_of(n), BLOCK as usize).unwrap().iter().all(|b| *b == (39 - n) as u8 + 1), "request {n}");
        }
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_flush_waits_for_what_is_in_flight_and_nothing_passes_it() {
        let mem = GuestMemory::alloc(16, false).unwrap();
        let (disk, _file, path) = disk("flush", 64, "");
        let kick = EventFd::new(0).unwrap();
        let mut engine = AtOnce::new(disk, "s".into()).unwrap();
        for n in 0..3u64 {
            engine.take(&mem, n as u16, request(&mem, n, T_OUT, n * 8, BLOCK));
        }
        assert!(engine.take(&mem, 3, request(&mem, 3, T_FLUSH, 0, 0)).is_none());
        assert!(engine.held.is_some(), "the flush is held while writes are in flight");
        assert!(!engine.room(), "and nothing more is taken until it is done");
        let heads = until(&mut engine, &mem, &kick, 4);
        assert_eq!(heads[3], 3, "the flush is answered after every write before it: {heads:?}");
        assert_eq!(status_of(&mem, 3), S_OK);
        assert!(engine.room() && !engine.busy());

        // With nothing in flight a flush goes straight to the disk.
        assert!(engine.take(&mem, 4, request(&mem, 4, T_FLUSH, 0, 0)).is_none());
        assert!(engine.held.is_none() && engine.in_flight == 1);
        assert_eq!(until(&mut engine, &mem, &kick, 1), [4]);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn what_asks_nothing_of_the_disk_is_answered_on_the_spot() {
        let mem = GuestMemory::alloc(16, false).unwrap();
        let (disk, file, path) = disk("spot", 4, "");
        let mut engine = AtOnce::new(disk, "s".into()).unwrap();
        // Past the end of the disk.
        assert!(engine.take(&mem, 0, request(&mem, 0, T_OUT, 4 * 8, BLOCK)).is_some());
        assert_eq!(status_of(&mem, 0), S_IOERR);
        assert_eq!(file.metadata().unwrap().len(), 4 * BLOCK as u64, "and the file did not grow");
        // A read into memory the guest only lends to be read.
        let mut wrong = request(&mem, 1, T_IN, 0, BLOCK);
        wrong[1].flags = 0;
        assert!(engine.take(&mem, 1, wrong).is_some());
        assert_eq!(status_of(&mem, 1), S_IOERR);
        // A kind of request there is none of.
        assert!(engine.take(&mem, 2, request(&mem, 2, 77, 0, BLOCK)).is_some());
        assert!(!engine.busy());
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_disk_that_is_only_read_takes_no_write() {
        let mem = GuestMemory::alloc(16, false).unwrap();
        let (disk, _file, path) = disk("ro", 4, ",ro");
        let mut engine = AtOnce::new(disk, "s".into()).unwrap();
        assert!(engine.take(&mem, 0, request(&mem, 0, T_OUT, 0, BLOCK)).is_some());
        assert_eq!(status_of(&mem, 0), S_IOERR);
        assert!(engine.take(&mem, 1, request(&mem, 1, T_IN, 0, BLOCK)).is_none());
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn past_the_cache_whole_blocks_fly_and_the_rest_goes_the_slow_way() {
        let mem = GuestMemory::alloc(16, false).unwrap();
        let (disk, file, path) = disk("direct", 64, ",cache=direct");
        assert!(disk.direct);
        let block = disk.block;
        let kick = EventFd::new(0).unwrap();
        let mut engine = AtOnce::new(disk, "s".into()).unwrap();

        mem.write_slice(&vec![0xD1; BLOCK as usize], data_of(0)).unwrap();
        assert!(engine.take(&mem, 0, request(&mem, 0, T_OUT, 0, BLOCK)).is_none(), "whole blocks are handed to the kernel");
        until(&mut engine, &mem, &kick, 1);
        assert_eq!(status_of(&mem, 0), S_OK);

        if block > 512 {
            // One sector of a disk of larger blocks: done here, copying.
            mem.write_slice(&[0xE2; 512], data_of(1)).unwrap();
            assert!(engine.take(&mem, 1, request(&mem, 1, T_OUT, 8, 512)).is_some());
            assert_eq!(status_of(&mem, 1), S_OK);
        }
        let mut on_disk = vec![0u8; BLOCK as usize];
        file.read_exact_at(&mut on_disk, 0).unwrap();
        assert!(on_disk.iter().all(|b| *b == 0xD1));
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_kick_from_the_guest_ends_the_wait() {
        let mem = GuestMemory::alloc(16, false).unwrap();
        let (disk, _file, path) = disk("kick", 4, "");
        let kick = EventFd::new(0).unwrap();
        let mut engine = AtOnce::new(disk, "s".into()).unwrap();
        kick.write(1).unwrap();
        assert!(engine.wait(&mem, &kick).unwrap().is_empty());
        // Taken note of, and asked for again the next time.
        assert!(!engine.kick_asked);
        kick.write(1).unwrap();
        assert!(engine.wait(&mem, &kick).unwrap().is_empty());
        std::fs::remove_file(path).ok();
    }
}
