//! Orders to a running machine: stop, go on, save yourself.
//!
//! Given on a Unix socket (`--control-sock`), one line per order, one line
//! back: `ok …` or `error: …`.
//!
//!   status          running | stopped
//!   pause           stop every vCPU; the machine stays in memory
//!   resume          let it go on
//!   save <file>     stop it and write it to <file>; it stays stopped
//!   quit            end the machine, as a power-off would
//!   screen <file>   write what is on the machine's screen to <file>, three
//!                   bytes a point (red, green, blue), line after line from
//!                   the top; answers `ok <width> <height>`
//!   input <events>  what is done at the machine's keyboard and mouse, in
//!                   order, as words: `+KeyA` and `-KeyA` press and release
//!                   a key (named as browsers name them: see `i8042.rs`),
//!                   `m10,-4` moves the mouse right and up, `b1` holds its
//!                   left button (1 left, 2 right, 4 middle; `b0` none),
//!                   `w1` turns its wheel down; answers how many were done
//!   screen-watch    from here on this connection carries the screen as it
//!                   changes, and takes keys and mouse (see `watch.rs`)
//!   migrate <socket> [verify] [hold] [allow-stop] [pack] [downtime=<ms>] [aim=<ms>]
//!                   move it, running, to the monitor waiting on <socket>
//!                   (see `moving.rs`); answers once the two are talking
//!   migrate-status  how that is going, as JSON
//!   migrate-wait    the same, answered when the receiver is ready or the
//!                   move is over
//!   migrate-cut     end the move now; the machine goes on here
//!   migrate-commit  with `hold`: let the receiver run
//!   migrate-abort   with `hold`: keep the machine here
//!
//! To suspend a machine to disk: `save`, then `quit`. If the save fails
//! the machine goes on running and the error says why.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};

use crate::device::pci::PciHostBridge;
use crate::device::platform::{Platform, VmEvent};
use crate::device::serial::Serial;
use crate::kvm::memory::GuestMemory;
use crate::kvm::vcpu::Halt;
use crate::kvm::vm::Vm;
use crate::snapshot;

/// The parts of a machine that an order may touch.
pub struct Machine {
    pub vm: Arc<Vm>,
    pub mem: Arc<GuestMemory>,
    pub halt: Arc<Halt>,
    pub pci: Arc<Mutex<PciHostBridge>>,
    pub serial: Arc<Mutex<Serial>>,
    pub platform: Arc<Platform>,
    pub cpus: u8,
    pub mem_mib: u64,
    /// Why this machine cannot be saved, when it cannot.
    pub cannot_save: Option<String>,
    /// The hold on the machine's disks, when it has any it may write.
    pub disk: Option<Arc<DiskHold>>,
    /// The move to another monitor under way, or the last one.
    pub moving: Mutex<Option<Arc<crate::moving::Move>>>,
    /// The machine's screen, when it has one.
    pub screen: Option<Arc<crate::device::display::Screen>>,
}

/// The hold on a machine's disks that keeps a second machine from
/// running on any of them. A machine being moved lets go of them for the
/// monitor that takes over, and takes them back if that monitor does not.
/// All of them or none: a machine never runs holding some of its disks.
pub struct DiskHold {
    paths: Vec<String>,
    held: Mutex<Vec<std::fs::File>>,
}

impl DiskHold {
    /// For the disks at `paths`, held from now unless the machine is
    /// still to arrive from a monitor that holds them.
    pub fn new(paths: &[String], take_now: bool) -> Result<Self> {
        let hold = Self { paths: paths.to_vec(), held: Mutex::new(Vec::new()) };
        if take_now {
            hold.take()?;
        }
        Ok(hold)
    }

    pub fn take(&self) -> Result<()> {
        let mut held = self.held.lock().unwrap();
        if held.is_empty() {
            // Dropped, and so let go, if one of them cannot be taken.
            let mut taken = Vec::with_capacity(self.paths.len());
            for path in &self.paths {
                taken.push(crate::lock_disk(path)?);
            }
            *held = taken;
        }
        Ok(())
    }

    /// Have everything written so far put on the disks themselves, and
    /// keep the hold. Done before a machine is stopped to be moved, so
    /// that little is left to write once it is.
    pub fn sync(&self) -> Result<()> {
        for (file, path) in self.held.lock().unwrap().iter().zip(&self.paths) {
            file.sync_all().with_context(|| format!("writing what is pending to {path}"))?;
        }
        Ok(())
    }

    /// Whether the disks are this monitor's now.
    pub fn holds(&self) -> bool {
        !self.held.lock().unwrap().is_empty()
    }

    /// Let go, with everything written so far on the disks themselves.
    pub fn let_go(&self) -> Result<()> {
        for (file, path) in std::mem::take(&mut *self.held.lock().unwrap()).iter().zip(&self.paths) {
            file.sync_all().with_context(|| format!("writing what is pending to {path}"))?;
        }
        Ok(())
    }
}

impl Machine {
    /// Do at the keyboard and with the mouse what `words` say (see the
    /// order `input`). How many things were done.
    pub fn input(&self, words: &str) -> Result<usize> {
        let input = self.platform.input().context("this machine has no keyboard or mouse (it was not started with --display)")?;
        // All of it or none: a line with a mistake in it presses nothing.
        let events = words.split_whitespace().map(Input::read).collect::<Result<Vec<_>>>()?;
        ensure!(!events.is_empty(), "input what? +Key and -Key press and release a key (+KeyA, -Enter), mDX,DY moves the mouse, bN holds its buttons (1 left, 2 right, 4 middle), wN turns its wheel");
        for event in &events {
            match *event {
                Input::Key(name, down) => {
                    input.key(name, down);
                }
                Input::Move(dx, dy) => input.mouse(dx, dy, 0, None),
                Input::Buttons(held) => input.mouse(0, 0, 0, Some(held)),
                Input::Wheel(turns) => input.mouse(0, 0, turns, None),
            }
        }
        Ok(events.len())
    }

    /// Everything but memory, with the machine stopped.
    pub fn state(&self) -> Result<Value> {
        if let Some(why) = &self.cannot_save {
            anyhow::bail!("{why}");
        }
        // Before stopping anything: a device that cannot be saved is found
        // here, and the machine is not disturbed for nothing.
        self.pci.lock().unwrap().saved()?;
        let vcpus = self.halt.stop(true)?;
        snapshot::freeze();
        Ok(json!({
            "cpus": self.cpus,
            "mem_mib": self.mem_mib,
            "saved_by": env!("CARGO_PKG_VERSION"),
            "saved_at": chrono::Utc::now().to_rfc3339(),
            "vcpus": vcpus,
            "machine": snapshot::save_machine(self.vm.vm_fd())?,
            "pci": self.pci.lock().unwrap().saved()?,
            "serial": self.serial.lock().unwrap().saved(),
            "platform": self.platform.saved(),
        }))
    }

    /// Stop the machine and write it to `path`. It stays stopped.
    pub fn save(&self, path: &Path) -> Result<String> {
        let started = std::time::Instant::now();
        let written = self.state().and_then(|state| snapshot::write(path, &state, &self.mem));
        match written {
            Ok(pages) => Ok(format!("{pages} pages ({} MiB) in {} ms", pages * 4 / 1024, started.elapsed().as_millis())),
            Err(e) => {
                // Not saved: the machine goes on as if nothing had been asked.
                self.resume();
                Err(e)
            }
        }
    }

    pub fn resume(&self) {
        snapshot::thaw();
        self.halt.go();
    }

    /// Put a saved machine's state into this one, which has been built the
    /// same way and has not run. Its vCPUs are restored where they are
    /// made; this is everything else.
    pub fn restore(&self, state: &Value) -> Result<()> {
        ensure!(state["cpus"].as_u64() == Some(self.cpus as u64), "the saved machine has {} vCPUs and this one {}", state["cpus"], self.cpus);
        ensure!(state["mem_mib"].as_u64() == Some(self.mem_mib), "the saved machine has {} MiB of memory and this one {}", state["mem_mib"], self.mem_mib);
        ensure!(state["vcpus"].as_array().map(Vec::len) == Some(self.cpus as usize), "the saved machine's vCPUs are missing");
        snapshot::restore_machine(self.vm.vm_fd(), &state["machine"])?;
        self.pci.lock().unwrap().restore(&state["pci"])?;
        self.serial.lock().unwrap().restore(&state["serial"]);
        self.platform.restore(&state["platform"]);
        if let Some(input) = self.platform.input() {
            input.restore(&state["platform"]["input"])?;
        }
        Ok(())
    }

    /// The last of a restore, with every vCPU made and holding its state.
    pub fn restore_interrupts(&self, state: &Value) -> Result<()> {
        let vcpus = state["vcpus"].as_array().map(Vec::as_slice).unwrap_or_default();
        snapshot::restore_interrupt_controllers(self.vm.vm_fd(), &state["machine"], vcpus)
    }

    /// Whether the machine is being moved right now.
    fn being_moved(&self) -> bool {
        self.moving.lock().unwrap().as_ref().is_some_and(|m| !m.is_over())
    }

    /// `caller_gone` says whether whoever gave the order is still there
    /// to hear the answer.
    fn obey(self: &Arc<Self>, line: &str, caller_gone: &dyn Fn() -> bool) -> Result<String> {
        let (order, rest) = line.trim().split_once(' ').map_or((line.trim(), ""), |(o, r)| (o, r.trim()));
        if matches!(order, "pause" | "resume" | "save" | "migrate") {
            ensure!(!self.being_moved(), "the machine is being moved to another monitor; wait for that, or `migrate-abort`");
        }
        match order {
            "migrate" => {
                let mut words = rest.split_whitespace();
                let target = words.next().context("migrate where? give the receiver's socket, or tcp:<address>:<port> and key=<key>")?;
                let mut key = None;
                let mut options = crate::moving::Options { downtime_ms: 300, aim_ms: 20, ..Default::default() };
                for word in words {
                    match word.split_once('=') {
                        Some(("downtime", ms)) => options.downtime_ms = ms.parse().context("downtime is a number of milliseconds")?,
                        Some(("aim", ms)) => options.aim_ms = ms.parse().context("aim is a number of milliseconds")?,
                        Some(("key", hex)) => key = Some(crate::sealed::key_from(hex).context("a key is 64 hexadecimal digits")?),
                        None if word == "verify" => options.verify = true,
                        None if word == "hold" => options.hold = true,
                        None if word == "allow-stop" => options.allow_stop = true,
                        None if word == "pack" => options.pack = true,
                        None if word == "apart" => options.apart = true,
                        _ => anyhow::bail!("unknown option \"{word}\" (verify, hold, allow-stop, pack, apart, downtime=<ms>, aim=<ms>, key=<key>)"),
                    }
                }
                if let Some(why) = &self.cannot_save {
                    anyhow::bail!("{why}");
                }
                // With disks apart somebody must be there to bring them up to
                // date before the word to run, and to say where the machine is.
                anyhow::ensure!(!options.apart || options.hold, "`apart` goes with `hold`: the disks of the receiver are brought up to date between ready and `migrate-commit`");
                self.pci.lock().unwrap().saved()?;
                let moving = crate::moving::start(Arc::clone(self), target, key.as_ref(), options)?;
                *self.moving.lock().unwrap() = Some(moving);
                Ok("started".into())
            }
            "migrate-status" => {
                let moving = self.moving.lock().unwrap().clone().context("no move has been asked for")?;
                Ok(moving.progress().as_json().to_string())
            }
            "migrate-wait" => {
                // Answers the moment the move needs a decision or is over,
                // not the next time somebody thinks to ask.
                let moving = self.moving.lock().unwrap().clone().context("no move has been asked for")?;
                // Whoever waits here is who runs the move. If it goes
                // away before the move needs it, nobody is left to say
                // go: the move ends now, with the machine still running,
                // and not later with it stopped and waiting.
                let mut looked = std::time::Instant::now();
                loop {
                    let progress = moving.progress();
                    if matches!(progress.phase, "ready" | "unsure" | "done" | "failed") {
                        return Ok(progress.as_json().to_string());
                    }
                    if looked.elapsed() >= std::time::Duration::from_millis(50) {
                        looked = std::time::Instant::now();
                        if caller_gone() {
                            tracing::warn!("whoever was running the move went away: ending it");
                            moving.cut();
                            anyhow::bail!("nobody is waiting for this move any more");
                        }
                    }
                    std::thread::sleep(std::time::Duration::from_micros(500));
                }
            }
            "migrate-cut" => {
                let moving = self.moving.lock().unwrap().clone().context("no move has been asked for")?;
                moving.cut();
                Ok("cut".into())
            }
            "migrate-commit" | "migrate-abort" => {
                let moving = self.moving.lock().unwrap().clone().context("no move has been asked for")?;
                moving.decide(order == "migrate-commit")?;
                Ok("told".into())
            }
            "changed" => crate::changed::obey(rest, self.halt.is_stopped() && snapshot::frozen()),
            "net-counts" => Ok(crate::virtio::net::counts::said()),
            "status" => Ok(if self.halt.is_stopped() { "stopped" } else { "running" }.into()),
            "pause" => {
                self.halt.stop(false)?;
                snapshot::freeze();
                Ok("stopped".into())
            }
            "resume" => {
                self.resume();
                Ok("running".into())
            }
            "powerdown" => Ok(if self.platform.press_power_button() { "asked" } else { "not listening" }.into()),
            "save" => {
                ensure!(!rest.is_empty(), "save where? give a file");
                self.save(Path::new(rest))
            }
            "screen" => {
                ensure!(!rest.is_empty(), "screen where? give a file");
                let screen = self.screen.as_ref().context("this machine has no screen (it was not started with --display)")?;
                let picture = screen.picture()?;
                // Under another name and moved into place: whoever reads
                // the file never finds half a picture.
                let draft = format!("{rest}.{}", std::process::id());
                std::fs::write(&draft, &picture.rgb).and_then(|()| std::fs::rename(&draft, rest)).with_context(|| format!("writing {rest}"))?;
                Ok(format!("{} {}", picture.width, picture.height))
            }
            "input" => Ok(self.input(rest)?.to_string()),
            "quit" => {
                self.platform.notify(VmEvent::PowerOff);
                Ok("ending".into())
            }
            "" => anyhow::bail!("no order given"),
            other => anyhow::bail!("unknown order \"{other}\" (status, pause, resume, powerdown, changed <what>, save <file>, screen <file>, screen-watch, input <events>, migrate <socket>, migrate-status, migrate-wait, migrate-commit, migrate-abort, migrate-cut, quit)"),
        }
    }
}

/// One thing done at the keyboard or with the mouse, as the order `input`
/// writes it.
#[derive(Debug, PartialEq)]
enum Input<'a> {
    Key(&'a str, bool),
    Move(i32, i32),
    Buttons(u8),
    Wheel(i32),
}

impl<'a> Input<'a> {
    fn read(word: &'a str) -> Result<Self> {
        let (kind, rest) = word.split_at(word.chars().next().map_or(0, char::len_utf8));
        let number = |text: &str, most: i32| -> Result<i32> {
            let n: i32 = text.parse().ok().with_context(|| format!("\"{word}\": \"{text}\" is not a number"))?;
            ensure!(n.abs() <= most, "\"{word}\": at most {most} at a time");
            Ok(n)
        };
        Ok(match kind {
            "+" | "-" => {
                ensure!(crate::device::i8042::knows_key(rest), "\"{word}\": there is no key called \"{rest}\" (keys are named as in KeyA, Digit1, Enter, ControlLeft, ArrowUp, F1)");
                Input::Key(rest, kind == "+")
            }
            "m" => {
                let (dx, dy) = rest.split_once(',').with_context(|| format!("\"{word}\": a move is mDX,DY"))?;
                Input::Move(number(dx, 10_000)?, number(dy, 10_000)?)
            }
            "b" => {
                let held = number(rest, 7)?;
                ensure!(held >= 0, "\"{word}\": buttons are 0 to 7");
                Input::Buttons(held as u8)
            }
            "w" => Input::Wheel(number(rest, 100)?),
            _ => anyhow::bail!("\"{word}\" is not something a keyboard or a mouse does"),
        })
    }
}

/// Take orders on `path` for the life of the machine.
pub fn serve(path: PathBuf, machine: Arc<Machine>) -> Result<()> {
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).with_context(|| format!("listening on {}", path.display()))?;
    // Whoever may write here may stop the machine and read its memory.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    std::thread::Builder::new()
        .name("control".into())
        .spawn(move || {
            // Each caller in a thread of its own: one that waits for
            // something (`migrate-wait`) does not keep the others out.
            for stream in listener.incoming().flatten() {
                let machine = Arc::clone(&machine);
                let _ = std::thread::Builder::new().name("control-caller".into()).spawn(move || {
                    let Ok(reading) = stream.try_clone() else { return };
                    let mut stream = stream;
                    // Gone: the other end closed, or went away altogether.
                    let fd = std::os::fd::AsRawFd::as_raw_fd(&stream);
                    let caller_gone = move || {
                        let mut fds = [libc::pollfd { fd, events: libc::POLLRDHUP, revents: 0 }];
                        unsafe { libc::poll(fds.as_mut_ptr(), 1, 0) > 0 && fds[0].revents & (libc::POLLRDHUP | libc::POLLHUP | libc::POLLERR) != 0 }
                    };
                    let mut reading = BufReader::new(reading);
                    let mut line = String::new();
                    while reading.read_line(&mut line).is_ok_and(|n| n > 0) {
                        let asked = std::mem::take(&mut line);
                        let line = asked.trim_end_matches(['\n', '\r']);
                        // From here on the caller watches the screen: no more orders.
                        if line.trim() == "screen-watch" {
                            let refused = match (&machine.screen, crate::watch::Place::take()) {
                                (None, _) => "this machine has no screen (it was not started with --display)".to_string(),
                                (_, None) => format!("{} are watching this screen already, and that is the most", crate::watch::MOST_WATCHERS),
                                (Some(screen), Some(place)) => {
                                    if stream.write_all(b"ok watching\n").is_ok() {
                                        let machine = Arc::clone(&machine);
                                        crate::watch::serve(stream, reading, Arc::clone(screen), move |words| { let _ = machine.input(words); }, place);
                                    }
                                    return;
                                }
                            };
                            if stream.write_all(format!("error: {refused}\n").as_bytes()).is_err() {
                                break;
                            }
                            continue;
                        }
                        let answer = match machine.obey(&line, &caller_gone) {
                            Ok(said) => format!("ok {said}\n"),
                            Err(e) => format!("error: {e:#}\n"),
                        };
                        if stream.write_all(answer.as_bytes()).is_err() {
                            break;
                        }
                    }
                });
            }
        })
        .context("starting the control thread")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_keyboard_and_a_mouse_do_is_read_from_words() {
        assert_eq!(Input::read("+KeyA").unwrap(), Input::Key("KeyA", true));
        assert_eq!(Input::read("-ControlLeft").unwrap(), Input::Key("ControlLeft", false));
        assert_eq!(Input::read("m-30,12").unwrap(), Input::Move(-30, 12));
        assert_eq!(Input::read("b5").unwrap(), Input::Buttons(5));
        assert_eq!(Input::read("w-1").unwrap(), Input::Wheel(-1));
        for wrong in ["+a", "+", "KeyA", "m3", "m3,x", "m20000,0", "b8", "b-1", "w", "x1", ""] {
            assert!(Input::read(wrong).is_err(), "{wrong}");
        }
        assert!(Input::read("+Intro").unwrap_err().to_string().contains("no key called \"Intro\""));
    }
}
