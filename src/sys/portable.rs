//! The macOS and Windows collectors.
//!
//! Neither platform has `/proc` or `/sys`, so the same [`Static`] and
//! [`Dynamic`] values are filled from `sysinfo`, plus a few native calls for
//! what it does not cover: the battery, display modes, thread counts and the
//! locale. As on Linux, nothing here shells out after startup.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::net::IpAddr;
use std::time::Instant;

use sysinfo::{
    Components, CpuRefreshKind, DiskRefreshKind, Disks, Networks, Pid, ProcessRefreshKind,
    ProcessStatus, ProcessesToUpdate, Product, RefreshKind, System, UpdateKind,
};

use super::{
    battery, cpu, desktop, disk, disk_io, env, gpu, host, mem, net, os, packages, procs, temp,
    Dynamic, Static,
};
use crate::config::model::{Config, Disks as DiskCfg, Network as NetCfg};

/// Shells and multiplexers, skipped when walking up to the terminal.
const SHELLS: [&str; 15] = [
    "pwsh",
    "powershell",
    "cmd",
    "nu",
    "bash",
    "zsh",
    "fish",
    "sh",
    "dash",
    "ksh",
    "tcsh",
    "elvish",
    "xonsh",
    "tmux",
    "screen",
];

/// Terminal emulators that only exist on these platforms, by process name.
const TERMINALS: [&str; 7] = [
    "windowsterminal",
    "mintty",
    "conemu64",
    "conemu",
    "terminal",
    "iterm2",
    "code",
];

pub fn collect_static() -> Static {
    let mut sys = System::new_with_specifics(
        RefreshKind::nothing().with_cpu(CpuRefreshKind::nothing().with_frequency()),
    );
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    let ancestors = ancestors(&sys);
    let build: u32 = System::kernel_version()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);

    let (de, wm) = if cfg!(target_os = "macos") {
        ("Aqua", "Quartz Compositor")
    } else if build >= 22000 {
        ("Fluent", "Desktop Window Manager")
    } else {
        ("Metro", "Desktop Window Manager")
    };

    let os_name = macos_release_name(
        System::long_os_version().unwrap_or_else(|| std::env::consts::OS.to_string()),
    );

    Static {
        distro_id: logo_id(build).to_string(),
        os_name: format!("{os_name} {}", std::env::consts::ARCH),
        kernel: kernel(),
        hostname: System::host_name().unwrap_or_else(|| "localhost".to_string()),
        username: os::username(),
        host_model: host_model(),
        cpu: cpu_info(&sys),
        gpus: gpus(),
        shell: shell(&ancestors),
        terminal: terminal(&ancestors),
        de: de.to_string(),
        wm: wm.to_string(),
        resolution: resolution(),
        locale: locale(),
        packages: packages::summary(),
        init: if cfg!(target_os = "macos") {
            "launchd".to_string()
        } else {
            String::new()
        },
    }
}

/// Adds the release name sysinfo's table does not know yet.
fn macos_release_name(name: String) -> String {
    let Some(version) = name.strip_prefix("macOS ") else {
        return name;
    };
    let release = match version.split('.').next() {
        Some("26") => "Tahoe",
        _ => return name,
    };
    if name.contains(release) {
        name
    } else {
        format!("{name} {release}")
    }
}

/// Windows 11 kept the NT 10 version number; only its build tells it apart.
fn logo_id(build: u32) -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if build >= 22000 {
        "windows_11"
    } else {
        "windows_8"
    }
}

/// `Darwin 24.1.0` or `NT 10.0.26100`.
fn kernel() -> String {
    let version = System::kernel_version().unwrap_or_else(|| "unknown".to_string());
    if cfg!(target_os = "macos") {
        format!("Darwin {version}")
    } else {
        format!("NT 10.0.{version}")
    }
}

/// `Apple Inc. Mac14,2`, or the SMBIOS vendor and product on a PC.
fn host_model() -> String {
    let name = Product::name().and_then(|v| host::meaningful(&v));
    let vendor = Product::vendor_name().and_then(|v| host::meaningful(&v));
    match (vendor, name) {
        (Some(vendor), Some(name)) if !name.contains(&vendor) => format!("{vendor} {name}"),
        (_, Some(name)) => name,
        (Some(vendor), None) => vendor,
        (None, None) => "Unknown".to_string(),
    }
}

fn cpu_info(sys: &System) -> cpu::CpuInfo {
    let cpus = sys.cpus();
    let threads = cpus.len().max(1);
    let model = cpus
        .first()
        .map(|c| c.brand().to_string())
        .filter(|m| !m.trim().is_empty())
        // sysinfo reads the brand through cpuid, which ARM does not have;
        // Windows keeps the name in the registry instead.
        .or_else(|| {
            let key = r"HKLM\HARDWARE\DESCRIPTION\System\CentralProcessor\0";
            let out = super::run("reg", &["query", key, "/v", "ProcessorNameString"])?;
            super::reg_values(&out, "ProcessorNameString")
                .into_iter()
                .next()
        })
        .map(|m| cpu::tidy_model(&m))
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| "Unknown CPU".to_string());
    cpu::CpuInfo {
        model,
        cores: System::physical_core_count().unwrap_or(threads),
        threads,
        max_mhz: cpus
            .iter()
            .map(|c| c.frequency())
            .max()
            .filter(|f| *f > 0)
            .map(|f| f as f64),
    }
}

/// Process names from the parent upwards, lowercased and without `.exe`.
fn ancestors(sys: &System) -> Vec<String> {
    let mut out = Vec::new();
    let mut next = sys
        .process(Pid::from_u32(std::process::id()))
        .and_then(|p| p.parent());
    // Bounded, because Windows reuses pids and a stale parent can loop.
    while let Some(process) = next.and_then(|pid| sys.process(pid)) {
        if out.len() >= 12 {
            break;
        }
        out.push(plain_name(process.name()));
        next = process.parent();
    }
    out
}

fn plain_name(name: &OsStr) -> String {
    let name = name.to_string_lossy().to_ascii_lowercase();
    match name.strip_suffix(".exe") {
        Some(stem) => stem.to_string(),
        None => name,
    }
}

/// `$SHELL` where it is set (macOS, Git Bash), else the nearest shell above us.
fn shell(ancestors: &[String]) -> String {
    let login = desktop::shell();
    if login != "unknown" {
        return login;
    }
    ancestors
        .iter()
        .find(|name| SHELLS.contains(&name.as_str()))
        .cloned()
        .unwrap_or(login)
}

fn terminal(ancestors: &[String]) -> String {
    if let Some(program) = env("TERM_PROGRAM") {
        return match program.as_str() {
            "Apple_Terminal" => "Terminal".to_string(),
            "iTerm.app" => "iTerm2".to_string(),
            "vscode" => "VS Code".to_string(),
            _ => program,
        };
    }
    if env("WT_SESSION").is_some() {
        return "Windows Terminal".to_string();
    }
    if let Some(name) = ancestors.iter().find(|name| {
        TERMINALS.contains(&name.as_str()) || desktop::TERMINALS.contains(&name.as_str())
    }) {
        return match name.as_str() {
            "windowsterminal" => "Windows Terminal".to_string(),
            "conemu64" => "ConEmu".to_string(),
            "code" => "VS Code".to_string(),
            "terminal" => "Terminal".to_string(),
            other => desktop::tidy_terminal(other),
        };
    }
    if cfg!(windows) {
        // A classic console host is not an ancestor; it attaches instead.
        "Windows Console".to_string()
    } else {
        env("TERM").unwrap_or_else(|| "unknown".to_string())
    }
}

fn gpus() -> Vec<gpu::Gpu> {
    if cfg!(target_os = "macos") {
        // Apple Silicon names the GPU on the accelerator, Intel Macs on the
        // PCI display device.
        let mut text = super::run("ioreg", &["-rd1", "-c", "IOAccelerator"]).unwrap_or_default();
        text += &super::run("ioreg", &["-rd1", "-c", "IOPCIDevice"]).unwrap_or_default();
        gpu::parse_ioreg(&text)
    } else {
        let key =
            r"HKLM\SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";
        gpu::parse_reg_query(
            &super::run("reg", &["query", key, "/s", "/v", "DriverDesc"]).unwrap_or_default(),
        )
    }
}

#[cfg(target_os = "macos")]
fn resolution() -> String {
    use std::ffi::c_void;

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGGetActiveDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
        fn CGDisplayCopyDisplayMode(display: u32) -> *mut c_void;
        fn CGDisplayModeGetPixelWidth(mode: *mut c_void) -> usize;
        fn CGDisplayModeGetPixelHeight(mode: *mut c_void) -> usize;
        fn CGDisplayModeRelease(mode: *mut c_void);
    }

    let mut ids = [0u32; 16];
    let mut count = 0u32;
    // SAFETY: the buffer holds `max` ids and the call reports how many it wrote.
    if unsafe { CGGetActiveDisplayList(16, ids.as_mut_ptr(), &mut count) } != 0 {
        return String::new();
    }
    let mut modes: Vec<String> = Vec::new();
    for &id in ids.iter().take(count as usize) {
        // SAFETY: a copied mode is checked for null and released exactly once.
        let mode = unsafe { CGDisplayCopyDisplayMode(id) };
        if mode.is_null() {
            continue;
        }
        let (w, h) = unsafe {
            let size = (
                CGDisplayModeGetPixelWidth(mode),
                CGDisplayModeGetPixelHeight(mode),
            );
            CGDisplayModeRelease(mode);
            size
        };
        let mode = format!("{w}x{h}");
        if !modes.contains(&mode) {
            modes.push(mode);
        }
    }
    modes.join(", ")
}

#[cfg(windows)]
fn resolution() -> String {
    use windows_sys::Win32::Graphics::Gdi::{
        EnumDisplayDevicesW, EnumDisplaySettingsW, DEVMODEW, DISPLAY_DEVICEW,
        DISPLAY_DEVICE_ACTIVE, ENUM_CURRENT_SETTINGS,
    };

    let mut modes: Vec<String> = Vec::new();
    for index in 0..16 {
        // SAFETY: both structs are plain data, sized before each call.
        let mut device: DISPLAY_DEVICEW = unsafe { std::mem::zeroed() };
        device.cb = std::mem::size_of::<DISPLAY_DEVICEW>() as u32;
        if unsafe { EnumDisplayDevicesW(std::ptr::null(), index, &mut device, 0) } == 0 {
            break;
        }
        if device.StateFlags & DISPLAY_DEVICE_ACTIVE == 0 {
            continue;
        }
        let mut mode: DEVMODEW = unsafe { std::mem::zeroed() };
        mode.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
        if unsafe {
            EnumDisplaySettingsW(device.DeviceName.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode)
        } == 0
        {
            continue;
        }
        let mode = format!("{}x{}", mode.dmPelsWidth, mode.dmPelsHeight);
        if !modes.contains(&mode) {
            modes.push(mode);
        }
    }
    modes.join(", ")
}

/// The shell's locale where one is exported, else the user's Windows locale.
fn locale() -> String {
    let from_env = os::locale();
    #[cfg(windows)]
    if from_env == "C" {
        use windows_sys::Win32::Globalization::GetUserDefaultLocaleName;
        let mut buf = [0u16; 85];
        // SAFETY: the length passed is the buffer's; the return counts the NUL.
        let n = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
        if n > 1 {
            return String::from_utf16_lossy(&buf[..n as usize - 1]);
        }
    }
    from_env
}

/// Produces [`Dynamic`] snapshots from `sysinfo`, which keeps the previous
/// counters itself; only the interval has to be tracked here.
pub struct Sampler {
    sys: System,
    disks: Disks,
    nets: Networks,
    components: Components,
    last: Option<Instant>,
}

impl Sampler {
    pub fn new() -> Self {
        Self {
            sys: System::new(),
            disks: Disks::new_with_refreshed_list_specifics(disk_refresh()),
            nets: Networks::new_with_refreshed_list(),
            components: Components::new_with_refreshed_list(),
            last: None,
        }
    }

    /// Takes a reading. As on Linux, the first one has no rates yet.
    pub fn sample(&mut self, cfg: &Config) -> Dynamic {
        let now = Instant::now();
        let elapsed = self
            .last
            .map(|t| now.duration_since(t).as_secs_f64())
            .unwrap_or(0.0);
        self.last = Some(now);

        self.sys.refresh_cpu_all();
        self.sys.refresh_memory();
        self.sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing()
                .with_cpu()
                .with_memory()
                .with_cmd(UpdateKind::OnlyIfNotSet)
                .with_user(UpdateKind::OnlyIfNotSet),
        );
        self.disks.refresh_specifics(true, disk_refresh());
        self.nets.refresh(true);
        self.components.refresh(true);

        let (disks, disk_io) = disks(&self.disks, &cfg.disks, elapsed);
        let nets = interfaces(&self.nets, &cfg.network, elapsed);
        // sysinfo's first reading has no interval behind it, so like the
        // Linux sampler the first sample reports no CPU use at all.
        let measured = elapsed > 0.0;
        let (procs, proc_total, thread_total) = processes(&self.sys, &cfg.processes, measured);
        let load = System::load_average();

        Dynamic {
            uptime: System::uptime(),
            cpu: cpu_usage(&self.sys, measured),
            mem: memory(&self.sys),
            disks,
            disk_io,
            local_ip: net::local_ip(&nets),
            local_ipv6: net::local_ipv6(&nets),
            nets,
            battery: platform_battery(),
            temps: sensors(&self.components),
            // No vendor-neutral GPU telemetry outside Linux's DRM sysfs.
            gpus: Vec::new(),
            load: [load.one, load.five, load.fifteen],
            procs,
            proc_total,
            thread_total,
            // shortcut: no session count off Linux; read utmpx (macOS) or
            // WTSEnumerateSessions (Windows) if multi-user hosts need it.
            users: 1,
        }
    }
}

impl Default for Sampler {
    fn default() -> Self {
        Self::new()
    }
}

fn disk_refresh() -> DiskRefreshKind {
    DiskRefreshKind::nothing().with_storage().with_io_usage()
}

fn cpu_usage(sys: &System, measured: bool) -> cpu::CpuUsage {
    let percent = |value: f32| {
        if measured {
            (value as f64).clamp(0.0, 100.0)
        } else {
            0.0
        }
    };
    let cpus = sys.cpus();
    let clocks: Vec<f64> = cpus
        .iter()
        .map(|c| c.frequency() as f64)
        .filter(|f| *f > 0.0)
        .collect();
    cpu::CpuUsage {
        total: percent(sys.global_cpu_usage()),
        per_core: cpus.iter().map(|c| percent(c.cpu_usage())).collect(),
        freq_mhz: (!clocks.is_empty()).then(|| clocks.iter().sum::<f64>() / clocks.len() as f64),
    }
}

fn memory(sys: &System) -> mem::Memory {
    let total = sys.total_memory();
    let available = sys.available_memory().min(total);
    mem::Memory {
        total,
        used: total - available,
        available,
        cached: 0,
        swap_total: sys.total_swap(),
        swap_used: sys.used_swap(),
    }
}

/// Whether a volume is shown, by the same rules as the Linux mount filter.
fn wanted_disk(mount: &str, fstype: &str, total: u64, cfg: &DiskCfg) -> bool {
    if !cfg.mounts.is_empty() {
        return cfg.mounts.iter().any(|m| m == mount);
    }
    // macOS splits the system across APFS volumes that share one container;
    // `/` already reports the container's usage.
    total >= cfg.min_size_mib.saturating_mul(1024 * 1024)
        && !cfg.hide_types.iter().any(|t| t == fstype)
        && !mount.starts_with("/System/Volumes/")
        && !mount.starts_with("/private/var/vm")
}

fn disks(list: &Disks, cfg: &DiskCfg, elapsed: f64) -> (Vec<disk::Disk>, Vec<disk_io::DeviceIo>) {
    let mut out = Vec::new();
    let mut io: Vec<disk_io::DeviceIo> = Vec::new();
    let mut seen = HashSet::new();
    let rate = |bytes: u64| {
        if elapsed > 0.0 {
            bytes as f64 / elapsed
        } else {
            0.0
        }
    };

    for d in list.list() {
        let mount = d.mount_point().to_string_lossy().into_owned();
        let fstype = d.file_system().to_string_lossy().into_owned();
        let total = d.total_space();
        if total == 0 || !wanted_disk(&mount, &fstype, total, cfg) || !seen.insert(mount.clone()) {
            continue;
        }
        let device = Some(d.name().to_string_lossy().into_owned())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| mount.clone());
        let available = d.available_space().min(total);

        let usage = d.usage();
        if !io.iter().any(|known| known.name == device) {
            io.push(disk_io::DeviceIo {
                name: device.clone(),
                read_bytes: usage.total_read_bytes,
                write_bytes: usage.total_written_bytes,
                read_rate: rate(usage.read_bytes),
                write_rate: rate(usage.written_bytes),
            });
        }
        out.push(disk::Disk {
            device,
            mount,
            fstype,
            total,
            used: total - available,
            available,
        });
    }

    // Root first, then by mount point; on Windows that puts C:\ ahead.
    out.sort_by(|a, b| {
        (a.mount != "/")
            .cmp(&(b.mount != "/"))
            .then(a.mount.cmp(&b.mount))
    });
    io.sort_by(|a, b| a.name.cmp(&b.name));
    (out, io)
}

fn interfaces(list: &Networks, cfg: &NetCfg, elapsed: f64) -> Vec<net::Interface> {
    let rate = |bytes: u64| {
        if elapsed > 0.0 {
            bytes as f64 / elapsed
        } else {
            0.0
        }
    };
    let mut out = Vec::new();

    for (name, data) in list.list() {
        let addrs: Vec<IpAddr> = data.ip_networks().iter().map(|n| n.addr).collect();
        let is_loopback = name == "lo0" || addrs.iter().any(IpAddr::is_loopback);
        if !net::wanted(name, is_loopback, cfg) {
            continue;
        }
        // sysinfo has no link state; an address is the best sign of life.
        let up = !addrs.is_empty();
        if cfg.interfaces.is_empty() && !up {
            continue;
        }
        let v6: Vec<_> = addrs
            .iter()
            .filter_map(|a| match a {
                IpAddr::V6(v6) => Some(*v6),
                IpAddr::V4(_) => None,
            })
            .collect();
        out.push(net::Interface {
            name: name.clone(),
            rx_bytes: data.total_received(),
            tx_bytes: data.total_transmitted(),
            rx_rate: rate(data.received()),
            tx_rate: rate(data.transmitted()),
            state: if up { "up" } else { "down" }.to_string(),
            ipv4: addrs.iter().find_map(|a| match a {
                IpAddr::V4(v4) => Some(v4.to_string()),
                IpAddr::V6(_) => None,
            }),
            ipv6: v6
                .iter()
                .find(|a| !a.is_unicast_link_local())
                .or(v6.first())
                .map(ToString::to_string),
            is_loopback,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn sensors(list: &Components) -> Vec<temp::Sensor> {
    let mut out: Vec<temp::Sensor> = list
        .list()
        .iter()
        .filter_map(|c| {
            let celsius = c.temperature()? as f64;
            // Disconnected sensors read as absurd values, as on Linux.
            (-50.0..=150.0).contains(&celsius).then(|| temp::Sensor {
                chip: String::new(),
                label: c.label().to_string(),
                celsius,
            })
        })
        .collect();
    out.sort_by(|a, b| a.label.cmp(&b.label));
    out
}

fn state_char(status: ProcessStatus) -> char {
    match status {
        ProcessStatus::Run => 'R',
        ProcessStatus::Sleep => 'S',
        ProcessStatus::Idle => 'I',
        ProcessStatus::Stop => 'T',
        ProcessStatus::Zombie => 'Z',
        ProcessStatus::UninterruptibleDiskSleep => 'D',
        _ => '?',
    }
}

/// The process table, the number of processes and their thread total.
fn processes(
    sys: &System,
    cfg: &crate::config::model::Processes,
    measured: bool,
) -> (Vec<procs::Process>, usize, usize) {
    let me = sys
        .process(Pid::from_u32(std::process::id()))
        .and_then(|p| p.user_id());
    let threads = thread_counts(sys);
    let mut out = Vec::new();

    for (pid, p) in sys.processes() {
        let pid = pid.as_u32();
        // The idle "process" and the kernel's own (System on Windows).
        let kernel = pid == 0 || (cfg!(windows) && pid == 4);
        if cfg.hide_kthreads && kernel {
            continue;
        }
        let user = p.user_id();
        if cfg.only_mine && user != me {
            continue;
        }
        let command = p
            .cmd()
            .iter()
            .map(|arg| arg.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ");
        out.push(procs::Process {
            pid: pid as i32,
            ppid: p.parent().map_or(0, |pp| pp.as_u32() as i32),
            name: p.name().to_string_lossy().into_owned(),
            command,
            state: state_char(p.status()),
            cpu: if measured {
                (p.cpu_usage() as f64).max(0.0)
            } else {
                0.0
            },
            memory: p.memory(),
            threads: threads.get(&pid).copied().unwrap_or(0),
            uid: user.map_or(0, uid_number),
        });
    }

    let total = sys.processes().len();
    let thread_total = threads.values().sum::<u64>() as usize;
    procs::sort(&mut out, cfg.sort, cfg.ascending);
    (out, total, thread_total)
}

#[cfg(unix)]
fn uid_number(uid: &sysinfo::Uid) -> u32 {
    **uid
}

/// Windows users are SIDs, with no number to show.
#[cfg(windows)]
fn uid_number(_: &sysinfo::Uid) -> u32 {
    0
}

/// Threads per pid. macOS answers per process, and only for processes the
/// user may inspect, so others count as zero.
#[cfg(target_os = "macos")]
fn thread_counts(sys: &System) -> HashMap<u32, u64> {
    sys.processes()
        .keys()
        .filter_map(|pid| {
            let pid = pid.as_u32();
            let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
            let size = std::mem::size_of::<libc::proc_taskinfo>() as i32;
            // SAFETY: the buffer is a proc_taskinfo of exactly `size` bytes.
            let n = unsafe {
                libc::proc_pidinfo(
                    pid as i32,
                    libc::PROC_PIDTASKINFO,
                    0,
                    (&mut info as *mut libc::proc_taskinfo).cast(),
                    size,
                )
            };
            (n == size).then_some((pid, info.pti_threadnum as u64))
        })
        .collect()
}

/// Threads per pid, from one ToolHelp snapshot of every process.
#[cfg(windows)]
fn thread_counts(_: &System) -> HashMap<u32, u64> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };

    let mut out = HashMap::new();
    // SAFETY: the snapshot handle is checked and closed exactly once, and the
    // entry is sized before the first call as the API requires.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return out;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snapshot, &mut entry) != 0;
        while ok {
            out.insert(entry.th32ProcessID, entry.cntThreads as u64);
            ok = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
    }
    out
}

/// The internal battery, from the `AppleSmartBattery` IOKit node.
#[cfg(target_os = "macos")]
fn platform_battery() -> Option<battery::Battery> {
    use objc2_core_foundation::{CFBoolean, CFNumber, CFRetained, CFString};
    use objc2_io_kit::{
        kIOMainPortDefault, IOObjectRelease, IORegistryEntryCreateCFProperty,
        IOServiceGetMatchingService, IOServiceMatching,
    };

    // SAFETY: the matching dictionary is consumed by the lookup (a mutable
    // dictionary is a dictionary), and the service it returns is released
    // exactly once below.
    let service = unsafe {
        IOServiceGetMatchingService(
            kIOMainPortDefault,
            IOServiceMatching(c"AppleSmartBattery".as_ptr()).map(|d| CFRetained::cast_unchecked(d)),
        )
    };
    if service == 0 {
        return None;
    }
    let property = |key: &str| {
        // SAFETY: the service is live until the release below.
        unsafe { IORegistryEntryCreateCFProperty(service, Some(&CFString::from_str(key)), None, 0) }
    };
    let number = |key: &str| {
        property(key)?
            .downcast_ref::<CFNumber>()
            .and_then(|n| n.as_i64())
    };
    let flag = |key: &str| {
        property(key)
            .and_then(|v| v.downcast_ref::<CFBoolean>().map(|b| b.as_bool()))
            .unwrap_or(false)
    };

    let current = number("CurrentCapacity");
    let max = number("MaxCapacity");
    let status = if flag("FullyCharged") {
        "Full"
    } else if flag("IsCharging") {
        "Charging"
    } else if flag("ExternalConnected") {
        "Not charging"
    } else {
        "Discharging"
    };
    // Amperage is signed mA, Voltage mV.
    let watts = number("Amperage")
        .zip(number("Voltage"))
        .map(|(ma, mv)| (ma * mv).unsigned_abs() as f64 / 1_000_000.0);
    let health = number("AppleRawMaxCapacity")
        .or_else(|| number("NominalChargeCapacity"))
        .zip(number("DesignCapacity"))
        .filter(|(_, design)| *design > 0)
        .map(|(full, design)| full as f64 / design as f64 * 100.0);

    // Released once, after every property above has been read.
    IOObjectRelease(service);

    let (current, max) = current.zip(max).filter(|(_, max)| *max > 0)?;
    Some(battery::Battery {
        name: "InternalBattery".to_string(),
        percent: (current as f64 / max as f64 * 100.0).clamp(0.0, 100.0),
        status: status.to_string(),
        watts,
        health,
    })
}

/// The battery as the power manager summarises it; no rate or health.
#[cfg(windows)]
fn platform_battery() -> Option<battery::Battery> {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};

    // SAFETY: plain data the call fills in.
    let mut power: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
    if unsafe { GetSystemPowerStatus(&mut power) } == 0 {
        return None;
    }
    // 128 means no system battery, 255 that the state is unknown.
    if power.BatteryFlag & 128 != 0 || power.BatteryFlag == 255 || power.BatteryLifePercent > 100 {
        return None;
    }
    let status = if power.BatteryFlag & 8 != 0 {
        "Charging"
    } else if power.ACLineStatus == 1 && power.BatteryLifePercent == 100 {
        "Full"
    } else if power.ACLineStatus == 1 {
        "Not charging"
    } else {
        "Discharging"
    };
    Some(battery::Battery {
        name: "Battery".to_string(),
        percent: power.BatteryLifePercent as f64,
        status: status.to_string(),
        watts: None,
        health: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logo_ids_exist() {
        for build in [19045, 22631] {
            assert!(crate::logo::find(logo_id(build)).is_some());
        }
    }

    #[test]
    fn new_macos_releases_get_their_name() {
        assert_eq!(
            macos_release_name("macOS 26.7.2".into()),
            "macOS 26.7.2 Tahoe"
        );
        assert_eq!(
            macos_release_name("macOS 26.1 Tahoe".into()),
            "macOS 26.1 Tahoe"
        );
        assert_eq!(
            macos_release_name("macOS 15.8.3 Sequoia".into()),
            "macOS 15.8.3 Sequoia"
        );
        assert_eq!(
            macos_release_name("Windows 11 Pro".into()),
            "Windows 11 Pro"
        );
    }

    #[test]
    fn exe_suffixes_and_case_are_dropped() {
        assert_eq!(
            plain_name(OsStr::new("WindowsTerminal.exe")),
            "windowsterminal"
        );
        assert_eq!(plain_name(OsStr::new("zsh")), "zsh");
    }

    #[test]
    fn macos_system_volumes_are_hidden() {
        let cfg = DiskCfg::default();
        let big = 100 << 30;
        assert!(wanted_disk("/", "apfs", big, &cfg));
        assert!(wanted_disk(r"C:\", "NTFS", big, &cfg));
        assert!(!wanted_disk("/System/Volumes/Data", "apfs", big, &cfg));
        assert!(!wanted_disk("/", "apfs", 1, &cfg));
    }

    #[test]
    fn static_facts_are_collected() {
        let s = collect_static();
        assert!(!s.os_name.is_empty());
        assert!(!s.hostname.is_empty());
        assert!(s.cpu.threads >= 1);
        assert!(crate::logo::find(&s.distro_id).is_some());
    }

    #[test]
    fn a_second_sample_has_processes_and_disks() {
        let cfg = Config::default();
        let mut sampler = Sampler::new();
        let _ = sampler.sample(&cfg);
        let d = sampler.sample(&cfg);
        assert!(d.proc_total > 0);
        assert!(!d.procs.is_empty());
        assert!(!d.disks.is_empty(), "the system volume should be listed");
        assert!(d.mem.total > 0 && d.mem.used <= d.mem.total);
        assert_eq!(d.cpu.per_core.len(), sampler.sys.cpus().len());
    }
}
