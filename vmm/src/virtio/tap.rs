//! virtio/tap.rs -- Linux TUN/TAP interface
//!
//! Creates a TAP interface on the host. The VMM reads packets the guest
//! sends via virtio-net TX queue and writes them to the TAP fd.
//! Packets arriving on the TAP fd are injected into the guest via the RX queue.
//!
//! Usage:
//!   let tap = Tap::new("caiman0")?;
//!   tap.set_ip("10.0.0.1/24")?;
//!   tap.up()?;

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::io::{AsRawFd, RawFd};
use anyhow::{Context, Result};
use tracing::info;

const TUNSETIFF: u32 = 0x400454CA;
const IFF_TAP:    i16 = 0x0002;
const IFF_NO_PI:  i16 = 0x1000;
/// Every frame read or written carries a virtio-net header in front.
const IFF_VNET_HDR: i16 = 0x4000;
const TUNSETOFFLOAD:    u32 = 0x400454D0;
const TUNSETVNETHDRSZ:  u32 = 0x400454D8;
/// What the one reading the TAP can be given undone (TUNSETOFFLOAD).
pub const TUN_F_CSUM: u32 = 0x01;
pub const TUN_F_TSO4: u32 = 0x02;
pub const TUN_F_TSO6: u32 = 0x04;

#[repr(C)]
struct Ifreq {
    ifr_name:  [u8; 16],
    ifr_flags: i16,
    _pad:      [u8; 22],
}

pub struct Tap {
    file: File,
    name: String,
}

impl Tap {
    /// Create (or open existing) TAP interface with the given name.
    pub fn new(name: &str) -> Result<Self> {
        Self::open(name, 0)
    }

    /// The same, with a virtio-net header of `header` bytes in front of
    /// every frame read and written. Nothing is handed over undone until
    /// [`Tap::takes`] says so.
    pub fn with_header(name: &str, header: i32) -> Result<Self> {
        let tap = Self::open(name, IFF_VNET_HDR)?;
        // SAFETY: the ioctl reads one int from a valid pointer.
        let rc = unsafe { libc::ioctl(tap.file.as_raw_fd(), TUNSETVNETHDRSZ as _, &header as *const i32) };
        if rc < 0 {
            anyhow::bail!("TUNSETVNETHDRSZ failed: {}", std::io::Error::last_os_error());
        }
        tap.takes(0)?;
        Ok(tap)
    }

    /// Say what whoever reads this TAP takes undone: frames whose sum is
    /// still to be worked out (TUN_F_CSUM) and TCP segments longer than a
    /// frame (TUN_F_TSO4, TUN_F_TSO6). Zero: everything arrives finished.
    pub fn takes(&self, undone: u32) -> Result<()> {
        // SAFETY: the ioctl takes its argument by value.
        let rc = unsafe { libc::ioctl(self.file.as_raw_fd(), TUNSETOFFLOAD as _, undone as libc::c_ulong) };
        if rc < 0 {
            anyhow::bail!("TUNSETOFFLOAD {undone:#x} failed: {}", std::io::Error::last_os_error());
        }
        Ok(())
    }

    fn open(name: &str, more: i16) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/net/tun")
            .context("/dev/net/tun -- is TUN/TAP module loaded?")?;

        let mut ifr = Ifreq {
            ifr_name:  [0u8; 16],
            ifr_flags: IFF_TAP | IFF_NO_PI | more,
            _pad:      [0u8; 22],
        };
        let name_bytes = name.as_bytes();
        let copy_len = name_bytes.len().min(15);
        ifr.ifr_name[..copy_len].copy_from_slice(&name_bytes[..copy_len]);

        let rc = unsafe { libc::ioctl(file.as_raw_fd(), TUNSETIFF as _, &ifr as *const _) };
        if rc < 0 {
            anyhow::bail!("TUNSETIFF failed: {}", std::io::Error::last_os_error());
        }

        let actual_name = std::str::from_utf8(&ifr.ifr_name)
            .unwrap_or(name)
            .trim_end_matches('\0')
            .to_string();

        // Set non-blocking
        unsafe {
            let flags = libc::fcntl(file.as_raw_fd(), libc::F_GETFL, 0);
            libc::fcntl(file.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
        }

        info!("TAP interface '{}' created (fd={})", actual_name, file.as_raw_fd());
        Ok(Self { file, name: actual_name })
    }

    /// Bring the TAP interface up and optionally assign an IP.
    pub fn up(&self) -> Result<()> {
        std::process::Command::new("ip")
            .args(["link", "set", &self.name, "up"])
            .status()
            .context("ip link set up")?;
        info!("TAP '{}' is up", self.name);
        Ok(())
    }

    /// Assign an IP address (e.g. "10.0.0.1/24").
    pub fn set_ip(&self, cidr: &str) -> Result<()> {
        std::process::Command::new("ip")
            .args(["addr", "add", cidr, "dev", &self.name])
            .status()
            .context("ip addr add")?;
        info!("TAP '{}' addr {}", self.name, cidr);
        Ok(())
    }

    pub fn name(&self) -> &str { &self.name }
    pub fn as_raw_fd(&self) -> RawFd { self.file.as_raw_fd() }

    /// Read one packet from the TAP (non-blocking, returns None if no data).
    pub fn recv(&mut self, buf: &mut [u8]) -> Option<usize> {
        match self.file.read(buf) {
            Ok(n) if n > 0 => Some(n),
            _ => None,
        }
    }

    /// Write one packet to the TAP.
    pub fn send(&mut self, buf: &[u8]) -> Result<()> {
        self.file.write_all(buf).context("TAP write")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs root and iproute2: `cargo test -p caiman-vmm -- --ignored over_a_real_tap`.
    /// A TAP made beforehand without a header, as the node makes them, is
    /// taken with one, told what may come undone, and a frame written to
    /// it with a header of zeros goes in.
    #[test]
    #[ignore]
    fn over_a_real_tap() {
        let name = "citaptest0";
        let ip = |args: &[&str]| std::process::Command::new("ip").args(args).status().unwrap().success();
        let _ = ip(&["link", "del", name]);
        assert!(ip(&["tuntap", "add", "dev", name, "mode", "tap"]));
        let mut tap = Tap::with_header(name, 12).expect("the TAP is taken with a header");
        tap.up().unwrap();
        tap.takes(TUN_F_CSUM | TUN_F_TSO4 | TUN_F_TSO6).expect("it may hand over sums and long segments undone");
        tap.takes(TUN_F_CSUM).unwrap();
        tap.takes(0).unwrap();
        let mut packet = vec![0u8; 12];
        packet.extend_from_slice(&[0xff; 6]);
        packet.extend_from_slice(&[2, 0, 0, 0, 0, 9]);
        packet.extend_from_slice(&[0x88, 0xb5]);
        packet.resize(12 + 60, 0);
        tap.send(&packet).expect("a frame with its header goes in");
        let seen = std::fs::read_to_string(format!("/sys/class/net/{name}/statistics/rx_packets")).unwrap();
        assert_eq!(seen.trim(), "1", "the node counts one frame received from the TAP");
        let bytes = std::fs::read_to_string(format!("/sys/class/net/{name}/statistics/rx_bytes")).unwrap();
        assert_eq!(bytes.trim(), "60", "and its length is the frame's, without the header");
        drop(tap);
        assert!(ip(&["link", "del", name]));
    }
}
