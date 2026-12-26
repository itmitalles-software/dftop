use super::*;

const SAMPLE: &str = "\
 259       0 nvme0n1 1000 10 20000 300 2000 20 40000 600 0 800 900 0 0 0 0 50 5
 259       1 nvme0n1p1 900 0 18000 280 1900 0 38000 580 0 780 860 0 0 0 0 0 0
   8       0 sda 10 0 80 5 0 0 0 0 1 4 5
   7       0 loop0 1 0 2 0 0 0 0 0 0 0 0 0 0 0 0 0 0
 253       0 dm-0 5 0 10 1 6 0 12 2 0 3 3 0 0 0 0 0 0 0 0
   x       1 bad 1 2 3 4 5 6 7 8 9 10 11
   8      16 sdb 1 2 3
   8      32 ../evil 1 2 3 4 5 6 7 8 9 10 11
   8      48 sdc 1 2 3 4 5 6 7 8 9 10 -11

";

#[test]
fn parses_all_kernel_layouts_and_skips_odd_lines() {
    let lines = parse(SAMPLE);
    let names: Vec<_> = lines.iter().map(|line| line.name.as_str()).collect();
    assert_eq!(names, ["nvme0n1", "nvme0n1p1", "sda", "loop0", "dm-0"]);
    let nvme = &lines[0].counters;
    assert_eq!(nvme.reads, 1000);
    assert_eq!(nvme.sectors_read, 20000);
    assert_eq!(nvme.write_ms, 600);
    assert_eq!(nvme.io_ms, 800);
    assert_eq!(nvme.flushes, 50);
    assert_eq!(nvme.flush_ms, 5);
    // The 14-field layout of old kernels has no discard or flush fields.
    assert_eq!(lines[2].counters.in_flight, 1);
    assert_eq!(lines[2].counters.discards, 0);
    assert_eq!(parse("").len(), 0);
    assert_eq!(parse("\n\n   \n").len(), 0);
    assert!(!valid_name(".."));
    assert!(!valid_name("a/b"));
    assert!(valid_name("nvme0n1p1"));
    assert!(valid_name("cciss!c0d0"));
}

#[test]
fn rates_use_512_byte_sectors_and_reject_counter_resets() {
    let previous = Counters {
        reads: 100,
        sectors_read: 1000,
        read_ms: 50,
        writes: 10,
        sectors_written: 2000,
        write_ms: 40,
        io_ms: 100,
        weighted_ms: 90,
        ..Counters::default()
    };
    let current = Counters {
        reads: 300,
        sectors_read: 1000 + 2048,
        read_ms: 150,
        writes: 110,
        sectors_written: 2000 + 4096,
        write_ms: 440,
        io_ms: 600,
        weighted_ms: 1090,
        ..Counters::default()
    };
    let rates = rates(&previous, &current, 2.0).unwrap();
    assert_eq!(rates.read_rate, 2048.0 * 512.0 / 2.0);
    assert_eq!(rates.write_rate, 4096.0 * 512.0 / 2.0);
    assert_eq!(rates.read_iops, 100.0);
    assert_eq!(rates.write_iops, 50.0);
    assert_eq!(rates.utilization_percent, 25.0);
    assert_eq!(rates.await_ms, Some(500.0 / 300.0));
    assert_eq!(rates.read_await_ms, Some(0.5));
    assert_eq!(rates.write_await_ms, Some(4.0));
    assert_eq!(rates.queue_depth, 0.5);
    // A reset (device re-created) or a 32-bit wrap is never a negative rate.
    let reset = Counters {
        sectors_written: 5,
        ..current
    };
    assert_eq!(super::rates(&current, &reset, 1.0), None);
    let wrapped = Counters {
        reads: u64::from(u32::MAX) - 1,
        ..Counters::default()
    };
    assert_eq!(
        super::rates(&wrapped, &Counters::default(), 1.0),
        None,
        "a wrapped 32-bit counter is a reset"
    );
    // Idle intervals have no await rather than a division by zero.
    let idle = super::rates(&current, &current, 1.0).unwrap();
    assert_eq!(idle.await_ms, None);
    assert_eq!(idle.utilization_percent, 0.0);
    for seconds in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        assert_eq!(super::rates(&current, &current, seconds), None);
    }
    // io_ticks can exceed the interval slightly due to timing; clamp.
    let busy = Counters {
        io_ms: current.io_ms + 1500,
        ..current
    };
    assert_eq!(
        super::rates(&current, &busy, 1.0)
            .unwrap()
            .utilization_percent,
        100.0
    );
}

#[test]
fn aggregate_counts_only_physical_whole_disks() {
    let device = |name: &str, kind, partition, read| Device {
        name: name.into(),
        kind,
        partition,
        rates: Some(DeviceRates {
            read_rate: read,
            read_iops: 10.0,
            await_ms: Some(2.0),
            read_await_ms: Some(2.0),
            utilization_percent: read / 100.0,
            ..DeviceRates::default()
        }),
        ..Device::default()
    };
    let devices = [
        device("nvme0n1", DeviceKind::Nvme, false, 1000.0),
        device("nvme0n1p1", DeviceKind::Nvme, true, 1000.0),
        device("sda", DeviceKind::Hdd, false, 3000.0),
        device("dm-0", DeviceKind::Dm, false, 900.0),
        device("loop0", DeviceKind::Loop, false, 500.0),
        Device {
            name: "sdb".into(),
            kind: DeviceKind::Ssd,
            ..Device::default()
        },
    ];
    let total = aggregate(&devices).unwrap();
    assert_eq!(total.read_rate, 4000.0);
    assert_eq!(total.read_iops, 20.0);
    assert_eq!(total.utilization_percent, 30.0);
    assert_eq!(total.await_ms, Some(2.0));
    assert_eq!(total.write_await_ms, None);
    assert_eq!(aggregate(&devices[3..5]), None);
}

#[test]
fn sysfs_facts_partitions_and_stacks_from_a_fake_tree() {
    let root = std::env::temp_dir().join(format!("dwtop-sysfs-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let disk = root.join("devices/pci/nvme/nvme0n1");
    let part = disk.join("nvme0n1p2");
    let dm = root.join("devices/virtual/block/dm-0");
    for directory in [
        disk.join("queue"),
        disk.join("device"),
        disk.join("holders"),
        part.join("holders"),
        dm.join("dm"),
        dm.join("slaves"),
        dm.join("holders"),
        root.join("class/block"),
    ] {
        fs::create_dir_all(directory).unwrap();
    }
    fs::write(disk.join("queue/rotational"), "0\n").unwrap();
    fs::write(disk.join("queue/hw_sector_size"), "4096\n").unwrap();
    fs::write(disk.join("device/model"), "Fast SSD \x1b[2J  \n").unwrap();
    fs::write(disk.join("size"), "2048\n").unwrap();
    fs::write(disk.join("removable"), "0\n").unwrap();
    fs::write(part.join("partition"), "2\n").unwrap();
    fs::write(part.join("size"), "1024\n").unwrap();
    fs::write(dm.join("dm/name"), "luks-home\n").unwrap();
    std::os::unix::fs::symlink(&disk, root.join("class/block/nvme0n1")).unwrap();
    std::os::unix::fs::symlink(&part, root.join("class/block/nvme0n1p2")).unwrap();
    std::os::unix::fs::symlink(&dm, root.join("class/block/dm-0")).unwrap();
    std::os::unix::fs::symlink(&dm, part.join("holders/dm-0")).unwrap();
    std::os::unix::fs::symlink(&part, dm.join("slaves/nvme0n1p2")).unwrap();
    let sysfs = Sysfs::at(&root);
    let info = sysfs.info("nvme0n1");
    assert_eq!(info.kind, DeviceKind::Nvme);
    assert_eq!(info.model.as_deref(), Some("Fast SSD \\x1b[2J"));
    assert_eq!(info.size_bytes, Some(1024 * 1024));
    assert_eq!(info.hw_sector_size, Some(4096));
    let partition = sysfs.info("nvme0n1p2");
    assert!(partition.partition);
    assert_eq!(partition.parent.as_deref(), Some("nvme0n1"));
    assert_eq!(partition.rotational, Some(false));
    let mapper = sysfs.info("dm-0");
    assert_eq!(mapper.kind, DeviceKind::Dm);
    assert_eq!(mapper.label.as_deref(), Some("luks-home"));
    let infos: HashMap<_, _> = [
        ("nvme0n1".to_owned(), info),
        ("nvme0n1p2".to_owned(), partition),
        ("dm-0".to_owned(), mapper),
    ]
    .into();
    assert_eq!(sysfs.backing_disks("dm-0", &infos), ["nvme0n1"]);
    assert_eq!(sysfs.backing_disks("nvme0n1", &infos), ["nvme0n1"]);
    let descendants = sysfs.descendants(
        "nvme0n1",
        &HashMap::from([("nvme0n1", vec!["nvme0n1p2".into()])]),
    );
    assert_eq!(
        descendants.into_iter().collect::<Vec<_>>(),
        ["dm-0", "nvme0n1", "nvme0n1p2"]
    );
    // A missing device yields defaults instead of errors.
    assert_eq!(sysfs.info("sdz").kind, DeviceKind::Other);
    fs::remove_dir_all(&root).unwrap();
    assert_eq!(classify("md127", None, true), DeviceKind::Md);
    assert_eq!(classify("mdx", None, false), DeviceKind::Other);
    assert_eq!(classify("ram0", None, false), DeviceKind::Ram);
    assert_eq!(classify("zram0", None, false), DeviceKind::Zram);
    assert_eq!(classify("sda", Some(true), false), DeviceKind::Hdd);
    // Stacked devices without a dm/md name are virtual too.
    for name in ["zd0", "zd16", "bcache0", "drbd1", "nbd0"] {
        assert_eq!(
            classify(name, Some(false), false),
            DeviceKind::Stacked,
            "{name}"
        );
        assert!(DeviceKind::Stacked.is_virtual());
    }
    assert_eq!(classify("sdq", Some(false), true), DeviceKind::Stacked);
    assert_eq!(classify("nbdx", Some(false), false), DeviceKind::Ssd);
}

#[test]
fn time_fields_wrap_at_32_bits_without_dropping_throughput() {
    let near = u64::from(u32::MAX) - 999;
    let previous = Counters {
        reads: 10,
        sectors_read: 100,
        read_ms: near,
        io_ms: near,
        weighted_ms: near,
        ..Counters::default()
    };
    let current = Counters {
        reads: 20,
        sectors_read: 300,
        // Wrapped past 2^32: 1000 to the top, then 500.
        read_ms: 500,
        io_ms: 500,
        weighted_ms: 1500,
        ..Counters::default()
    };
    let rates = rates(&previous, &current, 2.0).expect("a tick wrap is not a reset");
    assert_eq!(rates.read_rate, 200.0 * 512.0 / 2.0);
    assert_eq!(rates.read_await_ms, Some(150.0));
    assert_eq!(rates.utilization_percent, 75.0);
    assert_eq!(rates.queue_depth, 1.25);
    // An implausible decrease (more than half the 32-bit range) is a reset.
    let reset = Counters {
        weighted_ms: 5,
        ..previous
    };
    assert_eq!(
        super::rates(
            &Counters {
                weighted_ms: 1_000_000_000,
                ..previous
            },
            &reset,
            1.0
        ),
        None
    );
    assert_eq!(counter_delta(u64::from(u32::MAX), 9, true), Some(10));
    assert_eq!(counter_delta(u64::from(u32::MAX), 9, false), None);
    assert_eq!(
        counter_delta(1 << 40, 9, true),
        None,
        "64-bit values never wrap"
    );
    assert_eq!(counter_delta(1000, 10, true), None);
}

#[test]
fn partitions_of_md_arrays_reach_the_disks_and_btrfs_members_are_listed() {
    let root = std::env::temp_dir().join(format!("dwtop-sysfs-md-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let block = root.join("class/block");
    let md = root.join("devices/virtual/block/md0");
    let part = md.join("md0p1");
    let dm = root.join("devices/virtual/block/dm-0");
    let dm_part = dm.join("dm-0p1");
    let mut disks = Vec::new();
    for name in ["sda", "sdb"] {
        let disk = root.join("devices/pci/ata").join(name);
        fs::create_dir_all(disk.join("holders")).unwrap();
        fs::write(disk.join("size"), "100\n").unwrap();
        disks.push(disk);
    }
    for directory in [
        md.join("slaves"),
        md.join("holders"),
        md.join("md"),
        part.join("holders"),
        dm.join("slaves"),
        dm.join("holders"),
        dm.join("dm"),
        dm_part.join("holders"),
        block.clone(),
        root.join("fs/btrfs/features"),
        root.join("fs/btrfs/1234-uuid/devices"),
        root.join("fs/btrfs/5678-uuid/devices"),
    ] {
        fs::create_dir_all(directory).unwrap();
    }
    for (name, disk) in ["sda", "sdb"].iter().zip(&disks) {
        let partition = disk.join(format!("{name}1"));
        fs::create_dir_all(partition.join("holders")).unwrap();
        fs::write(partition.join("partition"), "1\n").unwrap();
        std::os::unix::fs::symlink(disk, block.join(name)).unwrap();
        std::os::unix::fs::symlink(&partition, block.join(format!("{name}1"))).unwrap();
        std::os::unix::fs::symlink(&partition, md.join("slaves").join(format!("{name}1"))).unwrap();
        std::os::unix::fs::symlink(&md, partition.join("holders/md0")).unwrap();
        std::os::unix::fs::symlink(disk, root.join("fs/btrfs/1234-uuid/devices").join(name))
            .unwrap();
    }
    std::os::unix::fs::symlink(&disks[0], root.join("fs/btrfs/5678-uuid/devices/sda")).unwrap();
    fs::write(part.join("partition"), "1\n").unwrap();
    fs::write(dm_part.join("partition"), "1\n").unwrap();
    fs::write(md.join("md/level"), "raid1\n").unwrap();
    fs::write(md.join("size"), "100\n").unwrap();
    fs::write(dm.join("dm/name"), "vg-home\n").unwrap();
    fs::write(dm.join("size"), "50\n").unwrap();
    std::os::unix::fs::symlink(&md, block.join("md0")).unwrap();
    std::os::unix::fs::symlink(&part, block.join("md0p1")).unwrap();
    std::os::unix::fs::symlink(&dm, block.join("dm-0")).unwrap();
    std::os::unix::fs::symlink(&dm_part, block.join("dm-0p1")).unwrap();
    std::os::unix::fs::symlink(&part, dm.join("slaves/md0p1")).unwrap();
    std::os::unix::fs::symlink(&dm, part.join("holders/dm-0")).unwrap();
    let sysfs = Sysfs::at(&root);
    let infos: HashMap<String, Info> = [
        "sda", "sda1", "sdb", "sdb1", "md0", "md0p1", "dm-0", "dm-0p1",
    ]
    .into_iter()
    .map(|name| (name.to_owned(), sysfs.info(name)))
    .collect();
    assert_eq!(infos["md0p1"].parent.as_deref(), Some("md0"));
    assert_eq!(infos["md0"].kind, DeviceKind::Md);
    // LVM on md0p1 is backed by the array's disks, not by md0.
    assert_eq!(sysfs.backing_disks("dm-0", &infos), ["sda", "sdb"]);
    assert_eq!(sysfs.backing_disks("md0p1", &infos), ["sda", "sdb"]);
    assert_eq!(sysfs.backing_disks("dm-0p1", &infos), ["sda", "sdb"]);
    let partitions = HashMap::from([
        ("sda", vec!["sda1".into()]),
        ("sdb", vec!["sdb1".into()]),
        ("md0", vec!["md0p1".into()]),
        ("dm-0", vec!["dm-0p1".into()]),
    ]);
    let mut holders = HashMap::new();
    for (disk, partition) in [("sda", "sda1"), ("sdb", "sdb1")] {
        let descendants = sysfs.descendants_cached(disk, &partitions, &mut holders);
        assert_eq!(
            descendants,
            [disk, partition, "md0", "md0p1", "dm-0", "dm-0p1"]
                .map(str::to_owned)
                .into()
        );
        let usage = crate::model::DeviceUsage::from_filesystems(
            &[
                crate::model::Filesystem {
                    block_device: Some("md0p1".into()),
                    total_bytes: Some(100),
                    used_bytes: Some(50),
                    available_bytes: Some(50),
                    ..Default::default()
                },
                crate::model::Filesystem {
                    block_device: Some("dm-0p1".into()),
                    total_bytes: Some(40),
                    used_bytes: Some(10),
                    available_bytes: Some(30),
                    ..Default::default()
                },
            ],
            &descendants,
            false,
        );
        assert_eq!((usage.filesystems, usage.used_bytes), (2, 60));
        assert_eq!(usage.block_devices, ["md0p1", "dm-0p1"]);
        assert_eq!(usage.accounting_keys, ["md0p1", "dm-0p1"]);
    }
    // Size and dm name follow resizes and renames without a new device.
    let mut mapper = infos["dm-0"].clone();
    assert_eq!(
        (mapper.size_bytes, mapper.label.as_deref()),
        (Some(50 * 512), Some("vg-home"))
    );
    fs::write(dm.join("size"), "80\n").unwrap();
    fs::write(dm.join("dm/name"), "vg-data\n").unwrap();
    sysfs.refresh("dm-0", &mut mapper);
    assert_eq!(
        (mapper.size_bytes, mapper.label.as_deref()),
        (Some(80 * 512), Some("vg-data"))
    );
    // Only multi-device btrfs filesystems are listed, per member.
    let members = sysfs.btrfs_members();
    assert_eq!(members.len(), 2);
    assert_eq!(members["sdb"], ["sda", "sdb"]);
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn descendant_traversal_bounds_cycles_and_uses_shortest_shared_paths() {
    let sysfs = Sysfs::at(Path::new("/nonexistent-dwtop-sysfs"));
    let mut partitions = HashMap::from([
        ("root", vec!["shortcut".to_owned()]),
        ("shortcut", vec!["shared".to_owned()]),
        ("shared", vec!["tail1".to_owned()]),
        ("tail1", vec!["tail2".to_owned()]),
        ("tail2", vec!["tail3".to_owned()]),
        ("tail3", vec!["tail4".to_owned()]),
        ("tail4", vec!["tail5".to_owned()]),
        ("tail5", vec!["tail6".to_owned()]),
        ("tail6", vec!["too-deep".to_owned()]),
    ]);
    let mut holders = HashMap::from([
        ("root".into(), vec!["deep1".into()]),
        ("deep1".into(), vec!["deep2".into()]),
        ("deep2".into(), vec!["deep3".into()]),
        ("deep3".into(), vec!["deep4".into()]),
        ("deep4".into(), vec!["deep5".into()]),
        ("deep5".into(), vec!["deep6".into()]),
        ("deep6".into(), vec!["deep7".into()]),
        ("deep7".into(), vec!["shared".into()]),
        ("shared".into(), vec!["root".into()]),
    ]);
    let descendants = sysfs.descendants_cached("root", &partitions, &mut holders);
    assert_eq!(descendants.len(), 16);
    assert!(descendants.contains("tail6"));
    assert!(!descendants.contains("too-deep"));
    partitions.insert(
        "root",
        (0..1000).map(|index| format!("part{index}")).collect(),
    );
    let bounded = sysfs.descendants_cached("root", &partitions, &mut holders);
    assert_eq!(bounded.len(), 256);
}

#[test]
fn backing_traversal_visits_shared_graph_once_and_bounds_cycles() {
    let root = std::env::temp_dir().join(format!("dwtop-backing-dag-{}", std::process::id()));
    // Eight reconvergent levels used to expand to 6^8 recursive visits.
    for level in 0..8 {
        for branch in 0..6 {
            let name = format!("dm-{level}-{branch}");
            let dir = root.join("class/block").join(&name).join("slaves");
            fs::create_dir_all(&dir).unwrap();
            if level == 7 {
                fs::write(dir.join("sda"), "").unwrap();
            } else {
                for next in 0..6 {
                    fs::write(dir.join(format!("dm-{}-{next}", level + 1)), "").unwrap();
                }
            }
        }
    }
    let sysfs = Sysfs::at(&root);
    let infos = HashMap::new();
    let mut cache = HashMap::new();
    assert_eq!(
        sysfs.backing_disks_cached("dm-0-0", &infos, &mut cache),
        ["sda"]
    );
    assert_eq!(cache.len(), 44); // root + seven six-wide levels + leaf.
    let cached = cache.clone();
    // A second root shares all downstream listings. Remove the fixture to
    // prove a traversal can use those lists without rereading sysfs.
    fs::remove_dir_all(root.join("class/block/dm-1-0")).unwrap();
    assert_eq!(
        sysfs.backing_disks_cached("dm-1-0", &infos, &mut cache),
        ["sda"]
    );
    assert_eq!(cache, cached);
    // Cycles cannot fabricate a physical disk; a real sibling still wins.
    cache.insert("cycle-a".into(), vec!["cycle-b".into(), "sda".into()]);
    cache.insert("cycle-b".into(), vec!["cycle-a".into()]);
    assert_eq!(
        sysfs.backing_disks_cached("cycle-a", &infos, &mut cache),
        ["sda"]
    );
    // Fan-out bounds the queued nodes and retained physical leaves.
    cache.insert(
        "wide".into(),
        (0..300).map(|index| format!("disk-{index}")).collect(),
    );
    assert_eq!(
        sysfs.backing_disks_cached("wide", &infos, &mut cache).len(),
        64
    );
    fs::remove_dir_all(root).unwrap();
}
