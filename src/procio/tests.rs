use super::*;
use std::time::Duration;

#[test]
fn io_parsing_requires_storage_counters_and_tolerates_odd_lines() {
    let text = "rchar: 10\nwchar: 20\nsyscr: 1\nsyscw: 2\nread_bytes: 4096\n\
                write_bytes: 8192\ncancelled_write_bytes: 512\n";
    assert_eq!(
        parse_io(text),
        Some(IoCounters {
            rchar: 10,
            wchar: 20,
            read_bytes: 4096,
            write_bytes: 8192,
            cancelled_write_bytes: 512,
        })
    );
    // Without CONFIG_TASK_IO_ACCOUNTING only character counters exist.
    assert_eq!(parse_io("rchar: 10\nwchar: 20\n"), None);
    assert_eq!(parse_io(""), None);
    let odd = "garbage\nread_bytes: -1\nread_bytes:  7 \nwrite_bytes:9\nnew_field: 3\n";
    assert_eq!(
        parse_io(odd).map(|c| (c.read_bytes, c.write_bytes, c.cancelled_write_bytes)),
        Some((7, 9, 0))
    );
}

#[test]
fn stat_names_with_spaces_and_parentheses() {
    let line =
        b"1234 (my (odd) name) S 1 1234 1234 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 98765 1000 10";
    assert_eq!(parse_stat(line), Some(("my (odd) name".to_owned(), 98765)));
    assert_eq!(
        parse_stat(b"1 (a\x1bb) S 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 5")
            .unwrap()
            .0,
        "a\\x1bb"
    );
    assert_eq!(parse_stat(b"1 (short) S 0"), None);
    assert_eq!(parse_stat(b"no parentheses"), None);
    assert_eq!(parse_stat(b") reversed ("), None);
}

#[test]
fn deltas_reject_counter_decreases() {
    let old = IoCounters {
        read_bytes: 10,
        write_bytes: 10,
        ..IoCounters::default()
    };
    let new = IoCounters {
        read_bytes: 15,
        write_bytes: 30,
        ..IoCounters::default()
    };
    assert_eq!(delta(&old, &new).unwrap().write_bytes, 20);
    assert_eq!(delta(&new, &old), None);
}

#[test]
fn hidepid_options_and_thread_deltas() {
    let none = |_| false;
    assert_eq!(hidepid_from_options("rw,nosuid", none), Hidepid::Off);
    assert_eq!(
        hidepid_from_options("rw,hidepid=1", none),
        Hidepid::NoAccess
    );
    assert_eq!(
        hidepid_from_options("rw,hidepid=noaccess", none),
        Hidepid::NoAccess
    );
    assert_eq!(
        hidepid_from_options("rw,hidepid=2", none),
        Hidepid::Invisible
    );
    assert_eq!(
        hidepid_from_options("hidepid=invisible,subset=pid", none),
        Hidepid::Invisible
    );
    assert_eq!(
        hidepid_from_options("hidepid=ptraceable", none),
        Hidepid::Invisible
    );
    assert_eq!(hidepid_from_options("hidepid=0", none), Hidepid::Off);
    // Members of the gid= group see everything.
    assert_eq!(
        hidepid_from_options("hidepid=2,gid=27", |gid| gid == 27),
        Hidepid::Off
    );
    assert_eq!(
        hidepid_from_options("hidepid=2,gid=27", |gid| gid == 4),
        Hidepid::Invisible
    );

    let table = ProcessTable::new("/proc", false);
    let ticks = table.clock_ticks;
    let thread = |start_seconds: f64, read: u64| Thread {
        start: (start_seconds * ticks) as u64,
        counters: IoCounters {
            read_bytes: read,
            ..IoCounters::default()
        },
    };
    let before: HashMap<u32, Thread> = [(10, thread(5.0, 1000)), (11, thread(6.0, 50))].into();
    let now: HashMap<u32, Thread> = [
        (10, thread(5.0, 1500)), // +500
        // 11 exited: its last interval is lost (documented).
        (12, thread(20.0, 300)), // started after the read at 10 s: all of it
        (13, thread(2.0, 7000)), // existed before but was not read: nothing
        (14, thread(30.0, 0)),
    ]
    .into();
    assert_eq!(table.thread_change(&before, 10.0, &now).read_bytes, 800);
    // A reused thread ID with another start time counts as a new thread.
    let reused: HashMap<u32, Thread> = [(10, thread(25.0, 40))].into();
    assert_eq!(table.thread_change(&before, 10.0, &reused).read_bytes, 40);
    let stat = b"1234 (a) S 1 1234 1234 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 7 0 98765 1000 10";
    assert_eq!(parse_num_threads(stat), Some(7));
}

#[test]
fn running_helper_refreshes_hidepid_and_commands_and_fails_closed() {
    let root = std::env::temp_dir().join(format!("dwtop-hidepid-refresh-{}", std::process::id()));
    fs::create_dir_all(root.join("self")).unwrap();
    fs::create_dir_all(root.join("42")).unwrap();
    let metadata = root.join("self/mountinfo");
    let policy = |options: &str| {
        fs::write(
            &metadata,
            format!("1 0 0:5 / {} rw - proc proc rw,{options}\n", root.display()),
        )
        .unwrap();
    };
    fs::write(
        root.join("42/stat"),
        b"42 (peer) S 1 42 42 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 98765 1000 10",
    )
    .unwrap();
    fs::write(root.join("42/io"), b"read_bytes: 12\nwrite_bytes: 34\n").unwrap();
    fs::write(root.join("42/cmdline"), b"peer\0private argument\0").unwrap();
    policy("hidepid=0");
    let mut table = ProcessTable::for_helper(&root);
    table.own_uid = unsafe { libc::getuid() }.wrapping_add(1);
    for (options, visible, private) in [
        ("hidepid=0", true, true),
        ("hidepid=1", true, false),
        ("hidepid=2", false, false),
        ("hidepid=1", true, false),
        ("hidepid=0", true, true),
        ("hidepid=2,gid=4294967294", false, false),
    ] {
        policy(options);
        let (rows, access) = table.sample(true);
        assert_eq!(!rows.is_empty(), visible, "{options}: {access:?}");
        assert_eq!(
            rows.iter()
                .any(|row| row.command.contains("private argument")),
            private,
            "{options}"
        );
    }
    // A changed gid exemption is applied by the same table, not a restart.
    policy(&format!("hidepid=2,gid={}", unsafe { libc::getgid() }));
    assert!(table.sample(true).0[0].command.contains("private argument"));
    fs::remove_file(&metadata).unwrap();
    assert!(
        table.sample(true).0.is_empty(),
        "unreadable policy must not disclose foreign rows"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn escaped_process_commands_have_an_aggregate_serialized_budget() {
    let root = std::env::temp_dir().join(format!("dwtop-process-budget-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    for pid in 1..=850 {
        let path = root.join(pid.to_string());
        fs::create_dir_all(&path).unwrap();
        fs::write(
            path.join("stat"),
            format!("{pid} (peer) S 1 42 42 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 98765 1000 10"),
        )
        .unwrap();
        fs::write(path.join("io"), b"read_bytes: 12\nwrite_bytes: 34\n").unwrap();
        fs::write(path.join("cmdline"), [255u8; 4096]).unwrap();
    }
    let mut table = ProcessTable::for_helper(&root);
    let (rows, access) = table.sample(true);
    assert!(rows.len() < 850 && !rows.is_empty());
    assert_eq!(access.readable, 850);
    assert_eq!(access.omitted + rows.len(), 850);
    assert!(access.message.contains("process data truncated"));
    assert!(serde_json::to_vec(&rows).unwrap().len() <= MAX_PROCESS_JSON_BYTES + 1);
    assert_eq!(
        table.previous.len(),
        rows.len(),
        "cached commands obey the same budget"
    );
    assert!(
        table.sample(true).1.omitted > 0,
        "the next sample keeps collecting"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn reaped_children_are_not_charged_to_the_parent() {
    // A shell runs dd and reaps it; the kernel then adds dd's lifetime
    // I/O to the shell's /proc/PID/io total. The shell itself writes
    // nothing. The file lives below target/, not on a tmpfs /tmp, where
    // writes are not storage I/O.
    const MIB: u64 = 1024 * 1024;
    let file = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!("dwtop-child-io-{}", std::process::id()));
    let script = format!(
        "sleep 0.5; dd if=/dev/zero of='{}' bs=1M count=8 conv=fsync status=none; sleep 10",
        file.display()
    );
    let Ok(mut shell) = std::process::Command::new("sh")
        .args(["-c", &script])
        .spawn()
    else {
        return;
    };
    let pid = shell.id();
    let total = || {
        read_text(&Path::new("/proc").join(pid.to_string()).join("io"))
            .ok()
            .and_then(|text| parse_io(&text))
            .map_or(0, |counters| counters.write_bytes)
    };
    let mut table = ProcessTable::new("/proc", false);
    std::thread::sleep(Duration::from_millis(100));
    table.sample(false);
    let started = Instant::now();
    let deadline = started + Duration::from_secs(20);
    while total() < 8 * MIB && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    let reaped = total() >= 8 * MIB;
    let (rows, _) = table.sample(false);
    let elapsed = started.elapsed().as_secs_f64();
    let _ = shell.kill();
    let _ = shell.wait();
    let _ = fs::remove_file(&file);
    if !reaped {
        return; // No write accounting here (or dd missing).
    }
    let row = rows.iter().find(|row| row.pid == pid).expect("shell row");
    assert!(row.write_bytes >= 8 * MIB, "{row:?}");
    let charged = row.write_rate.expect("rate") * elapsed;
    assert!(
        charged < MIB as f64,
        "reaped child's I/O charged to the shell: {charged}"
    );
}

#[test]
fn own_process_writes_are_measured_between_samples() {
    let mut table = ProcessTable::new("/proc", true);
    let (rows, access) = table.sample(false);
    let me = std::process::id();
    assert!(rows.iter().any(|row| row.pid == me), "own process missing");
    assert!(access.readable > 0);
    let row = rows.iter().find(|row| row.pid == me).unwrap();
    assert_eq!(row.read_rate, None, "first sample has no rates");
    assert!(!row.user.is_empty());
    let (rows, _) = table.sample(false);
    let row = rows.iter().find(|row| row.pid == me).unwrap();
    assert!(row.read_rate.is_some() && row.write_rate.is_some());
    assert!(row.command.contains("dwtop") || row.command.starts_with('['));
}
