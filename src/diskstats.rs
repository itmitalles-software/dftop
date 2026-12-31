//! Block device counters from /proc/diskstats and static facts from sysfs.
//!
//! Sector counts in /proc/diskstats always use 512-byte units, independent of
//! the device's logical or hardware sector size (Documentation/block/stat.rst).
//! `hw_sector_size` is reported for information only.

use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    fs,
    io::Read,
    path::{Path, PathBuf},
};

use crate::{
    model::{Device, DeviceKind, DeviceRates},
    text::sanitize,
};

pub const SECTOR_BYTES: u64 = 512;
const MAX_SYSFS_READ: u64 = 4096;
const MAX_STACK_DEPTH: usize = 8;

/// Cumulative counters of one /proc/diskstats line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    pub reads: u64,
    pub sectors_read: u64,
    pub read_ms: u64,
    pub writes: u64,
    pub sectors_written: u64,
    pub write_ms: u64,
    pub in_flight: u64,
    pub io_ms: u64,
    pub weighted_ms: u64,
    pub discards: u64,
    pub discard_ms: u64,
    pub flushes: u64,
    pub flush_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub major: u32,
    pub minor: u32,
    pub name: String,
    pub counters: Counters,
}

/// Parse /proc/diskstats. Malformed, short or oddly named lines are skipped;
/// kernels before 4.18 have 14 fields, newer ones 18 or 20.
pub fn parse(text: &str) -> Vec<Line> {
    text.lines().filter_map(parse_line).collect()
}

fn parse_line(line: &str) -> Option<Line> {
    let fields: Vec<&str> = line.split_ascii_whitespace().collect();
    if fields.len() < 14 {
        return None;
    }
    let major = fields[0].parse().ok()?;
    let minor = fields[1].parse().ok()?;
    let name = fields[2];
    if !valid_name(name) {
        return None;
    }
    let mut numbers = [0u64; 17];
    for (slot, field) in numbers.iter_mut().zip(&fields[3..]) {
        *slot = field.parse().ok()?;
    }
    // Indexes follow Documentation/admin-guide/iostats.rst, starting at field 1.
    let optional = |index: usize| {
        if fields.len() > index + 3 {
            numbers[index]
        } else {
            0
        }
    };
    Some(Line {
        major,
        minor,
        name: name.to_owned(),
        counters: Counters {
            reads: numbers[0],
            sectors_read: numbers[2],
            read_ms: numbers[3],
            writes: numbers[4],
            sectors_written: numbers[6],
            write_ms: numbers[7],
            in_flight: numbers[8],
            io_ms: numbers[9],
            weighted_ms: numbers[10],
            discards: optional(11),
            discard_ms: optional(14),
            flushes: optional(15),
            flush_ms: optional(16),
        },
    })
}

/// Kernel block device names are short and never contain '/'. Anything else
/// is rejected before it is used to build sysfs paths.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() < 64
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && byte != b'/' && byte != b'\\')
}

/// The kernel prints the I/O and sector counters as `unsigned long`: 32 bits
/// on 32-bit kernels. A 32-bit build most likely runs on one.
const IO_COUNTERS_WRAP: bool = cfg!(target_pointer_width = "32");

/// Increase of a cumulative counter. The kernel prints the time fields
/// (read/write/io/weighted ticks) as 32-bit `%u` on every architecture, so
/// they wrap: weighted_ms about every 1.5 days at queue depth 32. With
/// `may_wrap`, a decrease from a value that fits in 32 bits counts as a wrap
/// when the wrapped increase is plausible (below 2^31); otherwise the device
/// was re-created or reset and `None` is returned.
fn counter_delta(old: u64, new: u64, may_wrap: bool) -> Option<u64> {
    if let Some(delta) = new.checked_sub(old) {
        return Some(delta);
    }
    let wrapped = (may_wrap && old <= u64::from(u32::MAX) && new <= u64::from(u32::MAX))
        .then(|| new + (1u64 << 32) - old)?;
    (wrapped < 1u64 << 31).then_some(wrapped)
}

/// Rates between two samples, or `None` if a cumulative counter went
/// backwards by more than a 32-bit wrap (device re-created, driver reset).
pub fn rates(previous: &Counters, current: &Counters, seconds: f64) -> Option<DeviceRates> {
    if !(seconds.is_finite() && seconds > 0.0) {
        return None;
    }
    let count = |old, new| counter_delta(old, new, IO_COUNTERS_WRAP);
    let ticks = |old, new| counter_delta(old, new, true);
    let reads = count(previous.reads, current.reads)?;
    let writes = count(previous.writes, current.writes)?;
    let sectors_read = count(previous.sectors_read, current.sectors_read)?;
    let sectors_written = count(previous.sectors_written, current.sectors_written)?;
    let read_ms = ticks(previous.read_ms, current.read_ms)?;
    let write_ms = ticks(previous.write_ms, current.write_ms)?;
    let io_ms = ticks(previous.io_ms, current.io_ms)?;
    let weighted_ms = ticks(previous.weighted_ms, current.weighted_ms)?;
    let milliseconds = seconds * 1000.0;
    let average = |ms: u64, count: u64| (count > 0).then_some(ms as f64 / count as f64);
    Some(DeviceRates {
        read_rate: (sectors_read.saturating_mul(SECTOR_BYTES)) as f64 / seconds,
        write_rate: (sectors_written.saturating_mul(SECTOR_BYTES)) as f64 / seconds,
        read_iops: reads as f64 / seconds,
        write_iops: writes as f64 / seconds,
        utilization_percent: (io_ms as f64 / milliseconds * 100.0).clamp(0.0, 100.0),
        await_ms: average(
            read_ms.saturating_add(write_ms),
            reads.saturating_add(writes),
        ),
        read_await_ms: average(read_ms, reads),
        write_await_ms: average(write_ms, writes),
        queue_depth: weighted_ms as f64 / milliseconds,
    })
}

/// Combined rates of physical whole disks. Partitions and stacked devices
/// (dm, md, loop, zram) are excluded because their I/O reappears below them.
/// Utilization is the busiest disk's value; await is weighted by I/O counts.
pub fn aggregate<'a>(devices: impl IntoIterator<Item = &'a Device>) -> Option<DeviceRates> {
    let mut total: Option<DeviceRates> = None;
    let (mut weighted, mut read_weighted, mut write_weighted) = (0.0, 0.0, 0.0);
    for device in devices
        .into_iter()
        .filter(|device| !device.partition && !device.kind.is_virtual())
    {
        let Some(rates) = &device.rates else {
            continue;
        };
        let sum = total.get_or_insert_with(DeviceRates::default);
        sum.read_rate += rates.read_rate;
        sum.write_rate += rates.write_rate;
        sum.read_iops += rates.read_iops;
        sum.write_iops += rates.write_iops;
        sum.queue_depth += rates.queue_depth;
        sum.utilization_percent = sum.utilization_percent.max(rates.utilization_percent);
        weighted += rates.await_ms.unwrap_or(0.0) * (rates.read_iops + rates.write_iops);
        read_weighted += rates.read_await_ms.unwrap_or(0.0) * rates.read_iops;
        write_weighted += rates.write_await_ms.unwrap_or(0.0) * rates.write_iops;
    }
    if let Some(sum) = &mut total {
        let ios = sum.read_iops + sum.write_iops;
        sum.await_ms = (ios > 0.0).then_some(weighted / ios);
        sum.read_await_ms = (sum.read_iops > 0.0).then_some(read_weighted / sum.read_iops);
        sum.write_await_ms = (sum.write_iops > 0.0).then_some(write_weighted / sum.write_iops);
    }
    total
}

/// Device facts from sysfs. `size_bytes` and `label` are refreshed every
/// sample; the rest is cached per device number.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Info {
    pub kind: DeviceKind,
    pub partition: bool,
    pub parent: Option<String>,
    pub model: Option<String>,
    pub vendor: Option<String>,
    pub label: Option<String>,
    pub size_bytes: Option<u64>,
    pub rotational: Option<bool>,
    pub removable: bool,
    pub hw_sector_size: Option<u32>,
}

pub struct Sysfs {
    root: PathBuf,
}

impl Default for Sysfs {
    fn default() -> Self {
        Self::at("/sys")
    }
}

impl Sysfs {
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn block(&self, name: &str) -> PathBuf {
        self.root.join("class/block").join(name)
    }

    fn read(&self, name: &str, file: &str) -> Option<String> {
        let value = read_bounded(&self.block(name).join(file))?;
        let value = value.trim();
        (!value.is_empty()).then(|| sanitize(value))
    }

    pub fn info(&self, name: &str) -> Info {
        let partition = self.block(name).join("partition").exists();
        let parent = if partition {
            fs::canonicalize(self.block(name))
                .ok()
                .and_then(|path| {
                    path.parent()
                        .and_then(Path::file_name)
                        .map(|name| name.to_string_lossy().into_owned())
                })
                .filter(|parent| valid_name(parent))
        } else {
            None
        };
        // Partitions have no queue; their disk's queue describes them.
        let disk = parent.as_deref().unwrap_or(name);
        let rotational =
            self.read(disk, "queue/rotational")
                .and_then(|value| match value.as_str() {
                    "0" => Some(false),
                    "1" => Some(true),
                    _ => None,
                });
        let kind = classify(disk, rotational, !self.slaves(disk).is_empty());
        let mut info = Info {
            kind,
            partition,
            model: self.read(disk, "device/model"),
            vendor: self
                .read(disk, "device/vendor")
                .filter(|vendor| vendor != "ATA"),
            label: None,
            size_bytes: None,
            rotational,
            removable: self.read(disk, "removable").as_deref() == Some("1"),
            hw_sector_size: self
                .read(disk, "queue/hw_sector_size")
                .and_then(|value| value.parse().ok()),
            parent,
        };
        self.refresh(name, &mut info);
        info
    }

    /// Re-read the facts that change while a device exists: media inserted
    /// into a card reader, lvextend or mdadm --grow, losetup on an existing
    /// loop device, a renamed dm device. Two small sysfs reads per device.
    pub fn refresh(&self, name: &str, info: &mut Info) {
        info.size_bytes = self
            .read(name, "size")
            .and_then(|value| value.parse::<u64>().ok())
            .map(|sectors| sectors.saturating_mul(SECTOR_BYTES));
        info.label = match info.kind {
            DeviceKind::Dm => self.read(name, "dm/name"),
            DeviceKind::Md => self.read(name, "md/level"),
            _ => None,
        };
    }

    /// Devices stacked on top of `name` (device mapper, MD), not including it.
    pub fn holders(&self, name: &str) -> Vec<String> {
        self.list(name, "holders")
    }

    /// Devices below `name`, for example a LUKS mapping's partition.
    pub fn slaves(&self, name: &str) -> Vec<String> {
        self.list(name, "slaves")
    }

    fn list(&self, name: &str, directory: &str) -> Vec<String> {
        let Ok(entries) = fs::read_dir(self.block(name).join(directory)) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .filter_map(Result::ok)
            .take(256)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| valid_name(name))
            .collect();
        names.sort();
        names
    }

    /// Members of every multi-device btrfs filesystem, from
    /// /sys/fs/btrfs/<uuid>/devices: member name -> all members, sorted.
    /// Single-device filesystems are left out.
    pub fn btrfs_members(&self) -> HashMap<String, Vec<String>> {
        let mut members = HashMap::new();
        let Ok(filesystems) = fs::read_dir(self.root.join("fs/btrfs")) else {
            return members;
        };
        for filesystem in filesystems.filter_map(Result::ok).take(256) {
            let Ok(devices) = fs::read_dir(filesystem.path().join("devices")) else {
                continue; // "features" and other non-filesystem entries
            };
            let mut names: Vec<String> = devices
                .filter_map(Result::ok)
                .take(256)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| valid_name(name))
                .collect();
            if names.len() < 2 {
                continue;
            }
            names.sort();
            for name in &names {
                members.insert(name.clone(), names.clone());
            }
        }
        members
    }

    /// Physical whole disks below a device: a partition's disk, or the disks
    /// below a dm/md stack. Shared subgraphs and cycles are visited once;
    /// depth, node count and leaves are bounded.
    pub fn backing_disks(&self, name: &str, infos: &HashMap<String, Info>) -> Vec<String> {
        self.backing_disks_cached(name, infos, &mut HashMap::new())
    }

    /// Reuse slave directory listings across all backing-device traversals
    /// within a sample. Each distinct sysfs directory is read once.
    pub fn backing_disks_cached(
        &self,
        name: &str,
        infos: &HashMap<String, Info>,
        slaves: &mut HashMap<String, Vec<String>>,
    ) -> Vec<String> {
        let mut found = BTreeSet::new();
        let mut queued = BTreeSet::from([name.to_owned()]);
        let mut pending = VecDeque::from([(name.to_owned(), 0)]);
        while let Some((device, depth)) = pending.pop_front() {
            if let Some(parent) = infos.get(&device).and_then(|info| info.parent.as_ref()) {
                if depth < MAX_STACK_DEPTH && queued.len() < 256 && queued.insert(parent.clone()) {
                    pending.push_back((parent.clone(), depth + 1));
                }
                continue;
            }
            let below = slaves
                .entry(device.clone())
                .or_insert_with(|| self.slaves(&device));
            if below.is_empty() {
                if found.len() < 64 {
                    found.insert(device);
                }
                continue;
            }
            if depth < MAX_STACK_DEPTH {
                for next in below.iter().take(256) {
                    if queued.len() < 256 && queued.insert(next.clone()) {
                        pending.push_back((next.clone(), depth + 1));
                    }
                }
            }
        }
        found.into_iter().collect()
    }

    /// The device itself, its partitions and everything stacked above them,
    /// including partitions of intermediate holders. `partitions` covers all
    /// devices in the sample, not just the starting disk.
    pub fn descendants(
        &self,
        name: &str,
        partitions: &HashMap<&str, Vec<String>>,
    ) -> BTreeSet<String> {
        self.descendants_cached(name, partitions, &mut HashMap::new())
    }

    /// `descendants` with a per-sample cache of holders listings, so each
    /// device's holders directory is read once per sample.
    pub fn descendants_cached(
        &self,
        name: &str,
        partitions: &HashMap<&str, Vec<String>>,
        holders: &mut HashMap<String, Vec<String>>,
    ) -> BTreeSet<String> {
        let mut found = BTreeSet::new();
        let mut queued = BTreeSet::from([name.to_owned()]);
        let mut pending = VecDeque::from([(name.to_owned(), 0)]);
        while let Some((device, depth)) = pending.pop_front() {
            found.insert(device.clone());
            if depth >= MAX_STACK_DEPTH {
                continue;
            }
            let above = holders
                .entry(device.clone())
                .or_insert_with(|| self.holders(&device));
            let parts = partitions
                .get(device.as_str())
                .map_or(&[][..], Vec::as_slice);
            // Breadth first reaches shared devices through their shortest
            // path; cycles and the pending queue are bounded along with visits.
            for next in parts.iter().take(256).chain(above.iter().take(256)) {
                if queued.len() < 256 && queued.insert(next.clone()) {
                    pending.push_back((next.clone(), depth + 1));
                }
            }
        }
        found
    }
}

/// `has_slaves`: the device is built on other block devices (sysfs slaves/).
fn classify(name: &str, rotational: Option<bool>, has_slaves: bool) -> DeviceKind {
    let digits_after = |prefix: &str| {
        name.strip_prefix(prefix)
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
    };
    if name.starts_with("loop") {
        DeviceKind::Loop
    } else if name.starts_with("zram") {
        DeviceKind::Zram
    } else if digits_after("ram") {
        DeviceKind::Ram
    } else if name.starts_with("dm-") {
        DeviceKind::Dm
    } else if digits_after("md") || name.starts_with("md_") {
        DeviceKind::Md
    } else if digits_after("sr") {
        DeviceKind::Optical
    } else if has_slaves
        || digits_after("zd")
        || digits_after("bcache")
        || digits_after("drbd")
        || digits_after("nbd")
    {
        // bcache, DRBD, ZFS volumes and network block devices: their I/O
        // reappears on the disks below them or is not local disk I/O.
        DeviceKind::Stacked
    } else if name.starts_with("nvme") {
        DeviceKind::Nvme
    } else {
        match rotational {
            Some(true) => DeviceKind::Hdd,
            Some(false) => DeviceKind::Ssd,
            None => DeviceKind::Other,
        }
    }
}

/// Read a small pseudo-file without trusting its reported length.
pub fn read_bounded(path: &Path) -> Option<String> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(MAX_SYSFS_READ)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests;
