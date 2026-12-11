# ratfetch

[![ci](https://github.com/tuna4ll/ratfetch/actions/workflows/ci.yml/badge.svg)](https://github.com/tuna4ll/ratfetch/actions/workflows/ci.yml)

A system fetch that does not stop at one frame.

`fastfetch` prints your machine once and exits. `ratfetch` keeps the logo and
the info table, then puts them at the top of a live TUI: meters, graphs, a
process table, filesystems and interfaces, all refreshing while you watch.

<img width="1300" height="1000" alt="ratfetch-demo" src="https://github.com/user-attachments/assets/eadefa47-c392-423c-9c4d-99c015d117f6" />

## What it does

- **Live, not a snapshot.** Everything re-reads on a configurable interval.
- **527 logos**, the full set vendored from fastfetch, with their original
  colour palettes. Auto-detected from `/etc/os-release` (or the macOS /
  Windows version), or pick your own.
- **Four tabs** — overview, processes, filesystems, interfaces.
- **13 built-in themes**, plus per-role colour overrides. The default is
  `mono`, so the interface borrows your terminal's colours and the logo is the
  only thing on screen with a palette of its own.
- **A config system that tells you when you get it wrong**, with the file, the
  line, and a "did you mean" for every closed vocabulary in the schema.
- **Linux, macOS and Windows.** On Linux, `/proc` and `/sys` are read
  directly, so the numbers come from where the kernel actually puts them.
  macOS and Windows have no such files; there the collectors go through the
  `sysinfo` crate plus a few native calls (IOKit for the battery, CoreGraphics
  and GDI for display modes).

### Platform notes

Everything works on all three, with these gaps outside Linux:

- **GPU telemetry** (usage, VRAM, temperature, power) is Linux only; the GPU
  name is still shown.
- **Logged-in users** always reads 1.
- **Threads** on macOS only count processes you may inspect, so root-owned
  processes show 0.
- **Temperatures** on Windows need an elevated shell, and are often missing.
- **Load average** is not a Windows concept; sysinfo approximates it.

## Install

```sh
curl -fsSL https://tuna4ll.github.io/ratfetch/install.sh | sh
```

On Windows, in PowerShell:

```powershell
irm https://tuna4ll.github.io/ratfetch/install.ps1 | iex
```

The shell script runs on Linux and macOS. Each picks the right prebuilt binary for your platform, verifies
its checksum against the release's `SHA256SUMS`, and installs it to
`~/.local/bin` (or `/usr/local/bin` when run as root; on Windows,
`%LOCALAPPDATA%\Programs\ratfetch`). `RATFETCH_VERSION`,
`RATFETCH_INSTALL_DIR` and `RATFETCH_NO_MODIFY_PATH` override the defaults.
The scripts are [`install.sh`](install.sh) and [`install.ps1`](install.ps1) in
this repo — read them before piping them to a shell, as you should with any
installer.

Prebuilt for `x86_64` and `aarch64`: Linux (gnu and musl), macOS and Windows.

### Manual setup

Any other architecture, or if you would rather build it yourself. Needs Rust
1.88 or newer.

```sh
cargo install --git https://github.com/tuna4ll/ratfetch
```

From a checkout, which is also how you build it to hack on:

```sh
git clone https://github.com/tuna4ll/ratfetch
cd ratfetch
cargo install --path .
```

Both put the binary in `~/.cargo/bin`. To keep it out of the cargo tree
entirely, build and place it yourself:

```sh
cargo build --release
install -m 755 target/release/ratfetch ~/.local/bin/
```

## Use

```sh
ratfetch                      # the live TUI
ratfetch --once               # one frame, like a classic fetch tool
                              # (graphs are dropped: one sample is not a series)
ratfetch --logo nixos         # override the detected logo
ratfetch --theme gruvbox-dark
ratfetch --interval 250       # four samples a second
ratfetch --format json        # one machine-readable snapshot
ratfetch --format plain       # clean line-oriented output
ratfetch --diagnose           # explain unavailable collectors
ratfetch --generate-completion fish
ratfetch --generate-man ratfetch.1
ratfetch --list-logos | fzf   # browse what is bundled
```

### Keys

| key | action |
|-----|--------|
| `q` `esc` `ctrl+c` | quit |
| `?` `f1` | help |
| `tab` `shift+tab` | change tab |
| `j` `k` / arrows | scroll |
| `s` | cycle the process sort column |
| `c` | per-core CPU meters |
| `space` | freeze / resume |
| `r` | reload the config |
| `/` / `ctrl+u` | filter / clear the process list |
| `enter` / `t` | process details / tree view |
| `x` | confirm and send SIGTERM (Windows: TerminateProcess) to the selected process |
| `i` / `e` | full system information / error history |

All of them are rebindable.

The process table keeps a visible selection and scrollbar. Mouse clicks switch
tabs, and short split panes automatically prioritize information and meters
over decorative art and graphs.

## Configuration

```sh
ratfetch --generate-config     # writes a fully commented ~/.config/ratfetch/config.toml
ratfetch --check-config        # validates without starting the UI
ratfetch --print-config        # the effective config, after merging
```

Files are merged in order, and each one may be partial:

```
/etc/ratfetch/config.toml  →  ~/.config/ratfetch/config.toml  →  --set key=value
```

The user file lives in the platform's config directory: on macOS that is
`~/Library/Application Support/ratfetch/config.toml`, on Windows
`%APPDATA%\ratfetch\config.toml`. `ratfetch --generate-config` writes it
there.

`--config PATH` replaces the first two. `--no-config` skips them all.

The config is watched while running, so saving the file re-applies it. If the
new version does not parse, ratfetch says so in the footer and keeps running on
the old one.

### A taste of it

```toml
[general]
interval_ms = 500

[logo]
source = "arch"
color_mode = "rainbow"

[theme]
name = "tokyonight"

[theme.colors]
accent = "#7aa2f7"

[layout]
panels = ["meters", "graphs", "processes"]

[info]
items = ["title", "separator", "os", "kernel", "uptime", "cpu", "memory", "colors"]

[meters]
style = "blocks"
per_core = true

[keys]
quit = ["q"]
freeze = ["p"]
```

Anything you leave out keeps its default. Anything you misspell is an error
with a location:

```
$ ratfetch --check-config
ratfetch: in /home/tuna4l/.config/ratfetch/config.toml:
TOML parse error at line 12, column 1
   |
12 | inteval_ms = 500
   | ^^^^^^^^^^
unknown field `inteval_ms`, expected one of `interval_ms`, `history`, ...
```

```
$ ratfetch --set info.items='["kernal"]' --check-config
ratfetch: config is not valid: unknown InfoItem `kernal` (did you mean `kernel`?)
```

Every option is documented inline in the generated config; that file is the
reference.

## Layout

The overview is a header plus a stack of panels:

- `layout.panels` — `meters`, `graphs`, `processes`, `disks`, `network`, `colors`
- `layout.panel_heights` — a fixed height each, or `0` to share what is left
  (`meters` sizes itself to its bars)
- `logo.position` — `left`, `right`, `top`, `none`

Below `layout.narrow_width` columns the logo moves above the info table on its
own, so ratfetch stays readable in a split pane.

## Credits

The ASCII art is vendored from [fastfetch](https://github.com/fastfetch-cli/fastfetch)
under the MIT License — see `assets/ascii/LICENSE`. The TUI is built with
[ratatui](https://ratatui.rs), which the name is a nod to.

## License

MIT © Tuna Kılıç
