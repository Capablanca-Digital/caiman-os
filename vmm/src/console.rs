//! The VM's serial console as a Unix socket, served by the supervisor.
//!
//! The worker process writes the guest's serial output to its standard
//! output and reads the guest's input from its standard input. With
//! `--console-sock` the supervisor gives it one end of a socket pair for both
//! and keeps the other: whoever connects to the console socket gets what the
//! guest has printed recently and then everything it prints, and what they
//! send goes to the guest.
//!
//! It lives here, and not in whatever started the VM, so that the console
//! lasts exactly as long as the VM does: across guest resets (the worker is
//! replaced, the socket pair is not) and across restarts of the API.
//!
//! The bytes are passed through untouched in both directions. A terminal
//! in between would translate them (carriage return into line feed, echo of
//! the input), which guests that are not Unix do not forgive: a Windows
//! command prompt runs a line on carriage return only.
//!
//! One thread, one `poll` loop: the supervisor stays single-threaded.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, Result};

/// How much recent output a newly connected client is sent first.
const BACKLOG: usize = 64 * 1024;
/// The log file is cut back to its newer half when it passes this size.
const LOG_MAX: u64 = 8 * 1024 * 1024;
/// More clients than this at once are refused.
const CLIENTS_MAX: usize = 16;

pub struct Console {
    /// Our end of the pair the worker's standard input and output are on.
    ours: UnixStream,
    /// The worker's end, kept to hand a copy to each new worker.
    theirs: OwnedFd,
    listener: UnixListener,
    path: PathBuf,
    clients: Vec<UnixStream>,
    backlog: VecDeque<u8>,
    log: Option<(File, PathBuf, u64)>,
}

impl Console {
    pub fn open(sock: &Path, log: Option<&Path>) -> Result<Self> {
        let (ours, theirs) = UnixStream::pair().context("creating the console socket pair")?;
        ours.set_nonblocking(true)?;

        // A socket left by an earlier run of this VM is stale by definition.
        let _ = std::fs::remove_file(sock);
        let listener = UnixListener::bind(sock).with_context(|| format!("binding console socket {}", sock.display()))?;
        // The console is a root shell on the guest.
        std::fs::set_permissions(sock, std::fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;

        let log = match log {
            Some(path) => {
                let file = File::options()
                    .create(true)
                    .append(true)
                    .open(path)
                    .with_context(|| format!("opening console log {}", path.display()))?;
                let size = file.metadata().map(|m| m.len()).unwrap_or(0);
                Some((file, path.to_path_buf(), size))
            }
            None => None,
        };

        Ok(Console {
            ours,
            theirs: theirs.into(),
            listener,
            path: sock.to_path_buf(),
            clients: Vec::new(),
            backlog: VecDeque::with_capacity(BACKLOG),
            log,
        })
    }

    /// Standard input and output for a worker: both the guest's end of the pair.
    pub fn worker_stdio(&self) -> Result<(Stdio, Stdio)> {
        let stdin = self.theirs.try_clone().context("duplicating the console for the worker")?;
        let stdout = self.theirs.try_clone().context("duplicating the console for the worker")?;
        Ok((Stdio::from(stdin), Stdio::from(stdout)))
    }

    /// Serve the console for up to `timeout_ms`, returning early whenever
    /// something happened (data moved, a client came or went, a signal).
    pub fn pump(&mut self, timeout_ms: i32) {
        let mut fds = Vec::with_capacity(2 + self.clients.len());
        for fd in [self.ours.as_raw_fd(), self.listener.as_raw_fd()] {
            fds.push(libc::pollfd { fd, events: libc::POLLIN, revents: 0 });
        }
        for client in &self.clients {
            fds.push(libc::pollfd { fd: client.as_raw_fd(), events: libc::POLLIN, revents: 0 });
        }
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };
        if ready <= 0 {
            return; // timeout, or interrupted by a signal the caller looks at
        }

        // Clients first: their positions match `fds` only until the list changes.
        let mut gone = Vec::new();
        for (i, fd) in fds[2..].iter().enumerate() {
            if fd.revents != 0 && !self.from_client(i) {
                gone.push(i);
            }
        }
        for i in gone.into_iter().rev() {
            self.clients.remove(i);
        }
        if fds[0].revents != 0 {
            self.from_guest();
        }
        if fds[1].revents != 0 {
            self.accept();
        }
    }

    /// Guest output: remember it, log it, send it to everyone connected.
    fn from_guest(&mut self) {
        let mut buf = [0u8; 4096];
        loop {
            match self.ours.read(&mut buf) {
                Ok(0) => return,
                Ok(n) => self.publish(&buf[..n]),
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(_) => return, // nothing more for now
            }
        }
    }

    fn publish(&mut self, data: &[u8]) {
        remember(&mut self.backlog, data, BACKLOG);
        self.write_log(data);
        // A client that cannot take the data right now misses it: the guest
        // is never held up by a reader, and a slow one is dropped.
        self.clients.retain_mut(|client| match client.write(data) {
            Ok(n) => n == data.len(),
            Err(e) => e.kind() == ErrorKind::Interrupted,
        });
    }

    fn write_log(&mut self, data: &[u8]) {
        let Some((file, path, size)) = self.log.as_mut() else { return };
        if file.write_all(data).is_err() {
            return;
        }
        *size += data.len() as u64;
        if *size > LOG_MAX {
            if let Ok(newer_half) = halve(path) {
                *size = newer_half;
            }
        }
    }

    /// Client input goes to the guest as it is. False when the client left.
    fn from_client(&mut self, index: usize) -> bool {
        let mut buf = [0u8; 1024];
        loop {
            match self.clients[index].read(&mut buf) {
                Ok(0) => return false,
                Ok(n) => {
                    // The guest's side has a kernel buffer; if a guest that
                    // reads nothing has let it fill, the keystrokes are lost
                    // rather than the supervisor blocked.
                    let _ = self.ours.write(&buf[..n]);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => return true,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(_) => return false,
            }
        }
    }

    fn accept(&mut self) {
        while let Ok((mut client, _)) = self.listener.accept() {
            if self.clients.len() >= CLIENTS_MAX {
                continue; // dropped, which closes it
            }
            // Blocking for the backlog so that it arrives whole and in order.
            let (older, newer) = self.backlog.as_slices();
            if client.write_all(older).is_err() || client.write_all(newer).is_err() {
                continue;
            }
            if client.set_nonblocking(true).is_ok() {
                self.clients.push(client);
            }
        }
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Append to a buffer that keeps only the newest `max` bytes.
fn remember(buffer: &mut VecDeque<u8>, data: &[u8], max: usize) {
    let data = &data[data.len().saturating_sub(max)..];
    let excess = (buffer.len() + data.len()).saturating_sub(max);
    buffer.drain(..excess);
    buffer.extend(data);
}

/// Keep the newer half of the log. The file is open for append, so the
/// writer carries on at the new end. Returns the new size.
fn halve(path: &Path) -> std::io::Result<u64> {
    let all = std::fs::read(path)?;
    let newer = &all[all.len() / 2..];
    // Start at a line when there is one, so the log does not open mid-line.
    let start = newer.iter().position(|&b| b == b'\n').map_or(0, |i| i + 1);
    std::fs::write(path, &newer[start..])?;
    Ok((newer.len() - start) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("caiman-console-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The guest's side of the pair, as a worker would hold it.
    fn guest(console: &Console) -> UnixStream {
        UnixStream::from(console.theirs.try_clone().unwrap())
    }

    fn pump_until(console: &mut Console, mut done: impl FnMut(&Console) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done(console) {
            assert!(Instant::now() < deadline, "console did not get there in time");
            console.pump(20);
        }
    }

    fn read_exactly(stream: &mut UnixStream, len: usize) -> Vec<u8> {
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut data = vec![0u8; len];
        stream.read_exact(&mut data).unwrap();
        data
    }

    #[test]
    fn a_client_gets_what_was_printed_before_it_came_and_what_comes_after() {
        let dir = scratch("backlog");
        let mut console = Console::open(&dir.join("c.sock"), None).unwrap();
        let mut guest = guest(&console);

        guest.write_all(b"booting\r\n").unwrap();
        pump_until(&mut console, |c| c.backlog.len() == 9);

        let mut client = UnixStream::connect(dir.join("c.sock")).unwrap();
        pump_until(&mut console, |c| c.clients.len() == 1);
        assert_eq!(read_exactly(&mut client, 9), b"booting\r\n");

        guest.write_all(b"login: ").unwrap();
        pump_until(&mut console, |c| c.backlog.len() == 16);
        assert_eq!(read_exactly(&mut client, 7), b"login: ");
    }

    #[test]
    fn input_reaches_the_guest_byte_for_byte() {
        let dir = scratch("input");
        let mut console = Console::open(&dir.join("c.sock"), None).unwrap();
        let mut guest = guest(&console);
        let mut client = UnixStream::connect(dir.join("c.sock")).unwrap();
        pump_until(&mut console, |c| c.clients.len() == 1);

        // A carriage return must arrive as one, and nothing is echoed back.
        client.write_all(b"ver\r\x1b\t").unwrap();
        console.pump(200);
        assert_eq!(read_exactly(&mut guest, 6), b"ver\r\x1b\t");
        client.set_nonblocking(true).unwrap();
        let mut echo = [0u8; 8];
        assert_eq!(client.read(&mut echo).unwrap_err().kind(), ErrorKind::WouldBlock);
    }

    #[test]
    fn the_console_outlives_a_worker() {
        let dir = scratch("restart");
        let mut console = Console::open(&dir.join("c.sock"), None).unwrap();
        let mut client = UnixStream::connect(dir.join("c.sock")).unwrap();
        pump_until(&mut console, |c| c.clients.len() == 1);

        let mut first = guest(&console);
        first.write_all(b"one").unwrap();
        drop(first); // the worker ends on a guest reset
        pump_until(&mut console, |c| c.backlog.len() == 3);

        let mut second = guest(&console);
        second.write_all(b"two").unwrap();
        pump_until(&mut console, |c| c.backlog.len() == 6);
        assert_eq!(console.clients.len(), 1, "the client stays connected across the reset");
        assert_eq!(read_exactly(&mut client, 6), b"onetwo");
    }

    #[test]
    fn a_client_that_leaves_is_forgotten_and_several_are_served() {
        let dir = scratch("clients");
        let mut console = Console::open(&dir.join("c.sock"), None).unwrap();
        let mut guest = guest(&console);
        let mut a = UnixStream::connect(dir.join("c.sock")).unwrap();
        let b = UnixStream::connect(dir.join("c.sock")).unwrap();
        pump_until(&mut console, |c| c.clients.len() == 2);

        drop(b);
        pump_until(&mut console, |c| c.clients.len() == 1);
        guest.write_all(b"still here").unwrap();
        pump_until(&mut console, |c| c.backlog.len() == 10);
        assert_eq!(read_exactly(&mut a, 10), b"still here");
    }

    #[test]
    fn output_is_logged_and_the_socket_is_private_and_removed() {
        let dir = scratch("log");
        let sock = dir.join("c.sock");
        let log = dir.join("console.log");
        let mut console = Console::open(&sock, Some(&log)).unwrap();
        assert_eq!(std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777, 0o600);

        guest(&console).write_all(b"line one\nline two\n").unwrap();
        pump_until(&mut console, |c| c.backlog.len() == 18);
        assert_eq!(std::fs::read(&log).unwrap(), b"line one\nline two\n");

        drop(console);
        assert!(!sock.exists());
    }

    #[test]
    fn the_backlog_keeps_only_the_newest_bytes() {
        let mut buffer = VecDeque::new();
        remember(&mut buffer, b"abcdef", 4);
        assert_eq!(buffer.iter().copied().collect::<Vec<_>>(), b"cdef");
        remember(&mut buffer, b"gh", 4);
        assert_eq!(buffer.iter().copied().collect::<Vec<_>>(), b"efgh");
    }

    #[test]
    fn a_long_log_is_cut_back_to_whole_lines() {
        let dir = scratch("halve");
        let log = dir.join("console.log");
        std::fs::write(&log, b"first line\nsecond line\nthird line\n").unwrap();
        let size = halve(&log).unwrap();
        let kept = std::fs::read(&log).unwrap();
        assert_eq!(kept, b"third line\n");
        assert_eq!(size, kept.len() as u64);
    }
}
