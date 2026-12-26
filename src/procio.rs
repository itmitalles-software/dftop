//! Per-process storage I/O from /proc/PID/io.
//!
//! `read_bytes` and `write_bytes` count bytes a task caused to be read from or
//! written (dirtied) to the storage layer, across all devices; they cannot be
//! attributed to individual block devices. `cancelled_write_bytes` counts
//! dirty data that a truncate discarded before writeback; the kernel charges
//! it to the truncating task, which need not be the writer, so it is shown
//! separately rather than subtracted.
//!
//! Rates come from per-thread counters (/proc/PID/task/TID/io), not from the
//! process total: the total also contains the lifetime I/O of reaped
//! children, which the kernel adds to the parent when it waits for them, so
//! a shell that reaps a 5 GB `cp` would show 5 GB in one interval (and PID 1
//! or a subreaper constantly). Threads that started since the previous read
//! count from zero. I/O of threads that both start and exit between two
//! samples, and of a thread's last interval before it exits, is not shown.
//! The cumulative `read_bytes`/`write_bytes` fields stay the kernel's process
//! totals, including reaped children.

use std::{
    collections::HashMap,
    ffi::CStr,
    fs,
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::Instant,
};

use crate::{
    model::{ProcessAccess, ProcessRow},
    text::sanitize_bytes,
};

const MAX_PROC_READ: u64 = 4096;
const MAX_PROCESSES: usize = 100_000;
/// Reserve room for capacity data and a simultaneous Home tree; the helper
/// applies the final exact combined frame budget before writing.
const MAX_PROCESS_JSON_BYTES: usize = crate::helper::MAX_RESPONSE / 2;
const MAX_USERS: usize = 4096;
/// Processes with more threads fall back to the process total for rates.
const MAX_THREADS: usize = 10_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IoCounters {
    pub rchar: u64,
    pub wchar: u64,
    pub read_bytes: u64,
    pub write_bytes: u64,
    pub cancelled_write_bytes: u64,
}

/// Parse /proc/PID/io. Storage counters are required: kernels without task
/// I/O accounting only provide rchar/wchar, which include page-cache hits.
pub fn parse_io(text: &str) -> Option<IoCounters> {
    let mut counters = IoCounters::default();
    let (mut read, mut write) = (false, false);
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let Ok(value) = value.trim().parse::<u64>() else {
            continue;
        };
        match key.trim() {
            "rchar" => counters.rchar = value,
            "wchar" => counters.wchar = value,
            "read_bytes" => {
                counters.read_bytes = value;
                read = true;
            }
            "write_bytes" => {
                counters.write_bytes = value;
                write = true;
            }
            "cancelled_write_bytes" => counters.cancelled_write_bytes = value,
            _ => {}
        }
    }
    (read && write).then_some(counters)
}

/// Task name and start time (clock ticks after boot) from /proc/PID/stat.
/// The name may contain spaces and parentheses, so the last ')' ends it.
pub fn parse_stat(bytes: &[u8]) -> Option<(String, u64)> {
    let open = bytes.iter().position(|byte| *byte == b'(')?;
    let close = bytes.iter().rposition(|byte| *byte == b')')?;
    if close < open {
        return None;
    }
    let name = sanitize_bytes(&bytes[open + 1..close]);
    let rest = std::str::from_utf8(bytes.get(close + 1..)?).ok()?;
    // Fields after the name start with field 3 (state); starttime is field 22.
    let start = rest.split_ascii_whitespace().nth(19)?.parse().ok()?;
    Some((name, start))
}

impl IoCounters {
    fn add(&mut self, other: &Self) {
        self.rchar = self.rchar.saturating_add(other.rchar);
        self.wchar = self.wchar.saturating_add(other.wchar);
        self.read_bytes = self.read_bytes.saturating_add(other.read_bytes);
        self.write_bytes = self.write_bytes.saturating_add(other.write_bytes);
        self.cancelled_write_bytes = self
            .cancelled_write_bytes
            .saturating_add(other.cancelled_write_bytes);
    }
}

/// Number of threads (field 20) from /proc/PID/stat.
pub fn parse_num_threads(bytes: &[u8]) -> Option<usize> {
    let close = bytes.iter().rposition(|byte| *byte == b')')?;
    let rest = std::str::from_utf8(bytes.get(close + 1..)?).ok()?;
    rest.split_ascii_whitespace().nth(17)?.parse().ok()
}

/// Delta of cumulative counters, or `None` if any counter went backwards.
pub fn delta(previous: &IoCounters, current: &IoCounters) -> Option<IoCounters> {
    Some(IoCounters {
        rchar: current.rchar.checked_sub(previous.rchar)?,
        wchar: current.wchar.checked_sub(previous.wchar)?,
        read_bytes: current.read_bytes.checked_sub(previous.read_bytes)?,
        write_bytes: current.write_bytes.checked_sub(previous.write_bytes)?,
        cancelled_write_bytes: current
            .cancelled_write_bytes
            .checked_sub(previous.cancelled_write_bytes)?,
    })
}

#[derive(Clone, Copy)]
struct Thread {
    start: u64,
    counters: IoCounters,
}

struct Entry {
    start: u64,
    counters: IoCounters,
    name: String,
    command: String,
    /// Per-thread counters and the boot time they were read at; `None` when
    /// the process had too many threads or the task list was unreadable.
    threads: Option<(HashMap<u32, Thread>, f64)>,
}

/// /proc mounted with hidepid restricts what users see of others' processes.
/// The helper bypasses it through CAP_SYS_PTRACE, so it applies the same
/// policy itself to processes of other users.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Hidepid {
    #[default]
    Off,
    /// hidepid=1/noaccess: others' processes are listed, but their details
    /// are private. Only the task name (comm) is sent, never the command line.
    NoAccess,
    /// hidepid=2/invisible (and 4/ptraceable): others' processes are not
    /// listed. They are omitted and counted as hidden.
    Invisible,
}

/// The hidepid policy from /proc's superblock options (mountinfo), unless
/// the caller is in the exempt `gid=` group.
pub fn hidepid_from_options(options: &str, in_group: impl Fn(u32) -> bool) -> Hidepid {
    let mut mode = Hidepid::Off;
    for option in options.split(',') {
        match option.split_once('=') {
            Some(("hidepid", "1" | "noaccess")) => mode = Hidepid::NoAccess,
            Some(("hidepid", "2" | "invisible" | "4" | "ptraceable")) => mode = Hidepid::Invisible,
            Some(("hidepid", "0" | "off")) => mode = Hidepid::Off,
            Some(("hidepid", _)) => mode = Hidepid::Invisible,
            Some(("gid", gid)) if gid.parse().is_ok_and(&in_group) => return Hidepid::Off,
            _ => {}
        }
    }
    mode
}

/// Whether the calling process has `gid` as its real or a supplementary group.
fn caller_in_group(gid: u32) -> bool {
    // SAFETY: getgid has no preconditions.
    if unsafe { libc::getgid() } == gid {
        return true;
    }
    let mut groups = vec![0 as libc::gid_t; 1024];
    // SAFETY: groups has room for the given number of entries.
    let count = unsafe { libc::getgroups(groups.len() as libc::c_int, groups.as_mut_ptr()) };
    count > 0 && groups[..count as usize].contains(&gid)
}

fn proc_hidepid(proc_root: &Path) -> Hidepid {
    let path = proc_root.join("self/mountinfo");
    let Some(path) = path.to_str() else {
        return Hidepid::Invisible;
    };
    let Ok(file) = crate::collector::read_pseudo_file(path) else {
        return Hidepid::Invisible;
    };
    if file.truncated {
        return Hidepid::Invisible;
    }
    crate::mounts::visible(&crate::mounts::parse(&file.bytes))
        .into_iter()
        .rfind(|mount| mount.fs_type == "proc" && mount.mount_point == proc_root)
        .map_or(Hidepid::Invisible, |mount| {
            hidepid_from_options(&mount.super_options, caller_in_group)
        })
}

pub struct ProcessTable {
    proc_root: PathBuf,
    previous: HashMap<u32, Entry>,
    last: Option<(Instant, f64)>,
    clock_ticks: f64,
    users: Option<UserCache>,
    hidepid: Hidepid,
    /// Root itself is exempt only in the direct reader, not in the helper.
    enforce_hidepid: bool,
    /// The real uid whose processes hidepid never hides.
    own_uid: u32,
}

impl ProcessTable {
    /// `resolve_users` is false in the privileged helper: user names are
    /// resolved by the unprivileged UI, so NSS modules never run with
    /// capabilities.
    pub fn new(proc_root: impl Into<PathBuf>, resolve_users: bool) -> Self {
        // SAFETY: sysconf has no preconditions.
        let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        let proc_root = proc_root.into();
        // Root is exempt from kernel hidepid; a direct unprivileged reader must
        // still disclose restrictions even when hidepid=2 hides enumeration.
        // SAFETY: getuid has no preconditions.
        let own_uid = unsafe { libc::getuid() };
        let hidepid = if own_uid == 0 {
            Hidepid::Off
        } else {
            proc_hidepid(&proc_root)
        };
        Self {
            proc_root,
            previous: HashMap::new(),
            last: None,
            clock_ticks: if ticks > 0 { ticks as f64 } else { 100.0 },
            users: resolve_users.then(UserCache::default),
            hidepid,
            enforce_hidepid: own_uid != 0,
            own_uid,
        }
    }

    /// The table of the privileged helper: no user name lookups, and the
    /// hidepid policy of `proc_root` applied to other users' processes.
    pub fn for_helper(proc_root: impl Into<PathBuf>) -> Self {
        let mut table = Self::new(proc_root, false);
        table.hidepid = proc_hidepid(&table.proc_root);
        table.enforce_hidepid = true;
        table
    }

    /// Per-thread counters of a process, or `None` if they cannot be read
    /// completely (too many threads, task list unreadable).
    fn threads(&self, directory: &Path) -> Option<HashMap<u32, Thread>> {
        let entries = fs::read_dir(directory.join("task")).ok()?;
        let mut threads = HashMap::new();
        for entry in entries.filter_map(Result::ok) {
            if threads.len() >= MAX_THREADS {
                return None;
            }
            let Some(tid) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse().ok())
            else {
                continue;
            };
            let path = entry.path();
            // A thread that exited meanwhile is simply missing.
            let Some((_, start)) =
                read_bytes(&path.join("stat")).and_then(|bytes| parse_stat(&bytes))
            else {
                continue;
            };
            let Some(counters) = read_text(&path.join("io"))
                .ok()
                .and_then(|text| parse_io(&text))
            else {
                continue;
            };
            threads.insert(tid, Thread { start, counters });
        }
        Some(threads)
    }

    /// I/O of a process's threads since `old` was read at boot time `at`.
    /// A known thread contributes its increase, a thread that started after
    /// `at` its whole counters; one that existed before but was not read
    /// contributes nothing.
    fn thread_change(
        &self,
        old: &HashMap<u32, Thread>,
        at: f64,
        now: &HashMap<u32, Thread>,
    ) -> IoCounters {
        let mut change = IoCounters::default();
        for (tid, thread) in now {
            match old
                .get(tid)
                .filter(|previous| previous.start == thread.start)
            {
                Some(previous) => {
                    if let Some(increase) = delta(&previous.counters, &thread.counters) {
                        change.add(&increase);
                    }
                }
                None if self.started_after(thread.start, at) => change.add(&thread.counters),
                None => {}
            }
        }
        change
    }

    /// The task started after boot time `at` (one clock tick of tolerance).
    fn started_after(&self, start: u64, at: f64) -> bool {
        start as f64 / self.clock_ticks + 1.0 / self.clock_ticks >= at
    }

    pub fn sample(&mut self, privileged: bool) -> (Vec<ProcessRow>, ProcessAccess) {
        // CAP_SYS_PTRACE bypasses kernel hidepid. Recheck every sample so
        // procfs remounts and gid exemptions take effect in a running helper.
        // Failure to read the current policy must never reveal foreign rows.
        let policy = if self.enforce_hidepid {
            proc_hidepid(&self.proc_root)
        } else {
            Hidepid::Off
        };
        if policy != self.hidepid {
            // Commands redacted under hidepid=1 must be reread when relaxed;
            // commands cached before a restriction must not survive it.
            self.previous.clear();
            self.hidepid = policy;
        }
        let now = Instant::now();
        let boot_now = boot_seconds();
        let seconds = self
            .last
            .map(|(at, _)| now.duration_since(at).as_secs_f64())
            .filter(|seconds| *seconds > 0.0);
        let last_boot = self.last.map(|(_, boot)| boot);
        let mut rows = Vec::new();
        let mut current = HashMap::new();
        let mut unreadable = 0usize;
        let mut hidden_by_hidepid = 0usize;
        let mut omitted = 0usize;
        let mut serialized_bytes = 0usize;
        let mut limit_reached = false;
        let entries = match fs::read_dir(&self.proc_root) {
            Ok(entries) => entries,
            Err(error) => {
                return (
                    rows,
                    ProcessAccess {
                        privileged,
                        message: format!("cannot list processes: {error}"),
                        ..ProcessAccess::default()
                    },
                );
            }
        };
        for entry in entries.filter_map(Result::ok) {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
                .filter(|pid| *pid > 0)
            else {
                continue;
            };
            if rows.len() + unreadable + hidden_by_hidepid + omitted >= MAX_PROCESSES {
                limit_reached = true;
                break;
            }
            let directory = entry.path();
            let stat = match read_bytes_result(&directory.join("stat")) {
                Ok(stat) => stat,
                // hidepid=1 denies stat before the I/O read. Do not mistake
                // such a process for one that exited between enumeration and
                // sampling: its missing counters must remain visible.
                Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                    unreadable += 1;
                    continue;
                }
                Err(_) => continue,
            };
            let Some((name, start)) = parse_stat(&stat) else {
                continue;
            };
            let thread_count = parse_num_threads(&stat).unwrap_or(usize::MAX);
            let counters = match read_text(&directory.join("io")) {
                Ok(text) => match parse_io(&text) {
                    Some(counters) => counters,
                    None => {
                        unreadable += 1;
                        continue;
                    }
                },
                // ptrace access checks fail with EACCES; exited tasks with
                // ENOENT or ESRCH, which are simply skipped.
                Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                    unreadable += 1;
                    continue;
                }
                Err(_) => continue,
            };
            let Ok(metadata) = fs::metadata(&directory) else {
                continue;
            };
            let uid = metadata.uid();
            let foreign = uid != self.own_uid;
            if foreign && self.hidepid == Hidepid::Invisible {
                hidden_by_hidepid += 1;
                continue;
            }
            let previous = self.previous.remove(&pid).filter(|old| old.start == start);
            let command = match &previous {
                _ if foreign && self.hidepid == Hidepid::NoAccess => format!("[{name}]"),
                Some(old) if old.name == name => old.command.clone(),
                _ => read_command(&directory, &name),
            };
            let started_after_last = last_boot.is_some_and(|boot| self.started_after(start, boot));
            // Threads are read only when the process total moved (or to
            // start a baseline), so idle processes cost no extra reads.
            let unchanged = previous
                .as_ref()
                .is_some_and(|old| old.counters == counters && old.threads.is_some());
            let threads = if unchanged {
                previous.as_ref().and_then(|old| old.threads.clone())
            } else if thread_count <= MAX_THREADS {
                self.threads(&directory).map(|threads| (threads, boot_now))
            } else {
                None
            };
            let change = match (&previous, seconds) {
                (Some(_), Some(_)) if unchanged => Some(IoCounters::default()),
                (Some(old), Some(_)) => match (&old.threads, &threads) {
                    (Some((before, at)), Some((now, _))) => {
                        Some(self.thread_change(before, *at, now))
                    }
                    // Without thread counters, fall back to the total.
                    _ => delta(&old.counters, &counters),
                },
                // A process born after the previous sample started from zero.
                (None, Some(_)) if started_after_last => Some(match &threads {
                    Some((now, _)) => self.thread_change(&HashMap::new(), 0.0, now),
                    None => counters,
                }),
                _ => None,
            };
            let rate = |value: u64| seconds.map(|seconds| value as f64 / seconds);
            let row = ProcessRow {
                pid,
                uid,
                user: self
                    .users
                    .as_mut()
                    .map_or_else(|| uid.to_string(), |users| users.name(uid)),
                name: name.clone(),
                command: command.clone(),
                read_rate: change.and_then(|change| rate(change.read_bytes)),
                write_rate: change.and_then(|change| rate(change.write_bytes)),
                cancelled_write_rate: change.and_then(|change| rate(change.cancelled_write_bytes)),
                read_bytes: counters.read_bytes,
                write_bytes: counters.write_bytes,
                cancelled_write_bytes: counters.cancelled_write_bytes,
            };
            let bytes = serialized_len(&row);
            if serialized_bytes.saturating_add(bytes) > MAX_PROCESS_JSON_BYTES {
                omitted = omitted.saturating_add(1);
                continue;
            }
            serialized_bytes += bytes;
            rows.push(row);
            current.insert(
                pid,
                Entry {
                    start,
                    counters,
                    name,
                    command,
                    threads,
                },
            );
        }
        // Exited processes are dropped, so memory follows the live process set.
        self.previous = current;
        self.last = Some((now, boot_now));
        // The visibility count includes readable rows omitted only because
        // their serialized data exceeded the display/transport budget.
        let readable = rows.len().saturating_add(omitted);
        let unreadable = unreadable + hidden_by_hidepid;
        let mut message = if hidden_by_hidepid > 0 {
            format!("{hidden_by_hidepid} processes of other users hidden by /proc hidepid")
        } else if self.hidepid == Hidepid::Invisible && !privileged {
            "Other users' processes hidden by /proc hidepid; total hidden count unavailable"
                .to_owned()
        } else if self.hidepid == Hidepid::NoAccess {
            if privileged {
                "Process I/O readable; other users' command lines hidden by /proc hidepid"
                    .to_owned()
            } else {
                format!("{unreadable} processes unreadable under /proc hidepid")
            }
        } else if privileged {
            "All processes readable (helper or root)".to_owned()
        } else if unreadable > 0 {
            format!(
                "{unreadable} processes of other users are hidden; run scripts/setup-helper.sh once"
            )
        } else {
            "All visible processes readable".to_owned()
        }
        .to_owned();
        if limit_reached {
            message.push_str(
                "; process data truncated: process count limit reached; later PIDs not sampled",
            );
        }
        if omitted > 0 {
            message.push_str(&format!(
                "; process data truncated: at least {omitted} rows omitted by collection budget"
            ));
        }
        (
            rows,
            ProcessAccess {
                privileged,
                readable,
                unreadable,
                omitted,
                message,
            },
        )
    }
}

struct ByteCounter(usize);

impl io::Write for ByteCounter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0 = self.0.saturating_add(buf.len());
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn serialized_len(row: &ProcessRow) -> usize {
    let mut counter = ByteCounter(0);
    serde_json::to_writer(&mut counter, row).map_or(usize::MAX, |()| counter.0.saturating_add(1))
}

fn read_command(directory: &Path, name: &str) -> String {
    let Some(mut bytes) = read_bytes(&directory.join("cmdline")) else {
        return format!("[{name}]");
    };
    while bytes.last() == Some(&0) {
        bytes.pop();
    }
    if bytes.is_empty() {
        return format!("[{name}]");
    }
    for byte in &mut bytes {
        if *byte == 0 {
            *byte = b' ';
        }
    }
    sanitize_bytes(&bytes)
}

fn read_bytes(path: &Path) -> Option<Vec<u8>> {
    read_bytes_result(path).ok()
}

fn read_bytes_result(path: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(MAX_PROC_READ)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn read_text(path: &Path) -> io::Result<String> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(MAX_PROC_READ)
        .read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Seconds since boot, the clock used by /proc/PID/stat start times.
pub fn boot_seconds() -> f64 {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: time is a valid out-parameter.
    if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut time) } != 0 {
        return 0.0;
    }
    time.tv_sec as f64 + time.tv_nsec as f64 / 1e9
}

/// Bounded uid -> user name cache using the reentrant NSS lookup.
#[derive(Default)]
pub struct UserCache {
    names: HashMap<u32, String>,
}

impl UserCache {
    pub fn name(&mut self, uid: u32) -> String {
        if let Some(name) = self.names.get(&uid) {
            return name.clone();
        }
        if self.names.len() >= MAX_USERS {
            self.names.clear();
        }
        let name = lookup_user(uid).unwrap_or_else(|| uid.to_string());
        self.names.insert(uid, name.clone());
        name
    }

    /// Fill names for rows whose user field holds only the numeric uid.
    pub fn resolve(&mut self, rows: &mut [ProcessRow]) {
        for row in rows {
            row.user = self.name(row.uid);
        }
    }
}

fn lookup_user(uid: u32) -> Option<String> {
    let mut buffer = vec![0 as libc::c_char; 16 * 1024];
    // SAFETY: zeroed passwd is a valid out-parameter for getpwuid_r.
    let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result = std::ptr::null_mut();
    // SAFETY: all pointers are valid for the given buffer length.
    let status = unsafe {
        libc::getpwuid_r(
            uid,
            &mut entry,
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut result,
        )
    };
    if status != 0 || result.is_null() || entry.pw_name.is_null() {
        return None;
    }
    // SAFETY: getpwuid_r succeeded, so pw_name points into buffer.
    let name = unsafe { CStr::from_ptr(entry.pw_name) };
    Some(sanitize_bytes(name.to_bytes()))
}

#[cfg(test)]
mod tests;
