//! caiman-init: the first process of a worker, as far as the W0 trial
//! needs it.
//!
//! It is `/init` of the initrd. It mounts the worker's disk, reads what
//! the image says to run from `/.caiman/config.json` on it, makes that
//! disk the root and starts the program. What the program prints goes to
//! the serial console, which is this process's own output. When the
//! program ends, the machine is asked to restart, which with `reboot=k`
//! on the command line ends the monitor.
//!
//! Lines it prints itself begin with `caiman-init:` and carry the
//! kernel's uptime, so that a trial can tell how long each step took.
//!
//! Not here yet, and wanted by the design: the image read-only under a
//! working disk, the configuration on a disk of its own, signals passed
//! to the program, more than one address.

use std::ffi::CString;
use std::os::unix::process::CommandExt;
use std::process::Command;
use std::time::{Duration, Instant};

#[derive(serde::Deserialize, Default)]
struct Config {
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: Vec<String>,
    #[serde(default)]
    workdir: String,
    #[serde(default)]
    user: String,
}

fn uptime() -> String {
    std::fs::read_to_string("/proc/uptime").ok().and_then(|s| s.split_whitespace().next().map(str::to_owned)).unwrap_or_else(|| "?".into())
}

fn say(what: &str) {
    println!("caiman-init: {what} uptime={}", uptime());
}

/// Nothing can go on: say why and end the machine.
fn give_up(why: &str) -> ! {
    println!("caiman-init: FAILED {why}");
    end(1)
}

fn end(code: i32) -> ! {
    println!("caiman-init: ending code={code} uptime={}", uptime());
    unsafe {
        libc::sync();
        libc::reboot(libc::LINUX_REBOOT_CMD_RESTART);
    }
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}

fn c(s: &str) -> CString {
    CString::new(s).unwrap_or_else(|_| give_up("a path with a zero byte in it"))
}

fn mount(source: &str, target: &str, kind: &str, flags: libc::c_ulong) -> std::io::Result<()> {
    let _ = std::fs::create_dir_all(target);
    let (s, t, k) = (c(source), c(target), c(kind));
    match unsafe { libc::mount(s.as_ptr(), t.as_ptr(), k.as_ptr(), flags, std::ptr::null()) } {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

/// The loopback interface, up: programs that talk to themselves need it.
fn loopback_up() {
    unsafe {
        let sock = libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0);
        if sock < 0 {
            return;
        }
        let mut req: libc::ifreq = std::mem::zeroed();
        for (to, from) in req.ifr_name.iter_mut().zip(b"lo\0") {
            *to = *from as libc::c_char;
        }
        if libc::ioctl(sock, libc::SIOCGIFFLAGS as _, &mut req) == 0 {
            req.ifr_ifru.ifru_flags |= libc::IFF_UP as libc::c_short;
            libc::ioctl(sock, libc::SIOCSIFFLAGS as _, &req);
        }
        libc::close(sock);
    }
}

/// `user[:group]` of the image, as numbers: either given as numbers or
/// looked up in the image's own /etc/passwd and /etc/group.
fn who(user: &str) -> (u32, u32) {
    if user.is_empty() {
        return (0, 0);
    }
    let (name, group) = match user.split_once(':') {
        Some((u, g)) => (u, Some(g)),
        None => (user, None),
    };
    let line_of = |file: &str, name: &str| -> Option<Vec<String>> {
        std::fs::read_to_string(file).ok()?.lines().map(|l| l.split(':').map(str::to_owned).collect::<Vec<_>>()).find(|f| f.first().map(String::as_str) == Some(name))
    };
    let (uid, own_gid) = match name.parse::<u32>() {
        Ok(uid) => (uid, 0),
        Err(_) => match line_of("/etc/passwd", name) {
            Some(f) => (f.get(2).and_then(|v| v.parse().ok()).unwrap_or(0), f.get(3).and_then(|v| v.parse().ok()).unwrap_or(0)),
            None => give_up(&format!("the image asks for user {name}, which its /etc/passwd does not have")),
        },
    };
    let gid = match group {
        None => own_gid,
        Some(g) => match g.parse::<u32>() {
            Ok(gid) => gid,
            Err(_) => line_of("/etc/group", g).and_then(|f| f.get(2).and_then(|v| v.parse().ok())).unwrap_or_else(|| give_up(&format!("the image asks for group {g}, which its /etc/group does not have"))),
        },
    };
    (uid, gid)
}

fn main() {
    for (kind, at) in [("devtmpfs", "/dev"), ("proc", "/proc"), ("sysfs", "/sys")] {
        if let Err(e) = mount(kind, at, kind, 0) {
            println!("caiman-init: {at} not mounted: {e}");
        }
    }
    say("up");

    // The disk shows up when its driver has looked: a moment after us.
    let disk = std::env::var("caiman.disk").unwrap_or_else(|_| "/dev/vda".into());
    let since = Instant::now();
    while !std::path::Path::new(&disk).exists() {
        if since.elapsed() > Duration::from_secs(10) {
            give_up(&format!("{disk} did not show up in 10 s"));
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    if let Err(e) = mount(&disk, "/root", "ext4", 0) {
        give_up(&format!("{disk} cannot be mounted: {e}"));
    }
    say("disk mounted");

    let config: Config = match std::fs::read("/root/.caiman/config.json") {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| give_up(&format!("/.caiman/config.json cannot be read: {e}"))),
        Err(e) => give_up(&format!("the disk has no /.caiman/config.json: {e}")),
    };
    if config.args.is_empty() {
        give_up("the image names nothing to run");
    }

    // The kernel's own address setup (ip= on the command line) has done
    // the card. A word like nameserver=1.1.1.1 there is not the kernel's:
    // it reaches us as a variable.
    if let Ok(server) = std::env::var("nameserver") {
        let _ = std::fs::remove_file("/root/etc/resolv.conf");
        let _ = std::fs::write("/root/etc/resolv.conf", format!("nameserver {server}\n"));
    }
    loopback_up();
    let name = c("worker");
    unsafe { libc::sethostname(name.as_ptr(), 6) };

    // The disk becomes the root: what is mounted moves with it.
    for at in ["/dev", "/proc", "/sys"] {
        let (from, to) = (c(at), c(&format!("/root{at}")));
        let _ = std::fs::create_dir_all(format!("/root{at}"));
        if unsafe { libc::mount(from.as_ptr(), to.as_ptr(), std::ptr::null(), libc::MS_MOVE, std::ptr::null()) } != 0 {
            println!("caiman-init: {at} not moved: {}", std::io::Error::last_os_error());
        }
    }
    let (root, slash, dot) = (c("/root"), c("/"), c("."));
    unsafe {
        if libc::chdir(root.as_ptr()) != 0 || libc::mount(dot.as_ptr(), slash.as_ptr(), std::ptr::null(), libc::MS_MOVE, std::ptr::null()) != 0 || libc::chroot(dot.as_ptr()) != 0 || libc::chdir(slash.as_ptr()) != 0 {
            give_up(&format!("the disk cannot be made the root: {}", std::io::Error::last_os_error()));
        }
    }
    for (kind, at, flags) in [("devpts", "/dev/pts", 0), ("tmpfs", "/dev/shm", libc::MS_NOSUID | libc::MS_NODEV), ("tmpfs", "/run", libc::MS_NOSUID | libc::MS_NODEV)] {
        let _ = mount(kind, at, kind, flags);
    }

    let (uid, gid) = who(&config.user);
    let mut command = Command::new(&config.args[0]);
    command.args(&config.args[1..]).env_clear();
    let mut path = None;
    for pair in &config.env {
        if let Some((k, v)) = pair.split_once('=') {
            command.env(k, v);
            if k == "PATH" {
                path = Some(v.to_owned());
            }
        }
    }
    // The program is looked for along the image's PATH, not ours.
    std::env::set_var("PATH", path.unwrap_or_else(|| "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".into()));
    command.env("PATH", std::env::var("PATH").unwrap_or_default());
    command.current_dir(if config.workdir.is_empty() { "/" } else { &config.workdir });
    command.uid(uid).gid(gid);
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let child = match command.spawn() {
        Ok(child) => child.id() as libc::pid_t,
        Err(e) => give_up(&format!("{} cannot be started: {e}", config.args[0])),
    };
    say(&format!("started {} pid={child}", config.args[0]));

    // Every process whose parent dies becomes ours: all are waited for,
    // and the machine ends when the one we started does.
    loop {
        let mut status = 0;
        let pid = unsafe { libc::waitpid(-1, &mut status, 0) };
        if pid == child {
            let code = if libc::WIFEXITED(status) { libc::WEXITSTATUS(status) } else { 128 + libc::WTERMSIG(status) };
            end(code);
        }
        if pid < 0 {
            end(1);
        }
    }
}
