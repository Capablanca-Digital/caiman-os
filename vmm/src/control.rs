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
}

impl Machine {
    /// Everything but memory, with the machine stopped.
    fn state(&self) -> Result<Value> {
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
        Ok(())
    }

    /// The last of a restore, with every vCPU made and holding its state.
    pub fn restore_interrupts(&self, state: &Value) -> Result<()> {
        let vcpus = state["vcpus"].as_array().map(Vec::as_slice).unwrap_or_default();
        snapshot::restore_interrupt_controllers(self.vm.vm_fd(), &state["machine"], vcpus)
    }

    fn obey(&self, line: &str) -> Result<String> {
        let (order, rest) = line.trim().split_once(' ').map_or((line.trim(), ""), |(o, r)| (o, r.trim()));
        match order {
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
            "quit" => {
                self.platform.notify(VmEvent::PowerOff);
                Ok("ending".into())
            }
            "" => anyhow::bail!("no order given"),
            other => anyhow::bail!("unknown order \"{other}\" (status, pause, resume, powerdown, save <file>, quit)"),
        }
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
            for stream in listener.incoming().flatten() {
                let Ok(reading) = stream.try_clone() else { continue };
                let mut stream = stream;
                for line in BufReader::new(reading).lines().map_while(std::result::Result::ok) {
                    let answer = match machine.obey(&line) {
                        Ok(said) => format!("ok {said}\n"),
                        Err(e) => format!("error: {e:#}\n"),
                    };
                    if stream.write_all(answer.as_bytes()).is_err() {
                        break;
                    }
                }
            }
        })
        .context("starting the control thread")?;
    Ok(())
}
