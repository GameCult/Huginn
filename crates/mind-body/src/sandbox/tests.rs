//! The one profile, and the box's side of a command. The tests that run `bwrap` run it as whoever runs the tests: on
//! Yggdrasil an unprivileged user, as `mind-<m>-box` is.

use super::*;

/// The profile, pinned: the whole tree read-only, a private `/tmp` and `/run`, the credentials hidden before her sandbox, the
/// scratch and each extra directory are bound back, the extra directories writable and bound before `--`, the network shared.
#[test]
fn the_profile_is_pinned() {
    let args = sandbox_args(Path::new("/var/lib/mind-x-box"), Path::new("/run/mind-x-box"), &[Path::new("/opt/commons/handoff")]);
    let expected: Vec<String> = "--ro-bind / / --dev /dev --proc /proc --tmpfs /tmp --tmpfs /run --ro-bind-try /run/systemd/resolve /run/systemd/resolve --ro-bind /run/mind-x-box /run/mind-x-box --bind /run/mind-x-box/claude-config /run/mind-x-box/claude-config --tmpfs /etc/gamecult --tmpfs /var/lib --bind /var/lib/mind-x-box /var/lib/mind-x-box --bind /opt/commons/handoff /opt/commons/handoff --clearenv --setenv PATH /opt/commons/bin:/usr/bin:/bin --setenv HOME /var/lib/mind-x-box --unshare-pid --unshare-ipc --unshare-uts --unshare-cgroup --cap-drop ALL --die-with-parent --new-session --chdir /var/lib/mind-x-box --"
        .split(' ')
        .map(String::from)
        .collect();
    assert_eq!(args, expected);
    let at = |needle: &str| args.iter().position(|arg| arg == needle).unwrap();
    assert!(at("/run") < at("/run/mind-x-box") && at("/var/lib") < at("/var/lib/mind-x-box"), "hidden first, bound back after");
    assert!(!args.windows(3).any(|w| w[0] == "--bind" && w[1] == "/run/mind-x-box"), "the scratch is read-only: {args:?}");
    assert!(!args.iter().any(|arg| arg == "--unshare-net" || arg == "--unshare-all"), "the network is the fence's");
}

#[test]
fn t_a2_box_profile_is_sandbox_args() {
    let (home, scratch, handoff, art) = (Path::new("/var/lib/mind-x-box"), Path::new("/run/mind-x-box"), Path::new("/opt/commons/handoff"), Path::new("/opt/commons/cast-art"));
    let paths = BoxPaths { home, scratch, extra_rw: &[handoff, art] };
    let argv = box_argv(&paths, "ls -la");
    let mut expected = vec!["/usr/bin/bwrap".to_owned()];
    expected.extend(sandbox_args(home, scratch, &[handoff, art]));
    expected.extend(["/bin/sh", "-c", "ls -la"].map(String::from));
    assert_eq!(argv, expected, "bwrap, the one profile with the two commons data dirs, then /bin/sh -c");
    let dashes = argv.iter().position(|arg| arg == "--").unwrap();
    for dir in COMMONS_RW {
        let bound = argv.windows(3).position(|w| w[0] == "--bind" && w[1] == dir && w[2] == dir).unwrap_or_else(|| panic!("{dir} is bound writable: {argv:?}"));
        assert!(bound < dashes);
    }
}

struct Box3 {
    _dir: tempfile::TempDir,
    home: PathBuf,
    scratch: PathBuf,
    handoff: PathBuf,
}

fn box3() -> Box3 {
    let dir = tempfile::tempdir().unwrap();
    let (home, scratch, handoff) = (dir.path().join("home"), dir.path().join("scratch"), dir.path().join("handoff"));
    for made in [&home, &scratch, &handoff] {
        std::fs::create_dir(made).unwrap();
    }
    Box3 { _dir: dir, home, scratch, handoff }
}

fn run(rig: &Box3, command: &str, timeout_s: u64) -> Value {
    let extra = [rig.handoff.as_path()];
    let mut answer = Vec::new();
    serve_box(json!({ "command": command, "timeout_s": timeout_s }).to_string().as_bytes(), &mut answer, &BoxPaths { home: &rig.home, scratch: &rig.scratch, extra_rw: &extra }).unwrap();
    serde_json::from_slice(&answer).unwrap()
}

fn has_bwrap() -> bool {
    let program = box_argv(&BoxPaths { home: Path::new("/"), scratch: Path::new("/"), extra_rw: &[] }, "true").swap_remove(0);
    Command::new(program).arg("--version").output().is_ok_and(|out| out.status.success())
}

/// Inside the box, the drain's files are not there: the unit's configuration, its credentials, its environment variables,
/// and her Persona's state.
#[test]
fn t_a2_box_hides_drain_files() {
    if !has_bwrap() {
        return eprintln!("no bwrap on this host: skipped");
    }
    let rig = box3();
    let receipt = run(&rig, "[ -z \"$(ls -A /etc/gamecult)\" ] && [ ! -e /run/credentials ] && [ ! -e /var/lib/mind-eureka ] && [ ! -e /var/lib/mind-heartbeat ] && [ -z \"${CREDENTIALS_DIRECTORY:-}\" ] && [ -z \"${USER:-}\" ] && [ -d \"$HOME\" ] && pwd", 20);
    assert_eq!(receipt["status"], "ok", "{receipt}");
    assert_eq!(receipt["stdout_tail"].as_str().map(str::trim), rig.home.to_str(), "the command runs in her box's home");
    // On a host where they exist outside, the box hides them; where they do not, the check above still holds.
    for outside in ["/etc/gamecult", "/var/lib/mind-eureka"] {
        eprintln!("{outside} outside the box: {}", if Path::new(outside).exists() { "present" } else { "absent" });
    }
}

/// A command that writes to a commons data dir lists the path it wrote in `wrote`, and only what it wrote.
#[test]
fn t_a2_box_commons_receipt() {
    if !has_bwrap() {
        return eprintln!("no bwrap on this host: skipped");
    }
    let rig = box3();
    std::fs::write(rig.handoff.join("old"), "before").unwrap();
    std::thread::sleep(Duration::from_millis(20));
    let target = rig.handoff.join("x");
    let receipt = run(&rig, &format!("echo made > {} && echo note > notes.txt", target.display()), 20);
    assert_eq!(receipt["status"], "ok", "{receipt}");
    let wrote: Vec<&str> = receipt["wrote"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(wrote.contains(&target.to_str().unwrap()), "{receipt}");
    assert!(wrote.contains(&rig.home.join("notes.txt").to_str().unwrap()), "her home is a writable bind too: {receipt}");
    assert!(!wrote.iter().any(|path| path.ends_with("/old")), "a file it did not write is not listed: {receipt}");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "made\n");
}

/// A command that fails is `error` with its exit; one that runs past its timeout is stopped and says so; a request that is no
/// request is refused before anything runs.
#[test]
fn the_box_says_what_went_wrong() {
    if !has_bwrap() {
        return eprintln!("no bwrap on this host: skipped");
    }
    let rig = box3();
    let failed = run(&rig, "echo oops >&2; exit 3", 20);
    assert_eq!((failed["status"].as_str(), failed["exit"].as_i64(), failed["stderr_tail"].as_str()), (Some("error"), Some(3), Some("oops\n")), "{failed}");
    let slow = run(&rig, "sleep 30", 1);
    assert_eq!(slow["status"], "error", "{slow}");
    assert!(slow["why"].as_str().unwrap().contains("ran past 1 s"), "{slow}");
    assert!(slow["duration_ms"].as_u64().unwrap() < 10_000, "stopped at its timeout: {slow}");
    let mut answer = Vec::new();
    serve_box(&b"not json"[..], &mut answer, &BoxPaths { home: &rig.home, scratch: &rig.scratch, extra_rw: &[] }).unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&answer).unwrap()["status"], "error");
}

/// The tail keeps the end of a long stream.
#[test]
fn a_tail_is_the_end() {
    let long: Vec<u8> = (0..20_000u32).map(|at| b'a' + (at % 26) as u8).collect();
    let kept = tail(Box::new(std::io::Cursor::new(long.clone())));
    assert_eq!(kept.as_bytes(), &long[long.len() - TAIL_BYTES..]);
}
