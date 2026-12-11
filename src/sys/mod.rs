//! Reading the machine's state out of `/proc`, `/sys` and a few libc calls.
//!
//! Nothing here shells out on the hot path. Facts that cannot change while the
//! program runs are collected once into [`Static`]; everything else is
//! re-read each tick into [`Dynamic`] by a [`Sampler`], which keeps the
//! previous reading so it can turn counters into rates.
//!
//! That is the Linux story. macOS and Windows have no `/proc`, so
//! [`portable`] fills the same structures from `sysinfo` and a few native
//! calls; the Linux readers still compile there but sit unused.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

pub mod battery;
pub mod cpu;
pub mod desktop;
pub mod disk;
pub mod disk_io;
pub mod gpu;
pub mod host;
pub mod mem;
pub mod net;
pub mod os;
pub mod packages;
#[cfg(not(target_os = "linux"))]
mod portable;
pub mod procs;
pub mod temp;
pub mod time;

use std::fs;
use std::path::Path;
use std::time::Instant;

use crate::config::model::{Disks as DiskCfg, Network as NetCfg};

/// Facts that are read once at startup.
#[derive(Debug, Clone, Default)]
pub struct Static {
    /// The id used to pick a logo, e.g. `arch`.
    pub distro_id: String,
    pub os_name: String,
    pub kernel: String,
    pub hostname: String,
    pub username: String,
    pub host_model: String,
    pub cpu: cpu::CpuInfo,
    pub gpus: Vec<gpu::Gpu>,
    pub shell: String,
    pub terminal: String,
    pub de: String,
    pub wm: String,
    pub resolution: String,
    pub locale: String,
    pub packages: String,
    pub init: String,
}

impl Static {
    /// Collects everything that does not change while the program runs.
    #[cfg(not(target_os = "linux"))]
    pub fn collect() -> Self {
        portable::collect_static()
    }

    /// Collects everything that does not change while the program runs.
    #[cfg(target_os = "linux")]
    pub fn collect() -> Self {
        let release = os::Release::load();
        let env = desktop::Environment::detect();

        Self {
            distro_id: release.logo_id(),
            os_name: release.pretty_name(),
            kernel: os::kernel(),
            hostname: os::hostname(),
            username: os::username(),
            host_model: host::model(),
            cpu: cpu::CpuInfo::load(),
            gpus: gpu::list(),
            shell: env.shell,
            terminal: env.terminal,
            de: env.de,
            wm: env.wm,
            resolution: desktop::resolution(),
            locale: os::locale(),
            packages: packages::summary(),
            init: os::init_system(),
        }
    }
}

/// Everything re-read on each tick.
#[derive(Debug, Clone, Default)]
pub struct Dynamic {
    pub uptime: u64,
    pub cpu: cpu::CpuUsage,
    pub mem: mem::Memory,
    pub disks: Vec<disk::Disk>,
    pub disk_io: Vec<disk_io::DeviceIo>,
    pub nets: Vec<net::Interface>,
    pub battery: Option<battery::Battery>,
    pub temps: Vec<temp::Sensor>,
    pub gpus: Vec<gpu::GpuStats>,
    pub load: [f64; 3],
    pub procs: Vec<procs::Process>,
    pub proc_total: usize,
    pub thread_total: usize,
    pub users: usize,
    pub local_ip: String,
    pub local_ipv6: String,
}

impl Dynamic {
    /// The filesystem behind the `disk` meter and info row.
    pub fn primary_disk<'a>(&'a self, cfg: &DiskCfg) -> Option<&'a disk::Disk> {
        self.disks
            .iter()
            .find(|d| d.mount == cfg.primary)
            .or_else(|| self.disks.first())
    }

    /// The interface behind the network graph.
    pub fn primary_net<'a>(&'a self, cfg: &NetCfg) -> Option<&'a net::Interface> {
        if cfg.primary != "auto" {
            return self.nets.iter().find(|n| n.name == cfg.primary);
        }
        // "Busiest" means most bytes moved since boot, which is a stable
        // choice frame to frame, unlike picking on instantaneous rate.
        self.nets
            .iter()
            .max_by_key(|n| n.rx_bytes.saturating_add(n.tx_bytes))
    }

    /// Total receive and transmit rates across the shown interfaces.
    pub fn net_rates(&self) -> (f64, f64) {
        self.nets
            .iter()
            .fold((0.0, 0.0), |(rx, tx), n| (rx + n.rx_rate, tx + n.tx_rate))
    }
}

#[cfg(not(target_os = "linux"))]
pub use portable::Sampler;

/// Produces [`Dynamic`] snapshots, remembering the previous reading so that
/// counters can be turned into per-second rates.
#[cfg(target_os = "linux")]
pub struct Sampler {
    cpu: cpu::Sampler,
    net: net::Sampler,
    disk_io: disk_io::Sampler,
    procs: procs::Sampler,
    last: Option<Instant>,
}

#[cfg(target_os = "linux")]
impl Sampler {
    pub fn new() -> Self {
        Self {
            cpu: cpu::Sampler::new(),
            net: net::Sampler::new(),
            disk_io: disk_io::Sampler::new(),
            procs: procs::Sampler::new(),
            last: None,
        }
    }

    /// Takes a reading.
    ///
    /// The first call has no previous sample to subtract from, so rates and
    /// CPU percentages come back as zero; that resolves itself one tick later.
    pub fn sample(&mut self, cfg: &crate::config::model::Config) -> Dynamic {
        let now = Instant::now();
        let elapsed = self
            .last
            .map(|t| now.duration_since(t).as_secs_f64())
            .unwrap_or(0.0);
        self.last = Some(now);

        let nets = self.net.sample(elapsed, &cfg.network);
        let local_ip = net::local_ip(&nets);
        let local_ipv6 = net::local_ipv6(&nets);

        Dynamic {
            uptime: os::uptime(),
            cpu: self.cpu.sample(),
            mem: mem::Memory::load(),
            disks: disk::list(&cfg.disks),
            disk_io: self.disk_io.sample(elapsed),
            nets,
            battery: battery::load(),
            temps: temp::list(),
            gpus: gpu::stats(),
            load: os::load_average(),
            procs: self.procs.sample(elapsed, &cfg.processes),
            proc_total: self.procs.last_total,
            thread_total: self.procs.last_threads,
            users: os::logged_in_users(),
            local_ip,
            local_ipv6,
        }
    }
}

#[cfg(target_os = "linux")]
impl Default for Sampler {
    fn default() -> Self {
        Self::new()
    }
}

/// Asks a process to exit: `SIGTERM` on Unix, `TerminateProcess` on Windows.
pub fn terminate(pid: i32) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        // SAFETY: kill does not dereference pointers; it reports failure.
        if unsafe { libc::kill(pid, libc::SIGTERM) } == 0 {
            return Ok(());
        }
        Err(std::io::Error::last_os_error())
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, TerminateProcess, PROCESS_TERMINATE,
        };
        // SAFETY: the handle is checked for null and closed exactly once.
        unsafe {
            let handle = OpenProcess(PROCESS_TERMINATE, 0, pid as u32);
            if handle.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let ok = TerminateProcess(handle, 1) != 0;
            let error = std::io::Error::last_os_error();
            CloseHandle(handle);
            if ok {
                Ok(())
            } else {
                Err(error)
            }
        }
    }
}

/// What [`terminate`] sends, for the confirmation prompt and status line.
pub const TERMINATE_SIGNAL: &str = if cfg!(windows) {
    "TerminateProcess"
} else {
    "SIGTERM"
};

// -------------------------------------------------------------- utilities --

/// Reads a file, trimming trailing whitespace. `None` on any error, because
/// every one of these paths is optional on some kernel or container.
pub(crate) fn read_trimmed(path: impl AsRef<Path>) -> Option<String> {
    let s = fs::read_to_string(path).ok()?;
    let s = s.trim();
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

/// Runs a command with a short leash and returns what it printed.
///
/// Anything that fails, is missing, or takes too long gives `None`; this is
/// only ever used at startup, for facts no file or API exposes cheaply.
pub(crate) fn run(program: &str, args: &[&str]) -> Option<String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::Duration;

    let mut child = Command::new(program)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .stdin(Stdio::null())
        .spawn()
        .ok()?;

    // Drain stdout on a thread: a child that fills the pipe would otherwise
    // block forever and only be reaped by the deadline.
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut out = String::new();
        let _ = stdout.read_to_string(&mut out);
        out
    });

    // Poll rather than wait, so a hung tool cannot hang the program.
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    reader.join().ok()
}

/// The `REG_SZ` data of every `name` value in `reg query` output.
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(crate) fn reg_values(text: &str, name: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| {
            let rest = line.trim().strip_prefix(name)?;
            let (_, data) = rest.split_once("REG_SZ")?;
            Some(data.trim().to_string())
        })
        .collect()
}

/// Reads a file containing a single integer.
pub(crate) fn read_u64(path: impl AsRef<Path>) -> Option<u64> {
    read_trimmed(path)?.parse().ok()
}

/// Reads an environment variable, treating empty as unset.
pub(crate) fn env(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.trim().is_empty())
}

/// A percentage of `total`, guarding against a zero denominator.
pub(crate) fn percent(used: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        (used as f64 / total as f64) * 100.0
    }
}

/// Splits a `key: value` line from `/proc`.
pub(crate) fn split_kv(line: &str) -> Option<(&str, &str)> {
    let (k, v) = line.split_once(':')?;
    Some((k.trim(), v.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::model::Config;

    #[test]
    fn percent_handles_zero_total() {
        assert_eq!(percent(0, 0), 0.0);
        assert_eq!(percent(5, 0), 0.0);
        assert_eq!(percent(1, 4), 25.0);
    }

    #[test]
    fn kv_lines_split_on_the_first_colon() {
        assert_eq!(
            split_kv("MemTotal:  32768 kB"),
            Some(("MemTotal", "32768 kB"))
        );
        assert_eq!(
            split_kv("model name : Ryzen: 9"),
            Some(("model name", "Ryzen: 9"))
        );
        assert_eq!(split_kv("no colon here"), None);
    }

    #[test]
    fn missing_files_are_not_errors() {
        assert_eq!(read_trimmed("/definitely/not/here"), None);
        assert_eq!(read_u64("/definitely/not/here"), None);
    }

    #[test]
    fn a_full_sample_succeeds_on_this_machine() {
        let cfg = Config::default();
        let mut s = Sampler::new();
        let _ = s.sample(&cfg);
        let d = s.sample(&cfg);
        assert!(d.uptime > 0, "uptime should be readable");
        assert!(d.mem.total > 0, "memory should be readable");
        assert!(d.cpu.total >= 0.0 && d.cpu.total <= 100.0);
    }
}
