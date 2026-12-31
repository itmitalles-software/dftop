<p align="center">
  <a href="https://dftop.wutz.io">
    <img src="docs/media/banner.svg" alt="dftop — Linux terminal monitor for used-space history, directory growth, and separate I/O view" width="100%">
  </a>
</p>

<p align="center">
  <strong>Linux used-space monitoring, directory growth, and filesystem capacity — right in your terminal.</strong><br>
  Inspired by <code>htop</code> and <code>nvtop</code>, the storage counterpart of
  <a href="https://github.com/itmitalles-software/nwtop">nwtop</a>.
  Run without <code>sudo</code>; add an optional capability-limited helper only if you want other users' process I/O and privileged directory sizes.
</p>

<p align="center">
  <img src="https://img.shields.io/badge/platform-Linux_64--bit-92c9dc?style=flat-square&labelColor=15283b" alt="Platform: Linux 64-bit">
  <a href="Cargo.toml"><img src="https://img.shields.io/badge/Rust-1.88%2B-f6cb68?style=flat-square&labelColor=15283b" alt="Rust 1.88 or newer"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-GPL--3.0--or--later-a3e48b?style=flat-square&labelColor=15283b" alt="License: GPL-3.0-or-later"></a>
  <a href="https://dftop.wutz.io"><img src="https://img.shields.io/badge/site-dftop.wutz.io-e0a6ee?style=flat-square&labelColor=15283b" alt="Website: dftop.wutz.io"></a>
</p>

<p align="center">
  <a href="https://dftop.wutz.io">Website</a> ·
  <a href="#visual-showcase">Showcase</a> ·
  <a href="#getting-started">Install &amp; CLI</a> ·
  <a href="#architecture--how-it-works">Architecture</a> ·
  <a href="#testing-quality--development-workflow">Development</a>
</p>

<p align="center">
  <img src="docs/media/demo-preview.webp" alt="Animated dftop DEMO tour cycling through Space overview, Home directory growth, the F4 view menu, the secondary I/O view, and F2 Setup" width="820">
  <br>
  <sub>Real terminal recording of <code>dftop --demo</code> cycling through Space, Home, the view menu, I/O, and F2 Setup. All disks, rates, processes, and directories are synthetic.</sub>
</p>

---

## Table of Contents

- [Overview & What It Does](#overview--what-it-does)
- [Visual Showcase](#visual-showcase)
- [Architecture & How It Works](#architecture--how-it-works)
  - [Collector & Storage Pipeline](#collector--storage-pipeline)
  - [Helper Privilege Boundary & Fallback](#helper-privilege-boundary--fallback)
  - [TUI Render Loop & History State](#tui-render-loop--history-state)
  - [Repository Layout](#repository-layout)
  - [What the Numbers Mean](#what-the-numbers-mean)
- [Getting Started](#getting-started)
  - [Prerequisites](#prerequisites)
  - [Build & Install](#build--install)
  - [Optional Privileged Helper & Security Model](#optional-privileged-helper--security-model)
  - [Common Commands](#common-commands)
  - [CLI Reference](#cli-reference)
  - [Keyboard Controls](#keyboard-controls)
  - [Environment Variables & Configuration](#environment-variables--configuration)
- [Testing, Quality & Development Workflow](#testing-quality--development-workflow)
- [Project Status, Known Limitations & License](#project-status-known-limitations--license)

---

## Overview & What It Does

**dftop** (*Disk Fill*, formerly `dwtop` / `spctop` / `disktop`) is a 64-bit Linux terminal monitor written in Rust that puts **storage space first**. While tools like `df` give a static text table and `iotop` focuses on throughput, `dftop` combines per-disk used/free capacity, rolling fill-level history, filesystem mount details, and incremental directory-growth tracking inside a compact, responsive `htop`/`nvtop`-style terminal UI. Disk throughput, utilization, latency, and per-process I/O live cleanly in a separate **I/O** view so they never crowd the main capacity screen.

If you have never used a terminal disk monitor before, think of `dftop` as a live dashboard that respects your terminal's own ANSI color palette, fits down to a **36 × 16** split pane (and expands cleanly up to **200 × 60** with multi-column disk grids), speaks **English and German**, and never invents numbers when data is unreadable or a mount hangs.

### Feature Matrix

| Capability | Status | Details grounded in the implementation |
| --- | --- | --- |
| **Space Overview (`1` / default)** | Implemented | Per-disk blocks with used/free space, fill meter, net capacity delta (`Δ`), 0–100% fill history, and sortable filesystem table (`Enter` opens the mount in Home). |
| **Home Growth View (`2`)** | Implemented | Idle-priority, single-filesystem directory scanner (`O_NOFOLLOW`, hard-link deduplication, never reads file contents) with `+PREV` and `+START` growth columns and an 8-root cache. |
| **Secondary I/O View (`3` / `i`)** | Implemented | Shared-scale `RD`/`WR` meters across all shown disks, `IO`/`US` step or Braille graphs, IOPS, `await`, queue depth (`qd`), and per-thread process I/O table. |
| **F2 Setup & Persistence** | Implemented | Five panels (*General*, *Device*, *Chart*, *Table*, *Home*). Changes apply live; `F12` atomically writes `~/.config/dftop/config.json` while preserving unknown keys. |
| **Optional Capability Helper** | Implemented | Separate root-owned `dftop-collector` (`0750`) holding only `CAP_DAC_READ_SEARCH` and `CAP_SYS_PTRACE`, with `/etc/dftop/scan-roots` enforcement and live `/proc` `hidepid` compliance. |
| **Non-interactive CLI & Demo** | Implemented | Stable English `--once` report, versioned `--json` snapshot (schema v1), `--scan-home`, and clearly labeled `--demo` synthetic preview. |
| **Stacked Device & Pool Mapping** | Implemented | Resolves partitions, LVM/LUKS/MD holders and slaves via bounded BFS, multi-device `btrfs` sysfs members, swap partitions, and optional OpenZFS pool-wide accounting via `zpool list`. |
| **Localization & Accessibility** | Implemented | Automatic EN/DE detection (`LANGUAGE`, `LC_ALL`, `LC_MESSAGES`, `LANG`), explicit override in Setup, monochrome / `NO_COLOR` mode, and safe escaping of control/bidi characters. |

> **Historical rename note:** This repository was renamed from `dwtop` to `dftop` on 2026-12-31 (earlier stages were named `disktop` and `spctop`). Package names, binaries (`dftop`, `dftop-collector`), helper paths (`/usr/local/libexec/dftop-collector`), config/policy paths (`~/.config/dftop/config.json`, `/etc/dftop/scan-roots`), and the project website (`https://dftop.wutz.io/`) all use `dftop`. Legacy `spctop`/`disktop` config fallback chains were removed prior to the rename.

---

## Visual Showcase

Every terminal screenshot and recording below comes from the real `dftop` release binary running in explicit `--demo` mode (120 × 36 for the TUI captures, synthetic data). No host-specific paths, credentials, or fabricated mockups are used.

- **Animated preview above:** [`docs/media/demo-preview.webp`](docs/media/demo-preview.webp) (looping full tour, ~420 KB)
- **Full H.264 video clip:** [Full H.264 MP4 clip (`docs/media/demo.mp4`, 17.4 s, 1080×684, ~404 KB)](docs/media/demo.mp4)

| View / Mode | Capture | What it shows |
| --- | --- | --- |
| **Space overview (TUI)** | ![dftop Space view showing disk fill meters, 60s fill-level history, and the filesystem table](site/assets/dftop-demo.png) | Default view with four disks (`nvme0n1`, `nvme1n1`, `sda`, unmounted `sdb`), 0–100% fill history, and the mounted filesystem table (`*/home` marks the active home mount). |
| **Home directory growth (TUI)** | ![dftop Home view displaying directory sizes, share bars, file counts, and +PREV/+START growth deltas](site/assets/dftop-home.png) | Background scan summary, share bars, `!` partial-read warning on `shared/`, and per-directory growth relative to the previous and first completed scan. |
| **Secondary I/O view (TUI)** | ![dftop I/O view with shared-scale RD/WR meters, IO/US graphs, latency stats, and per-process I/O table](site/assets/dftop-io.png) | Accessed via `F4` or `3`/`i`: `IOPS`, `await`, `qd`, shared-scale read/write bars, step utilization history, and per-thread process rates including `CANCEL/s`. |
| **One-shot Space report (`--once`)** | ![Rendered terminal output of dftop --demo --once showing disk, filesystem, and home summaries](docs/media/screenshot-cli-space.png) | Real stdout from `dftop --demo --once` — crisp tabular disk capacity, mount table, and `/home` breakdown suitable for scripts or quick SSH checks. |
| **One-shot I/O report (`--view io --once`)** | ![Rendered terminal output of dftop --demo --view io --once adding IOPS, utilization, await, and process rows](docs/media/screenshot-cli-io.png) | Real stdout from `dftop --demo --view io --once`, adding throughput, utilization, latency, and readable/unreadable process counts. |
| **Static project website (`site/`)** | ![Screenshot of the dependency-free static dftop website served locally from site/index.html](docs/media/screenshot-site.png) | Dependency-free landing page published from `site/` to [`dftop.wutz.io`](https://dftop.wutz.io/), featuring EN/DE toggle, system-aware light/dark themes, and self-hosted fonts. |

### System Architecture Infographic

![dftop three-layer architecture diagram showing Linux kernel sources, bounded collector and optional capability helper, and unprivileged terminal client](docs/media/architecture.svg)

---

## Architecture & How It Works

`dftop` is organized into three strict layers: **bounded kernel/filesystem adapters**, **immutable snapshots & the versioned helper protocol**, and an **unprivileged terminal renderer & CLI**. The renderer never reads `/proc`, `/sys`, or disk directories directly; it only consumes `Snapshot` and `HomeReport` values. Both the `dftop` UI binary and the optional `dftop-collector` helper share the same Rust library crate (`src/lib.rs`).

### Collector & Storage Pipeline

```mermaid
flowchart LR
    subgraph Kernel["Linux Kernel & Filesystems"]
        DS["/proc/diskstats (512 B sectors)"]
        SYS["/sys/block & /sys/fs/btrfs"]
        MI["/proc/self/mountinfo & /proc/swaps"]
        PROC["/proc/PID/task/TID/io & stat"]
        TREE["Target Home Directory (openat/readdir)"]
        ZPOOL["zpool list (optional, unpriv.)"]
    end

    subgraph Collector["Bounded Collector Layer"]
        DSTAT["diskstats.rs (tick-wrap & sysfs cache)"]
        STOR["collector/storage.rs (BFS holders/slaves)"]
        MNT["mounts.rs + probe.rs (500 ms WorkerPool)"]
        PIO["procio.rs (16 MiB budget, hidepid check)"]
        ZFS["zfs.rs (500 ms, 1 MiB, 5 s refresh)"]
        SCAN["scanner/ (dftop-scan, idle I/O, nice 10)"]
    end

    SNAP["Snapshot (devices, filesystems, processes, home_tree)"]
    UI["ratatui TUI (Space / Home / I/O)"]
    CLI["CLI Output (--once / --json v1)"]

    DS --> DSTAT
    SYS --> DSTAT
    SYS --> STOR
    MI --> MNT
    ZPOOL --> ZFS
    ZFS --> STOR
    MNT --> STOR
    PROC --> PIO
    TREE --> SCAN

    DSTAT --> SNAP
    STOR --> SNAP
    MNT --> SNAP
    PIO --> SNAP
    SCAN --> SNAP

    SNAP --> UI
    SNAP --> CLI
```

### Helper Privilege Boundary & Fallback

When installed, the optional `dftop-collector` binary runs over private `stdin`/`stdout` pipes using newline-delimited JSON (`protocol v1`). The UI itself never holds elevated capabilities and automatically falls back to direct unprivileged collection if the helper is missing, stalled, revoked, or mismatched.

```mermaid
sequenceDiagram
    autonumber
    actor User
    participant UI as "dftop (unprivileged UI)"
    participant Helper as "dftop-collector (0750 root:group)"
    participant Sampler as "Sampler Thread (DAC_READ_SEARCH + SYS_PTRACE)"
    participant Scan as "dftop-scan (DAC_READ_SEARCH only)"

    User->>UI: Start dftop (without --no-helper)
    UI->>Helper: Spawn fixed path --stdio (cleared env, NO_NEW_PRIVS)
    loop Every refresh interval (default 1.0 s)
        UI->>Helper: Request v1 JSON (<= 8,704 bytes, validated)
        Helper->>Sampler: Read /proc/PID/io, diskstats, mounts (re-check hidepid)
        alt Home scan requested or due
            Helper->>Scan: Validate /etc/dftop/scan-roots (<= 64 KiB, O_NOFOLLOW)
            alt Root allowed
                Scan-->>Helper: Bounded directory tree (names + sizes only)
            else Root refused (NotAllowed)
                Helper-->>UI: ErrorKind::NotAllowed (UI falls back to local unpriv. scan)
            end
        end
        Helper-->>UI: Snapshot v1 JSON (<= 32 MiB, 10 s deadline)
        opt Helper timeout, exit, or protocol mismatch
            UI->>UI: Kill/reap helper & switch to direct unprivileged collector
        end
    end
```

### TUI Render Loop & History State

```mermaid
flowchart TD
    START["main.rs: parse CLI, load ConfigFile, init SignalGuard"] --> SOURCE["Choose Source: Demo / Helper / Direct"]
    SOURCE --> LOOP["terminal.rs: poll stdin (POLLHUP/POLLERR check)"]
    LOOP -->|"Key event"| INPUT["ui/input.rs: handle_key() & track touched fields"]
    INPUT -->|"F12 SaveSettings"| SAVE["config/storage.rs: atomic private write"]
    INPUT -->|"View / Device / Home change"| LOOP
    LOOP -->|"Interval elapsed"| SAMPLE["source.sample(HomeRequest)"]
    SAMPLE -->|"Clock reset or fallback"| RESET["Reset App::history & translate HomeGenerations"]
    SAMPLE -->|"Valid snapshot"| PUSH["Append sample to history ring (10-600 s)"]
    RESET --> LAYOUT
    PUSH --> LAYOUT["ui/layout.rs: disk_layout_for_view()"]
    LAYOUT --> DRAW["ui/disks.rs + graphs.rs + tables.rs + summary.rs + overlays.rs"]
    DRAW -->|"SIGINT / SIGTERM / SIGHUP / q / F10"| EXIT["Restore terminal (2 s hangup watchdog)"]
```

### Repository Layout

```text
.
├── Cargo.toml                 # Crate manifest (dftop v0.1.0, Rust 2024, MSRV 1.88)
├── Cargo.lock                 # Locked dependency graph for reproducible builds
├── LICENSE                    # GNU GPL v3.0 text
├── AGENTS.md                  # Repository-specific contributor rules
├── .agent/                    # Verified operational state & architecture guide
├── .github/
│   ├── check-site.py          # Validates local links in site/ and README.md
│   └── workflows/             # ci.yml (MSRV, checks, Docker, audit) & pages.yml
├── scripts/
│   ├── install.sh             # User-local release build & receipt-checked install
│   └── setup-helper.sh        # Optional root-verified helper install with setcap
├── src/
│   ├── lib.rs                 # Shared crate exports for CLI and helper binaries
│   ├── main.rs                # Startup, source selection, and shutdown orchestration
│   ├── main/                  # cli.rs, output.rs, source.rs, terminal.rs, tests.rs
│   ├── bin/dftop-collector.rs # Optional privilege-separated stdio helper entrypoint
│   ├── collector.rs           # Snapshot orchestration & bounded caches
│   ├── collector/             # home.rs, pseudo.rs, storage.rs, tests.rs
│   ├── diskstats.rs           # /proc/diskstats parser, tick wraps & sysfs metadata
│   ├── mounts.rs              # mountinfo parser, storage filtering & bind dedup
│   ├── probe.rs               # Bounded persistent WorkerPool for statvfs/realpath
│   ├── procio.rs              # Per-thread /proc/PID/task/TID/io & hidepid handling
│   ├── zfs.rs                 # Optional unprivileged `zpool list` integration
│   ├── scanner.rs             # Public scanner API & resource limits
│   ├── scanner/               # fs.rs, policy.rs, service.rs, walk.rs, tests.rs
│   ├── helper.rs              # Versioned NDJSON protocol, bounds & client lifecycle
│   ├── privilege.rs           # Capability retention, NO_NEW_PRIVS & env clearing
│   ├── config.rs              # Settings schema, validation & diff tracking
│   ├── config/                # storage.rs (atomic private writes) & tests.rs
│   ├── model.rs               # Snapshot, Device, Filesystem, Process & Home types
│   ├── i18n.rs                # English & German UI strings and locale resolution
│   ├── shutdown.rs            # Cooperative SIGINT/SIGTERM/SIGHUP handling
│   ├── text.rs                # Terminal sanitization & unit formatting
│   ├── demo.rs                # Synthetic data generator (only for --demo / tests)
│   └── ui.rs + ui/            # state, input, layout, disks, graphs, tables, summary, overlays
├── tests/
│   ├── Dockerfile             # Disposable Ubuntu test image for isolated suites
│   ├── terminal.py            # PTY rendering, resize & terminal restoration checks
│   ├── setup.py               # F2 Setup navigation & config persistence PTY checks
│   ├── live_io.py             # Isolated real writer/reader disk & process I/O test
│   ├── helper.py              # Capability, policy, hidepid & fallback container test
│   ├── kernel.py / kernel.md  # Disposable-VM hard-NFS & hidepid 1/2 kernel tests
│   └── zfs.py / zfs.md        # Disposable ZFS mirror & dataset quota tests
├── docs/media/                # README hero banner, architecture SVG, video & CLI captures
└── site/                      # Dependency-free static site deployed to dftop.wutz.io
```

### What the Numbers Mean

- **Disk capacity & fill level (`US`):** Computed from `statvfs` across filesystems mapped to a disk, its partitions, and stacked holders (`LUKS`, `LVM`, `MD`). Like `df`, `Use%` is `used / (used + available)`, so blocks reserved for `root` count as full. `not mounted`, `swap only`, and `-` distinguish empty disks, swap partitions (`/proc/swaps`), and unmeasured mounts. Multi-device `btrfs` counts on every member disk; the all-disks total deduplicates shared filesystems by `accounting_keys`.
- **ZFS pools:** When a ZFS dataset is mounted, `zfs.rs` runs a trusted root-owned `zpool list -H -p -L -P -v` with cleared environment, zero child capabilities, a **500 ms** timeout, **1 MiB** output cap, and **5 s** refresh. Pool-wide allocation (`zfs:<pool>`) maps to known member disks and is deduplicated once in totals, while the Filesystems table preserves each dataset's own quota-dependent `statvfs` values. Missing `zpool`, failed queries, and unresolved/file-backed vdevs stay explicitly visible.
- **Mount safety & hangs:** Only block-backed mounts (including `fuseblk` such as `ntfs-3g`), `btrfs`, and `ZFS` are probed; pseudo, network, and generic FUSE mounts are skipped. `lstat`/`statvfs` share a **500 ms** budget per sample in a persistent `WorkerPool` (**4** warm idle, up to **64** max outstanding, **8** concurrent within deadline). Unresponsive mounts show as `not responding` without stalling the UI, `--once`, or `--json`.
- **Disk I/O rates (I/O view):** Derived from `/proc/diskstats` deltas using Linux's fixed **512-byte** sector unit. 32-bit tick counter wraps are handled; resets or re-plugged devices show `-` for one interval. All visible disks share a single `RD`/`WR` meter scale so bar lengths remain visually comparable across devices. `All` sums physical whole disks only to avoid double-counting partitions, `dm`, or `md`.
- **Process I/O rates (I/O view):** Read from per-thread `/proc/PID/task/TID/io` deltas keyed by `(tid, start_time)` (falling back to process totals above 10,000 threads). They exclude page-cache hits, count writes when dirtied rather than at writeback, **cannot be attributed to a specific device**, and report cancelled writes separately (`CANCEL/s`). Processes that exit between intervals disappear from the table while their bytes remain in device rates.
- **Home scan & growth semantics:** Runs on `dftop-scan` (idle I/O priority, `nice 10`) with bounds of **20 million entries**, **15 minutes**, **128 directory levels**, **200 subdirectories per directory**, **500,000 hard-link entries**, and **20,000 retained nodes**. Fair subtree eviction shares the budget across top-level directories, folding evicted entries into `"smaller dirs"` without losing exact totals. Growth (`+PREV`, `+START`) **always** compares allocated blocks (even when `a` toggles apparent size) and only updates baselines on complete scans. Display names cap at **256 characters** with control/bidi/invalid UTF-8 escaped, while growth and navigation track raw filename identity keys.
- **JSON & read budgets:** Pseudo-files are capped at **16 MiB** (line-aligned and recorded in `Snapshot.truncated`). Process rows share a **16 MiB** serialized budget counted with zero-allocation byte counting; omitted rows are reported separately from permission-denied rows (`ProcessAccess.omitted`). Complete helper replies fit within **32 MiB**, preserving the Home tree and explicitly marking any trimmed process, filesystem, or device rows.

---

## Getting Started

### Prerequisites

- **OS:** 64-bit Linux (live monitoring requires Linux; `--demo` works anywhere Rust compiles).
- **Toolchain:** Rust **1.88.0+** (2024 edition) via `rustup`.
- **Optional helper setup:** `libcap2-bin` (for `setcap`) and `pkexec` or `sudo` for one-time installation of `dftop-collector`.
- **Optional ZFS pool totals:** OpenZFS `zpool` installed in a trusted root-owned path.

### Build & Install

```bash
git clone https://github.com/itmitalles-software/dftop.git
cd dftop
./scripts/install.sh

# Optional, one-time administrator authentication (Ubuntu/Debian example for setcap):
sudo apt install libcap2-bin
./scripts/setup-helper.sh

# Run without sudo:
~/.local/bin/dftop
```

`scripts/install.sh` builds with `cargo build --release --locked`, installs `~/.local/bin/dftop` as your regular user, and records a SHA-256 receipt in `~/.local/bin/.dftop-install.sha256`. On future runs, it refuses to overwrite symlinks, unrelated files, or modified binaries. Add `~/.local/bin` to your `PATH` to invoke `dftop` directly.

### Optional Privileged Helper & Security Model

Without the helper, Linux lets your user inspect only your own `/proc/PID/io` files and directories you already have read permission for. `dftop` reports hidden process counts explicitly rather than estimating them.

`scripts/setup-helper.sh [--allow-shared-group] [--allow-owner-change]` builds as your regular user and invokes `pkexec`/`sudo` solely to install `/usr/local/libexec/dftop-collector` (mode `0750`, owned by `root:<your primary group>`, receipt at `/usr/local/libexec/.dftop-collector.sha256`) with two file capabilities:

| Thread / Component | Capabilities retained | Key safeguards |
| --- | --- | --- |
| `dftop` (UI / CLI) | None | Always runs as your regular user; never receives capabilities. |
| `dftop-collector` sampler thread | `CAP_DAC_READ_SEARCH`, `CAP_SYS_PTRACE` | `NO_NEW_PRIVS`, core dumps disabled, cleared env, live `/proc` `hidepid` re-check every sample. |
| `dftop-collector` scanner thread | `CAP_DAC_READ_SEARCH` only | `NO_NEW_PRIVS`, idle I/O, `O_NOFOLLOW` component-by-component traversal, names + sizes only. |

Important policy rules enforced by the helper and setup script:

- **Trust boundary:** Root copies the binary built in your checkout into a root-only staging file, checks its SHA-256 digest against your build, rejects symlinked build paths, and only then assigns group ownership, mode `0750`, and capabilities. The authenticating administrator must trust that checkout.
- **Shared groups & owner changes:** Setup refuses primary groups that appear shared (name differs from username, extra members, other accounts sharing the GID, or unreliable enumeration) unless `--allow-shared-group` is passed. Replacing a helper owned by another group requires `--allow-owner-change`.
- **Scan-root allowlist (`/etc/dftop/scan-roots`):** One absolute path per line (`#` comments allowed). The file and its parent directories must be root-owned and non-writable by group/others. Only when the file is safely absent does `/home` apply as the default. Invalid UTF-8, invalid paths, > 64 roots, or files > 64 KiB fail closed in full. System aliases (e.g. `/home -> /var/home`) require root-owned, non-writable ancestors; procfs magic links are rejected. Add roots with `echo /srv/home | sudo tee -a /etc/dftop/scan-roots` (include `/home` on the first line to keep it).
- **`/proc` `hidepid` compliance:** Re-read every sample so remounts take effect immediately. `hidepid=1`/`noaccess` exposes only task names (`comm`), never command lines; `hidepid=2`/`invisible`/`ptraceable` omits other users' processes and counts them as hidden. Members of the mount's `gid=` group retain kernel-granted visibility.
- **Revoking access:** Delete `/usr/local/libexec/dftop-collector` and `/usr/local/libexec/.dftop-collector.sha256`. Repeat `./scripts/setup-helper.sh` after updating `dftop` so UI and helper protocol versions stay aligned.

### Common Commands

```bash
dftop                            # Space overview; auto-focuses the disk holding /home
dftop --demo                     # Clearly labeled synthetic preview (works without Linux)
dftop -D sda                     # Focus a block device (also accepts /dev/sda)
dftop -D all                     # No single focus; aggregate physical whole disks
dftop --view home                # Open directly on Home directory growth
dftop --view io --sort write     # Open secondary I/O view sorted by write rate
dftop --home-path /srv/homes     # Scan a different root directory
dftop -d 0.5 --history 120       # 0.5 s refresh interval with 120 s history window
dftop --all-devices              # Include loop, ram, and zram devices
dftop --no-color                 # Monochrome output (same effect as NO_COLOR=1)
dftop --no-helper                # Bypass an installed helper for this run
dftop --once                     # Print one English Space snapshot and exit
dftop --view io --once           # Print one English I/O snapshot and exit
dftop --json --scan-home         # Emit v1 JSON including a complete Home scan
```

### CLI Reference

Verified against [`src/main/cli.rs`](src/main/cli.rs):

| Flag | Short | Values / Range | Default | Description |
| --- | --- | --- | --- | --- |
| `--device <DEVICE>` | `-D` | Block device name (e.g. `nvme0n1`, `/dev/sda`) or `all` | Auto (disk of `--home-path`) | Focus a device, or `all` to aggregate physical whole disks. |
| `--interval <SECONDS>` | `-d` | `0.1`–`60` | `1.0` | Refresh interval in seconds. |
| `--history <SECONDS>` | — | `10`–`600` | `60` | Visible graph history window in seconds. |
| `--sort <SORT>` | `-s` | `io`, `read`, `write`, `total`, `pid`, `command` | `io` | Sort key for the process table in the I/O view. |
| `--view <VIEW>` | — | `filesystems` (alias `space`), `home`, `io` (alias `processes`) | `filesystems` | Initial view below the disk overview. |
| `--home-path <PATH>` | — | Valid absolute directory path (`<= 4096` bytes) | `/home` | Root directory scanned in the Home view. |
| `--scan-home` | — | Flag | `false` | With `--once` or `--json`: wait for a complete Home scan and include it. |
| `--all-devices` | — | Flag | `false` | Show `loop`, `ram`, and `zram` devices and their mounts. |
| `--no-color` | — | Flag | `false` | Disable ANSI colors for this run. |
| `--no-helper` | — | Flag | `false` | Bypass `/usr/local/libexec/dftop-collector` and collect directly. |
| `--once` | — | Flag | `false` | Wait one refresh interval, print one stable English text snapshot, and exit. |
| `--json` | — | Flag | `false` | Wait one refresh interval, print one v1 JSON snapshot, and exit. |
| `--demo` | — | Flag | `false` | Run with synthetic data clearly labeled `DEMO`. |
| `--help` / `--version` | `-h` / `-V` | Flag | — | Print help or version (`dftop 0.1.0`). |

> CLI overrides and `NO_COLOR` apply only to the current session — pressing `F12` saves only your existing file values plus preferences changed interactively inside `dftop`.

### Keyboard Controls

Verified against [`src/ui/input.rs`](src/ui/input.rs):

| Key(s) | Action |
| --- | --- |
| `F1` / `?` | Open Help overlay |
| `F2` | Open Setup (*General*, *Device*, *Chart*, *Table*, *Home*) |
| `F3` / `/` | Search/filter the current table (`Enter` keeps filter, `Esc` clears) |
| `F4` / `v` | Open the View menu (*Space*, *Home*, *I/O*) |
| `1`, `2`, `3` / `i` | Jump directly to Space, Home, or I/O |
| `F5` / `d` | Open the Device focus picker |
| `Tab` / `Shift+Tab` | Cycle focus across overview disks (and `All`) |
| `F6` / `s` | Open sort menu / cycle sort order for the active view (Space, Home, or I/O) |
| `F9` / `Space` | Pause or resume live updates |
| `F12` | Atomically save touched preferences to `config.json` |
| `Enter` / `→` | **Space:** open selected mount in Home · **Home:** enter directory |
| `Backspace` / `←` | **Home:** move up to parent directory |
| `r` | **Home:** trigger an immediate rescan |
| `a` | **Home:** toggle allocated disk usage vs. apparent size (`st_size`) |
| `↑`/`↓`, `k`/`j`, `PgUp`/`PgDn`, `Home`/`End` | Move table selection |
| `Esc` | Clear active filter, step up inside Home, or return from I/O to Space |
| `q` / `F10` / `Ctrl+C` | Quit (`q` closes overlays; `F10` leaves Setup) |

### Environment Variables & Configuration

| Variable | Effect |
| --- | --- |
| `XDG_CONFIG_HOME` | Base directory for `dftop/config.json` (when non-empty). |
| `HOME` | Fallback base directory (`$HOME/.config/dftop/config.json`). |
| `NO_COLOR` | When set and non-empty, disables colors for the current run. |
| `LANGUAGE`, `LC_ALL`, `LC_MESSAGES`, `LANG` | Selects EN/DE UI language when `language` is `auto` (German for `de*`; `LANGUAGE` takes priority unless locale is `C`/`POSIX`/`C.*`). CLI help, stderr, `--once`, and `--json` always stay English. |

Settings live in `$XDG_CONFIG_HOME/dftop/config.json` (or `~/.config/dftop/config.json`), limited to **64 KiB**, written atomically with private permissions. Malformed or unsafe files are preserved and reported; unknown top-level keys are kept on save; running as `root` refuses to write into another user's config directory (e.g., `sudo -E dftop`).

| JSON Key | Type & Bounds | Default | Notes |
| --- | --- | --- | --- |
| `version` | `u32` (must equal `1`) | `1` | Schema version; additive optional fields keep version `1`. |
| `device` | `string \| null` | `null` | Block device name, `"all"`, or `null` (auto-follow `home_path`). |
| `interval_ms` | `100`–`60000` | `1000` | Refresh interval in milliseconds. |
| `history_seconds` | `10`–`600` | `60` | Visible history span. |
| `color` | `bool` | `true` | Use terminal ANSI palette. |
| `show_graph` | `bool` | `true` | Show per-disk history graphs when height allows. |
| `graph_style` | `"steps" \| "braille"` | `"steps"` | Series curve rendering; gaps split at missing samples. |
| `read_color` / `write_color` / `usage_color` | `green`, `yellow`, `cyan`, `red`, `blue`, `magenta`, `white` | `green` / `yellow` / `magenta` | Series and meter colors. |
| `view` | `"filesystems"` (alias `"space"`), `"home"`, `"io"` (alias `"processes"`) | `"filesystems"` | Default table view. |
| `sort` | `"io"`, `"read"`, `"write"`, `"total"`, `"pid"`, `"name"` | `"io"` | Process sort order in I/O view (CLI `--sort` uses `command` for `"name"`). |
| `show_idle` | `bool` | `false` | Show idle processes in I/O view. |
| `language` | `"auto" \| "en" \| "de"` | `"auto"` | UI language preference. |
| `show_virtual` / `show_stacked` | `bool` | `false` / `false` | Show `loop`/`ram`/`zram`, or show single-disk `dm`/`md` as separate blocks. |
| `home_path` | absolute path (`<= 4096` B) | `"/home"` | Default root directory for Home scans. |
| `rescan_minutes` | `1`–`1440` | `5` | Background rescan cadence (Setup steps: 1–1440 min). |
| `apparent_size` | `bool` | `false` | Show `st_size` instead of allocated blocks (growth always tracks allocated blocks). |
| `process_rows` | `0`–`20` | `5` | Minimum process strip height in I/O view (`0` hides it). |
| `show_io_series` / `show_usage_series` | `bool` | `true` / `true` | Toggle utilization (`IO`) and fill-level (`US`) curves. |

---

## Testing, Quality & Development Workflow

All standard checks run without `sudo` and mirror [`.github/workflows/ci.yml`](.github/workflows/ci.yml) and [`.github/workflows/pages.yml`](.github/workflows/pages.yml):

```bash
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
shellcheck scripts/*.sh
python3 tests/terminal.py target/release/dftop
python3 tests/setup.py target/release/dftop
python3 .github/check-site.py .
```

### Isolated Container & Kernel Suites

Two additional integration suites run as `root` inside a disposable, network-isolated container (`--network none`, read-only repo mount):

```bash
docker build --tag dftop-test tests
docker run --rm --network none --volume "$PWD:/work:ro" dftop-test \
  python3 tests/live_io.py --isolated target/release/dftop
docker run --rm --network none --cap-add DAC_READ_SEARCH --cap-add SYS_PTRACE \
  --volume "$PWD:/work:ro" dftop-test \
  python3 tests/helper.py --isolated target/release/dftop target/release/dftop-collector
```

- **`tests/live_io.py`** verifies real unprivileged writer/reader `fsync` and cache-dropped reads against both per-process PID rates and physical disk counters.
- **`tests/helper.py`** verifies installer receipts, per-thread capabilities, cleared helper environment, root process visibility, private directory scanning without leaking filenames, protocol bounds, and fallback/shutdown on stopped or killed helpers.
- **`tests/kernel.md` & `tests/zfs.md`** document disposable Ubuntu 24.04/KVM validation for hard-NFS outages/recovery, `/proc` `hidepid` 1/2 transitions on a live helper PID, and real multi-disk ZFS mirror accounting with dataset quotas.
- **CI schedule:** GitHub Actions runs tests on both **stable** and **MSRV 1.88.0**, formatting, Clippy, release build, PTY checks, both Docker suites, ShellCheck, and weekly `cargo audit`. Website deployments to `dftop.wutz.io` run from `site/` via `pages.yml` and probe the live HTTPS endpoint.

See [`.agent/ARCHITECTURE.md`](.agent/ARCHITECTURE.md) and [`AGENTS.md`](AGENTS.md) for module boundaries and contributor guidelines.

---

## Project Status, Known Limitations & License

- **Status:** `v0.1.0`, actively maintained, **0 open GitHub Issues**. Recent milestones include the full modular refactoring (`ui/`, `scanner/`, `config/`, `collector/`, `main/`), Space/Home table sorting (`F6`/`s`), `Enter`-from-Space mount navigation, bounded persistent `WorkerPool<R>` threads, zero-allocation process JSON accounting, 8-root `HomeService` caching, and the 2026-12-31 rename to `dftop` (`dftop.wutz.io`).
- **Known limitations:**
  - **Linux 64-bit only** for live monitoring (`--demo` works independently).
  - **ZFS attribution:** File-backed or unresolved vdevs have no inferred disk mapping; pool-wide totals require OpenZFS `zpool`.
  - **Hardware test matrix gaps:** Real `md` RAID, `zram`, hot-plug events, spinning HDDs, and physical swap partitions have not yet been tested on bare metal in the automated suite.
  - **Filesystem edge cases:** Same-filesystem bind mounts inside a Home tree may be counted twice (matching `du -x`). Network and generic FUSE mounts are intentionally skipped (only `fuseblk` is probed).
  - **Scanner bounds:** Irreversible streaming evictions mean surviving descendant names can depend on traversal order; root children exceeding `top_children`/`max_nodes` are summarized. Growth is session-only and per retained directory.
  - **Kernel visibility:** Real kernel VM tests cover NFSv4.2 and `hidepid` 1/2, not every NFS variant or `hidepid=4`. Processes exiting between refreshes are absent from the process list.

### License

Copyright (C) 2026 **itmitalles**.

`dftop` is free software licensed under the **GNU General Public License v3.0 or later** (`GPL-3.0-or-later`). You may redistribute and/or modify it under the terms of the GNU GPL as published by the Free Software Foundation, either version 3 of the License or (at your option) any later version. See [`LICENSE`](LICENSE) for the full text.

The self-hosted fonts under [`site/assets/fonts/`](site/assets/fonts/) (Chivo and IBM Plex Mono) are licensed separately under the **SIL Open Font License**.
