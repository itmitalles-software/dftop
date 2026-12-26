use super::*;
use std::{
    collections::HashSet,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::ThreadId,
    time::Instant,
};

/// Paths below /hang block until the test releases them.
static RELEASED: Mutex<bool> = Mutex::new(false);

fn fake(path: &Path) -> Probe {
    if path.starts_with("/hang") {
        while !*RELEASED.lock().unwrap() {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    Probe {
        is_dir: Some(true),
        usage: Some(Usage {
            total: path.as_os_str().len() as u64,
            ..Usage::default()
        }),
    }
}

#[test]
fn healthy_samples_reuse_worker_threads_across_polls() {
    static PROBE_THREADS: Mutex<Option<HashSet<ThreadId>>> = Mutex::new(None);
    static RESOLVE_THREADS: Mutex<Option<HashSet<ThreadId>>> = Mutex::new(None);

    fn record_probe(path: &Path) -> Probe {
        PROBE_THREADS
            .lock()
            .unwrap()
            .get_or_insert_with(HashSet::new)
            .insert(std::thread::current().id());
        Probe {
            is_dir: Some(true),
            usage: Some(Usage {
                total: path.as_os_str().len() as u64,
                ..Usage::default()
            }),
        }
    }

    fn record_resolve(path: &Path) -> Option<PathBuf> {
        RESOLVE_THREADS
            .lock()
            .unwrap()
            .get_or_insert_with(HashSet::new)
            .insert(std::thread::current().id());
        Some(path.to_owned())
    }

    let mut prober = MountProber::new(record_probe, Duration::from_millis(100));
    let paths: Vec<PathBuf> = ["/a", "/bb", "/ccc", "/dddd"].map(PathBuf::from).into();
    for _ in 0..20 {
        let outcomes = prober.probe_all(&paths);
        assert!(
            outcomes
                .iter()
                .all(|outcome| matches!(outcome, Outcome::Done(_)))
        );
    }
    let probe_threads = PROBE_THREADS.lock().unwrap().take().unwrap();
    assert!(
        probe_threads.len() <= paths.len(),
        "expected worker reuse across 20 samples, saw {} threads",
        probe_threads.len()
    );

    let mut resolver = Resolver::new(record_resolve, Duration::from_millis(100));
    resolver.refresh = Duration::ZERO;
    for _ in 0..20 {
        assert_eq!(resolver.resolve(Path::new("/home")), Path::new("/home"));
    }
    let resolve_threads = RESOLVE_THREADS.lock().unwrap().take().unwrap();
    assert_eq!(
        resolve_threads.len(),
        1,
        "expected single warm resolver thread across 20 refreshes"
    );
}

#[test]
fn hung_mounts_are_reported_skipped_and_recovered() {
    let mut prober = MountProber::new(fake, Duration::from_millis(50));
    let paths: Vec<PathBuf> = ["/a", "/hang", "/bb", "/ccc"].map(PathBuf::from).into();
    let started = Instant::now();
    let first = prober.probe_all(&paths);
    assert!(matches!(first[0], Outcome::Done(probe) if probe.usage.unwrap().total == 2));
    assert_eq!(first[1], Outcome::NotResponding);
    // Mounts after the hung one are still probed by a new worker.
    assert!(matches!(first[2], Outcome::Done(probe) if probe.usage.unwrap().total == 3));
    assert!(matches!(first[3], Outcome::Done(_)));
    assert_eq!(prober.hung(), 1);
    // The hung mount is skipped without waiting again.
    let again_started = Instant::now();
    let second = prober.probe_all(&paths);
    assert_eq!(second[1], Outcome::NotResponding);
    assert!(again_started.elapsed() < Duration::from_millis(45));
    assert!(started.elapsed() < Duration::from_secs(5));
    // Once the call returns, the mount is probed again.
    *RELEASED.lock().unwrap() = true;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let third = prober.probe_all(&paths);
        if matches!(third[1], Outcome::Done(_)) {
            break;
        }
        assert!(Instant::now() < deadline, "hung mount never recovered");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(prober.hung(), 0);
    assert!(prober.probe_all(&[]).is_empty());
}

#[test]
fn many_slow_mounts_share_one_budget_and_keep_late_results() {
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    fn slow(_: &Path) -> Probe {
        CALLS.fetch_add(1, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(250));
        Probe {
            is_dir: Some(true),
            usage: Some(Usage {
                total: 123,
                ..Default::default()
            }),
        }
    }
    let paths: Vec<_> = (0..21)
        .map(|index| PathBuf::from(format!("/slow-{index}")))
        .collect();
    let mut prober = MountProber::new(slow, Duration::from_millis(20));
    let start = Instant::now();
    assert!(
        prober
            .probe_all(&paths)
            .iter()
            .all(|result| *result == Outcome::NotResponding)
    );
    // An old per-path timeout takes at least 420 ms here. Two sampling
    // passes model the constructor baseline plus first helper reply.
    assert!(start.elapsed() < Duration::from_millis(150));
    prober.probe_all(&paths);
    assert!(start.elapsed() < Duration::from_millis(200));
    let first_path = paths[0].clone();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let result = prober.probe_all(std::slice::from_ref(&first_path));
        if matches!(result[0], Outcome::Done(probe) if probe.usage.unwrap().total == 123) {
            break;
        }
        assert!(Instant::now() < deadline, "late result was discarded");
        std::thread::sleep(Duration::from_millis(5));
    }
    // The first path was not retried while waiting or when accepting its
    // result. The two original passes launch no more than sixteen calls.
    assert!(CALLS.load(Ordering::Relaxed) <= MAX_CONCURRENT * 2);
}

#[test]
fn pending_paths_are_unique_bounded_and_later_mounts_get_a_turn() {
    static RELEASE: AtomicBool = AtomicBool::new(false);
    const PATHS: usize = MAX_HUNG + 11;
    static CALLS: [AtomicUsize; PATHS] = [const { AtomicUsize::new(0) }; PATHS];
    struct Release;
    impl Drop for Release {
        fn drop(&mut self) {
            RELEASE.store(true, Ordering::Release);
        }
    }
    fn blocked(path: &Path) -> Probe {
        let index: usize = path.file_name().unwrap().to_str().unwrap().parse().unwrap();
        CALLS[index].fetch_add(1, Ordering::Relaxed);
        while !RELEASE.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(2));
        }
        Probe {
            is_dir: Some(true),
            usage: Some(Usage {
                total: index as u64,
                ..Default::default()
            }),
        }
    }
    let _release = Release;
    let mut paths: Vec<_> = (0..PATHS)
        .map(|index| PathBuf::from(format!("/{index}")))
        .collect();
    paths.push(paths[0].clone()); // Duplicate mounts still own one call.
    let mut prober = MountProber::new(blocked, Duration::from_millis(10));
    for _ in 0..MAX_HUNG {
        prober.probe_all(&paths);
        assert!(prober.hung() <= MAX_HUNG);
        if prober.hung() == MAX_HUNG {
            break;
        }
    }
    assert_eq!(prober.hung(), MAX_HUNG);
    assert!(CALLS.iter().all(|calls| calls.load(Ordering::Relaxed) <= 1));
    // All blocked lanes are full: no new thread and no repeated wait.
    let start = Instant::now();
    prober.probe_all(&paths);
    assert!(start.elapsed() < Duration::from_millis(50));
    RELEASE.store(true, Ordering::Release);
    let deadline = Instant::now() + Duration::from_secs(2);
    while CALLS[PATHS - 1].load(Ordering::Relaxed) == 0 {
        prober.probe_all(&paths);
        assert!(
            Instant::now() < deadline,
            "later mount starved after lanes freed"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(
        CALLS[MAX_HUNG..]
            .iter()
            .all(|calls| calls.load(Ordering::Relaxed) > 0)
    );
    // Drain outstanding results even when the caller removed every mount.
    while prober.hung() > 0 {
        prober.probe_all(&[]);
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn quick_mount_after_slow_lanes_is_not_starved() {
    static RELEASE: AtomicBool = AtomicBool::new(false);
    fn mixed(path: &Path) -> Probe {
        while path != Path::new("/ready") && !RELEASE.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(2));
        }
        Probe {
            is_dir: Some(true),
            usage: Some(Usage {
                total: 42,
                ..Default::default()
            }),
        }
    }
    let mut paths: Vec<_> = (0..MAX_CONCURRENT * 2)
        .map(|index| PathBuf::from(format!("/slow/{index}")))
        .collect();
    paths.push(PathBuf::from("/ready"));
    let mut prober = MountProber::new(mixed, Duration::from_millis(10));
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let result = prober.probe_all(&paths);
        if matches!(result.last(), Some(Outcome::Done(probe)) if probe.usage.unwrap().total == 42) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "quick mount behind slow paths starved"
        );
    }
    RELEASE.store(true, Ordering::Release);
}

#[test]
fn resolver_uses_the_lexical_path_until_resolution_answers() {
    fn slow(path: &Path) -> Option<PathBuf> {
        std::thread::sleep(Duration::from_millis(100));
        Some(Path::new("/var").join(path.strip_prefix("/").unwrap()))
    }
    let mut resolver = Resolver::new(slow, Duration::from_millis(10));
    assert_eq!(
        resolver.resolve(Path::new("/home/./tim")),
        Path::new("/home/tim")
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while resolver.resolve(Path::new("/home/./tim")) != Path::new("/var/home/./tim") {
        assert!(Instant::now() < deadline, "resolution never arrived");
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut real = Resolver::default();
    assert_eq!(
        real.resolve(Path::new("/nonexistent-dwtop/x")),
        Path::new("/nonexistent-dwtop/x")
    );
    assert_eq!(
        resolve_with_timeout(Path::new("/"), Duration::from_secs(2)),
        Some(PathBuf::from("/"))
    );
}

#[test]
fn missing_mount_metadata_is_unknown_not_a_confirmed_file() {
    let missing = std::env::temp_dir().join(format!("dwtop-missing-mount-{}", std::process::id()));
    assert!(!missing.exists());
    assert_eq!(
        probe_mount(&missing),
        Probe {
            is_dir: None,
            usage: None
        }
    );
    assert_eq!(probe_mount(Path::new("/dev/null")).is_dir, Some(false));
    assert_eq!(probe_mount(Path::new("/tmp")).is_dir, Some(true));
}

#[test]
fn resolver_bounds_workers_across_changes_and_recovers_late_answers() {
    static RELEASE: AtomicBool = AtomicBool::new(false);
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    struct Release;
    impl Drop for Release {
        fn drop(&mut self) {
            RELEASE.store(true, Ordering::Release);
        }
    }
    fn blocked(path: &Path) -> Option<PathBuf> {
        CALLS.fetch_add(1, Ordering::Relaxed);
        while !RELEASE.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(1));
        }
        Some(Path::new("/resolved").join(path.strip_prefix("/").unwrap()))
    }
    let _release = Release;
    let mut resolver = Resolver::new(blocked, Duration::from_millis(5));
    for index in 0..MAX_RESOLVERS * 3 {
        let path = PathBuf::from(format!("/root-{index}"));
        assert_eq!(resolver.resolve(&path), path);
        assert!(resolver.pending.len() <= MAX_RESOLVERS);
    }
    for _ in 0..20 {
        resolver.resolve(Path::new("/root-0"));
        resolver.resolve(Path::new("/root-1"));
    }
    assert_eq!(resolver.pending.len(), MAX_RESOLVERS);
    let start_deadline = Instant::now() + Duration::from_secs(2);
    while CALLS.load(Ordering::Relaxed) < MAX_RESOLVERS {
        assert!(
            Instant::now() < start_deadline,
            "resolver worker did not start"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(CALLS.load(Ordering::Relaxed), MAX_RESOLVERS);
    RELEASE.store(true, Ordering::Release);
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let resolved = resolver.resolve(Path::new("/root-0"));
        if resolver.pending.is_empty() {
            assert_eq!(resolved, Path::new("/resolved/root-0"));
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(CALLS.load(Ordering::Relaxed), MAX_RESOLVERS);
    assert_eq!(
        resolver.resolve(Path::new("/new")),
        Path::new("/resolved/new")
    );
    assert_eq!(CALLS.load(Ordering::Relaxed), MAX_RESOLVERS + 1);
}

#[test]
fn resolver_refreshes_retargeted_symlinks_and_initially_missing_paths() {
    let root = std::env::temp_dir().join(format!("dwtop-resolver-refresh-{}", std::process::id()));
    fs::create_dir_all(root.join("a")).unwrap();
    fs::create_dir_all(root.join("b")).unwrap();
    let link = root.join("link");
    std::os::unix::fs::symlink(root.join("a"), &link).unwrap();
    let mut resolver = Resolver {
        refresh: Duration::ZERO,
        ..Resolver::default()
    };
    assert_eq!(resolver.resolve(&link), root.join("a"));
    fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(root.join("b"), &link).unwrap();
    assert_eq!(resolver.resolve(&link), root.join("b"));
    let missing = link.join("new");
    assert_eq!(resolver.resolve(&missing), missing);
    fs::create_dir(root.join("b/new")).unwrap();
    assert_eq!(resolver.resolve(&missing), root.join("b/new"));
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn resolver_keeps_last_known_result_during_a_stalled_refresh() {
    static RELEASE: AtomicBool = AtomicBool::new(false);
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    struct Release;
    impl Drop for Release {
        fn drop(&mut self) {
            RELEASE.store(true, Ordering::Release);
        }
    }
    fn changing(_: &Path) -> Option<PathBuf> {
        if CALLS.fetch_add(1, Ordering::Relaxed) == 0 {
            return Some("/first".into());
        }
        while !RELEASE.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(1));
        }
        Some("/second".into())
    }
    let _release = Release;
    let mut resolver = Resolver::new(changing, Duration::from_millis(10));
    resolver.refresh = Duration::ZERO;
    assert_eq!(resolver.resolve(Path::new("/link")), Path::new("/first"));
    assert_eq!(resolver.resolve(Path::new("/link")), Path::new("/first"));
    assert_eq!(resolver.resolve(Path::new("/link")), Path::new("/first"));
    assert_eq!(CALLS.load(Ordering::Relaxed), 2);
    RELEASE.store(true, Ordering::Release);
    let deadline = Instant::now() + Duration::from_secs(2);
    while resolver.resolve(Path::new("/link")) != Path::new("/second") {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn resolver_completed_cache_is_bounded() {
    fn ready(path: &Path) -> Option<PathBuf> {
        Some(path.to_owned())
    }
    let mut resolver = Resolver::new(ready, Duration::from_millis(200));
    for index in 0..MAX_RESOLVED_PATHS * 2 {
        let path = PathBuf::from(format!("/root-{index}"));
        assert_eq!(resolver.resolve(&path), path);
        assert!(resolver.cached.len() <= MAX_RESOLVED_PATHS);
    }
    assert!(resolver.pending.is_empty());
}

#[test]
fn one_shot_timeouts_keep_worker_slots_until_real_completion() {
    static WORKERS: AtomicUsize = AtomicUsize::new(0);
    static RELEASE: AtomicBool = AtomicBool::new(false);
    struct Release;
    impl Drop for Release {
        fn drop(&mut self) {
            RELEASE.store(true, Ordering::Release);
        }
    }
    let _release = Release;
    assert!(run_with_timeout_in_pool(|| 1, Duration::ZERO, &WORKERS).is_none());
    assert_eq!(WORKERS.load(Ordering::Acquire), 0);
    for _ in 0..MAX_ONE_SHOT_WORKERS {
        assert!(
            run_with_timeout_in_pool(
                || {
                    while !RELEASE.load(Ordering::Acquire) {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    42
                },
                Duration::from_millis(2),
                &WORKERS
            )
            .is_none()
        );
    }
    assert_eq!(WORKERS.load(Ordering::Acquire), MAX_ONE_SHOT_WORKERS);
    // A dropped/timed-out reply cannot open another lane.
    assert!(run_with_timeout_in_pool(|| 1, Duration::from_secs(1), &WORKERS).is_none());
    RELEASE.store(true, Ordering::Release);
    let deadline = Instant::now() + Duration::from_secs(2);
    while WORKERS.load(Ordering::Acquire) > 0 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(
        run_with_timeout_in_pool(|| 7, Duration::from_secs(1), &WORKERS),
        Some(7)
    );
}

#[test]
fn inaccessible_parent_does_not_turn_a_directory_mount_into_a_file() {
    use std::os::unix::fs::PermissionsExt;
    // Root bypasses fixture permissions; the unprivileged suite exercises
    // the actual EACCES path, while unknown-metadata tests also run as root.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let root = std::env::temp_dir().join(format!("dwtop-probe-permissions-{}", std::process::id()));
    fs::create_dir_all(root.join("mount")).unwrap();
    struct Fixture(PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _fixture = Fixture(root.clone());
    fs::set_permissions(&root, fs::Permissions::from_mode(0o0)).unwrap();
    assert_eq!(
        probe_mount(&root.join("mount")),
        Probe {
            is_dir: None,
            usage: None
        }
    );
}
