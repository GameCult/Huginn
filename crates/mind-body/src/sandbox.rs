//! Her box (map 16.38.5, 16.38.17; ruling `eureka-body:ruling:sandbox-network`): the one bubblewrap profile, and the box's side
//! of a shell command.
//!
//! `sandbox_args` is the profile her leased Persona session ran under, with the commons data dirs she may write bound back
//! read-write. `run_box` is what `mind-persona box-exec` does for one connection to `mind-box-<m>.socket`: read one request,
//! run its command under the profile with a timeout, answer one receipt. It runs as `mind-<m>-box`, whose fence chain admits the
//! public internet and nothing on this host, so the boundary is the operating system's: nothing here filters a command.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::self_run::CONFIG_DIR_NAME;

/// The commons data dirs her box writes: shared hand-offs and the cast's art. The rest of `/opt/commons` is read-only to her.
pub const COMMONS_RW: [&str; 2] = ["/opt/commons/handoff", "/opt/commons/cast-art"];
/// The longest a command may run.
pub(crate) const TIMEOUT_MAX_S: u64 = 120;
/// How much of each output stream the receipt keeps: its tail.
pub(crate) const TAIL_BYTES: usize = 4096;
/// The most paths the receipt lists as written, and the most entries a walk for them visits.
const WROTE_MAX: usize = 64;
const WALK_MAX: usize = 20_000;

/// The bubblewrap arguments up to the program: the whole filesystem read-only, a private `/tmp` and `/run`, the scratch
/// directory read-only with only its `claude-config` writable (nothing can create, replace or link a file where the organ
/// writes), her sandbox writable, each of `extra_rw` writable, her unit's credentials (`/etc/gamecult`, the other `/var/lib`
/// directories, everything under `/run`) hidden, a clean environment (`--clearenv` with only `PATH` and `HOME`), isolated
/// PID/IPC/UTS/cgroup namespaces, all capabilities dropped, and the child dead when its parent is. The network is shared:
/// what it reaches is the uid fence's (gamecult-ops `mind-fence.service`). The boundary is the operating system's, not a
/// pattern list (ruling `eureka-body:ruling:persona-git-personal-sandbox`).
pub(crate) fn sandbox_args(sandbox: &Path, scratch: &Path, extra_rw: &[&Path]) -> Vec<String> {
    let (sandbox, scratch) = (sandbox.to_string_lossy(), scratch.to_string_lossy());
    let config = scratch.to_string() + "/" + CONFIG_DIR_NAME;
    let mut args: Vec<String> = [
        "--ro-bind", "/", "/",
        "--dev", "/dev",
        "--proc", "/proc",
        "--tmpfs", "/tmp",
        "--tmpfs", "/run",
        "--ro-bind-try", "/run/systemd/resolve", "/run/systemd/resolve",
        "--ro-bind", &scratch, &scratch,
        "--bind", &config, &config,
        "--tmpfs", "/etc/gamecult",
        "--tmpfs", "/var/lib",
        "--bind", &sandbox, &sandbox,
    ]
    .map(String::from)
    .to_vec();
    for path in extra_rw {
        let path = path.to_string_lossy().into_owned();
        args.extend(["--bind".to_owned(), path.clone(), path]);
    }
    args.extend(
        [
            "--clearenv",
            "--setenv", "PATH", "/opt/commons/bin:/usr/bin:/bin",
            "--setenv", "HOME", &sandbox,
            "--unshare-pid",
            "--unshare-ipc",
            "--unshare-uts",
            "--unshare-cgroup",
            "--cap-drop", "ALL",
            "--die-with-parent",
            "--new-session",
            "--chdir", &sandbox,
            "--",
        ]
        .map(String::from),
    );
    args
}

/// Where a box command runs: her box's home (writable, the working directory), its scratch (read-only, the unit's runtime
/// directory) and the other directories it may write.
pub struct BoxPaths<'a> {
    pub home: &'a Path,
    pub scratch: &'a Path,
    pub extra_rw: &'a [&'a Path],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BoxRequest {
    command: String,
    #[serde(default)]
    timeout_s: Option<u64>,
}

/// The whole argv `run_box` executes for `command`: `/usr/bin/bwrap`, the profile, then `/bin/sh -c command`.
pub(crate) fn box_argv(paths: &BoxPaths<'_>, command: &str) -> Vec<String> {
    let mut argv = vec!["/usr/bin/bwrap".to_owned()];
    argv.extend(sandbox_args(paths.home, paths.scratch, paths.extra_rw));
    argv.extend(["/bin/sh".to_owned(), "-c".to_owned(), command.to_owned()]);
    argv
}

/// One shell command in her box: `request` is the bytes the connection sent (one JSON object, `{command, timeout_s}`), and the
/// answer is the receipt the connection gets back: `{tool: shell, status: ok|error, exit, duration_ms, stdout_tail,
/// stderr_tail, wrote}`. `ok` is a command that ran and exited 0; anything else is `error` with why. `wrote` lists the files
/// under the writable binds modified while it ran.
pub(crate) fn run_box(request: &[u8], paths: &BoxPaths<'_>) -> Value {
    let error = |why: String| json!({ "tool": "shell", "status": "error", "why": why });
    let request: BoxRequest = match serde_json::from_slice(request) {
        Ok(request) => request,
        Err(_) => return error("the box could not read the request".to_owned()),
    };
    let timeout = Duration::from_secs(request.timeout_s.unwrap_or(30).clamp(1, TIMEOUT_MAX_S));
    if let Err(fault) = std::fs::create_dir_all(paths.scratch.join(CONFIG_DIR_NAME)) {
        return error(format!("the box's scratch could not be prepared: {fault}"));
    }
    // The marker: a file in the read-only scratch whose time is the filesystem's own, so what a command wrote compares
    // against the same clock.
    let marker = paths.scratch.join(".shell-marker");
    let since = std::fs::File::create(&marker).and_then(|file| file.metadata()).and_then(|meta| meta.modified()).unwrap_or_else(|_| SystemTime::now());
    let argv = box_argv(paths, &request.command);
    let began = Instant::now();
    let mut child = match Command::new(&argv[0]).args(&argv[1..]).env_clear().stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn() {
        Ok(child) => child,
        Err(fault) => return error(format!("the box could not start: {fault}")),
    };
    let tail_of = |stream: Option<Box<dyn Read + Send>>| std::thread::spawn(move || stream.map(tail).unwrap_or_default());
    let stdout = tail_of(child.stdout.take().map(|out| Box::new(out) as Box<dyn Read + Send>));
    let stderr = tail_of(child.stderr.take().map(|err| Box::new(err) as Box<dyn Read + Send>));
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if began.elapsed() >= timeout => {
                // bwrap is the sandbox's parent: killed, its child dies with it (`--die-with-parent`), and with that child, the
                // pid namespace's init, every process the command left.
                timed_out = true;
                let _ = child.kill();
                break child.wait().ok();
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => break None,
        }
    };
    let duration_ms = u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX);
    let (stdout_tail, stderr_tail) = (stdout.join().unwrap_or_default(), stderr.join().unwrap_or_default());
    let mut roots: Vec<&Path> = vec![paths.home];
    roots.extend(paths.extra_rw.iter().copied());
    let wrote = written(&roots, since);
    let _ = std::fs::remove_file(&marker);
    let exit = status.and_then(|status| status.code());
    let ok = !timed_out && exit == Some(0);
    let mut receipt = json!({ "tool": "shell", "status": if ok { "ok" } else { "error" }, "exit": exit, "duration_ms": duration_ms, "stdout_tail": stdout_tail, "stderr_tail": stderr_tail, "wrote": wrote });
    if timed_out {
        receipt["why"] = json!(format!("it ran past {} s and was stopped", timeout.as_secs()));
    } else if !ok {
        receipt["why"] = json!(exit.map_or_else(|| "it was ended by a signal".to_owned(), |code| format!("it exited {code}")));
    }
    receipt
}

/// The last `TAIL_BYTES` of a stream, read to its end, as text.
fn tail(mut stream: Box<dyn Read + Send>) -> String {
    let mut kept: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 8192];
    while let Ok(read) = stream.read(&mut chunk) {
        if read == 0 {
            break;
        }
        kept.extend_from_slice(&chunk[..read]);
        if kept.len() > 2 * TAIL_BYTES {
            kept.drain(..kept.len() - TAIL_BYTES);
        }
    }
    let start = kept.len().saturating_sub(TAIL_BYTES);
    String::from_utf8_lossy(&kept[start..]).into_owned()
}

/// The files under `roots` modified at or after `since`, links not followed, at most `WROTE_MAX`, visiting at most `WALK_MAX` entries.
fn written(roots: &[&Path], since: SystemTime) -> Vec<String> {
    let mut found = Vec::new();
    let mut stack: Vec<PathBuf> = roots.iter().map(|root| root.to_path_buf()).collect();
    let mut visited = 0usize;
    'walk: while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            visited += 1;
            if visited > WALK_MAX || found.len() >= WROTE_MAX {
                break 'walk;
            }
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else { continue };
            if meta.is_dir() {
                stack.push(entry.path());
            } else if meta.is_file() && meta.modified().is_ok_and(|at| at >= since) {
                found.push(entry.path().to_string_lossy().into_owned());
            }
        }
    }
    found.sort();
    found
}

/// `mind-persona box-exec`'s whole work over one connection: the request read from `input` to its end, the receipt written to
/// `output`. The connection is the socket systemd hands the unit as stdin and stdout.
pub fn serve_box(mut input: impl Read, mut output: impl Write, paths: &BoxPaths<'_>) -> std::io::Result<()> {
    let mut request = Vec::new();
    input.by_ref().take(64 * 1024).read_to_end(&mut request)?;
    let receipt = run_box(&request, paths);
    output.write_all(receipt.to_string().as_bytes())?;
    output.flush()
}

#[cfg(test)]
mod tests;
