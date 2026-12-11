//! Installed package counts.
//!
//! Counting is done by reading each manager's on-disk database directly. Two
//! managers keep theirs in a format that is not worth reimplementing, so they
//! are queried through their own tool — once, at startup, never on the hot
//! path.

use std::fs;
use std::path::Path;

/// One manager's contribution to the summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Count {
    pub manager: &'static str,
    pub count: usize,
}

/// `1843 (pacman), 12 (flatpak)`, or an empty string when nothing is found.
pub fn summary() -> String {
    summary_of(&list())
}

/// Formatting half of [`summary`], split out so it can be tested directly.
fn summary_of(counts: &[Count]) -> String {
    counts
        .iter()
        .map(|c| format!("{} ({})", c.count, c.manager))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Every manager with at least one package installed, largest first.
pub fn list() -> Vec<Count> {
    let mut out = vec![
        Count {
            manager: "pacman",
            count: pacman(),
        },
        Count {
            manager: "dpkg",
            count: dpkg(),
        },
        Count {
            manager: "rpm",
            count: rpm(),
        },
        Count {
            manager: "apk",
            count: apk(),
        },
        Count {
            manager: "portage",
            count: portage(),
        },
        Count {
            manager: "xbps",
            count: xbps(),
        },
        Count {
            manager: "nix",
            count: nix(),
        },
        Count {
            manager: "flatpak",
            count: flatpak(),
        },
        Count {
            manager: "snap",
            count: snap(),
        },
        Count {
            manager: "brew",
            count: count_dirs("/opt/homebrew/Cellar") + count_dirs("/usr/local/Cellar"),
        },
        Count {
            manager: "brew-cask",
            count: count_dirs("/opt/homebrew/Caskroom") + count_dirs("/usr/local/Caskroom"),
        },
        Count {
            manager: "macports",
            count: count_dirs("/opt/local/var/macports/software"),
        },
        Count {
            manager: "scoop",
            count: scoop(),
        },
        Count {
            manager: "choco",
            count: count_dirs(r"C:\ProgramData\chocolatey\lib"),
        },
    ];
    out.retain(|c| c.count > 0);
    out.sort_by_key(|c| std::cmp::Reverse(c.count));
    out
}

/// Counts the immediate subdirectories of `dir`.
fn count_dirs(dir: impl AsRef<Path>) -> usize {
    fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .count()
        })
        .unwrap_or(0)
}

fn pacman() -> usize {
    count_dirs("/var/lib/pacman/local")
}

/// dpkg's status file lists every known package; only those whose status ends
/// in `installed` are actually present.
fn dpkg() -> usize {
    let Ok(text) = fs::read_to_string("/var/lib/dpkg/status") else {
        return 0;
    };
    text.split("\n\n")
        .filter(|block| {
            block.lines().any(|l| l.starts_with("Package:"))
                && block
                    .lines()
                    .find_map(|l| l.strip_prefix("Status:"))
                    .is_some_and(|s| s.trim().ends_with("installed"))
        })
        .count()
}

fn apk() -> usize {
    let Ok(text) = fs::read_to_string("/lib/apk/db/installed") else {
        return 0;
    };
    text.lines().filter(|l| l.starts_with("P:")).count()
}

/// Portage stores one directory per installed package, grouped by category.
fn portage() -> usize {
    let Ok(categories) = fs::read_dir("/var/db/pkg") else {
        return 0;
    };
    categories
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|c| count_dirs(c.path()))
        .sum()
}

fn xbps() -> usize {
    let Ok(text) = fs::read_to_string("/var/db/xbps/pkgdb-0.38.plist") else {
        return 0;
    };
    text.matches("<key>installed_size</key>").count()
}

fn flatpak() -> usize {
    count_dirs("/var/lib/flatpak/app")
        + dirs::data_dir()
            .map(|d| count_dirs(d.join("flatpak/app")))
            .unwrap_or(0)
}

/// Snap keeps a directory per snap, plus a `bin` directory that is not one.
fn snap() -> usize {
    let n = count_dirs("/snap");
    n.saturating_sub(usize::from(Path::new("/snap/bin").is_dir()))
}

/// Scoop keeps one directory per app, including scoop itself.
fn scoop() -> usize {
    let root = super::env("SCOOP")
        .map(std::path::PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join("scoop")));
    root.map(|r| count_dirs(r.join("apps")).saturating_sub(1))
        .unwrap_or(0)
}

/// The rpm database is a Berkeley DB or sqlite file depending on the distro,
/// so ask rpm itself.
fn rpm() -> usize {
    if !Path::new("/var/lib/rpm").exists() && !Path::new("/usr/lib/sysimage/rpm").exists() {
        return 0;
    }
    run_counting_lines("rpm", &["-qa", "--qf", "%{NAME}\n"])
}

/// Nix profiles are symlink farms; the store itself is far too large to walk.
fn nix() -> usize {
    if !Path::new("/nix/store").is_dir() {
        return 0;
    }
    run_counting_lines(
        "nix-store",
        &["--query", "--requisites", "/run/current-system"],
    )
}

/// Counts the non-empty lines a command prints; zero when it fails, because a
/// package count is never worth delaying startup for.
fn run_counting_lines(program: &str, args: &[&str]) -> usize {
    super::run(program, args)
        .map(|out| out.lines().filter(|l| !l.trim().is_empty()).count())
        .unwrap_or(0)
}
