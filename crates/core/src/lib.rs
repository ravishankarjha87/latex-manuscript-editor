pub mod ai;
pub mod compiler;
pub mod lock;
pub mod project;
pub mod templates;
pub mod updater;

pub use ai::*;
pub use compiler::*;
pub use lock::*;
pub use project::*;
pub use templates::*;
pub use updater::*;

use std::collections::HashSet;
use std::env;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);
static SHUTDOWN_NOTIFY: OnceLock<tokio::sync::Notify> = OnceLock::new();
static ACTIVE_CHILD_PIDS: OnceLock<Mutex<HashSet<u32>>> = OnceLock::new();
static SHARED_HTTP_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

fn shutdown_notify_inner() -> &'static tokio::sync::Notify {
    SHUTDOWN_NOTIFY.get_or_init(tokio::sync::Notify::new)
}

fn active_pids_mutex() -> &'static Mutex<HashSet<u32>> {
    ACTIVE_CHILD_PIDS.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Returns true once application shutdown has been requested.
pub fn is_shutdown_requested() -> bool {
    SHUTDOWN_REQUESTED.load(Ordering::SeqCst)
}

/// Future that completes when application shutdown is requested.
pub async fn wait_for_app_shutdown() {
    let notify = shutdown_notify_inner();
    if is_shutdown_requested() {
        return;
    }
    notify.notified().await;
}

/// Signals background tasks to stop and terminates all tracked child process trees.
pub fn request_app_shutdown() {
    SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
    shutdown_notify_inner().notify_waiters();

    let pids: Vec<u32> = if let Ok(mut guard) = active_pids_mutex().lock() {
        guard.drain().collect()
    } else {
        Vec::new()
    };
    for pid in pids {
        terminate_process_tree(pid);
    }
}

/// Returns a shared `reqwest::Client` so HTTP connection pools and TLS state are reused.
pub fn shared_http_client() -> Result<&'static reqwest::Client, reqwest::Error> {
    if let Some(c) = SHARED_HTTP_CLIENT.get() {
        return Ok(c);
    }
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::limited(8))
        .connect_timeout(Duration::from_secs(10))
        .pool_idle_timeout(Duration::from_secs(30))
        .pool_max_idle_per_host(4)
        .build()?;
    let _ = SHARED_HTTP_CLIENT.set(client);
    Ok(SHARED_HTTP_CLIENT
        .get()
        .expect("shared http client initialized"))
}

/// Terminates a child process and all of its descendants.
pub fn terminate_process_tree(pid: u32) {
    if pid == 0 {
        return;
    }
    #[cfg(unix)]
    unsafe {
        let pgid = -(pid as libc::pid_t);
        libc::kill(pgid, libc::SIGKILL);
        libc::kill(pid as libc::pid_t, libc::SIGKILL);
    }
    #[cfg(windows)]
    {
        let mut cmd = Command::new("taskkill");
        cmd.args(["/F", "/T", "/PID", &pid.to_string()]);
        cmd.stdin(Stdio::null());
        cmd.stdout(Stdio::null());
        cmd.stderr(Stdio::null());
        configure_background_command(&mut cmd);
        let _ = cmd.status();
    }
}

pub struct ManagedCommandOutput {
    pub status: Option<ExitStatus>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub timed_out: bool,
    pub aborted_for_shutdown: bool,
}

struct ChildProcessGuard {
    pid: u32,
    child: Option<Child>,
}

impl ChildProcessGuard {
    fn new(child: Child) -> Self {
        let pid = child.id();
        if let Ok(mut set) = active_pids_mutex().lock() {
            set.insert(pid);
        }
        Self {
            pid,
            child: Some(child),
        }
    }

    fn unregister(&self) {
        if let Ok(mut set) = active_pids_mutex().lock() {
            set.remove(&self.pid);
        }
    }
}

impl Drop for ChildProcessGuard {
    fn drop(&mut self) {
        self.unregister();
        if let Some(ref mut child) = self.child {
            if let Ok(None) = child.try_wait() {
                terminate_process_tree(self.pid);
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

fn read_pipe_capped<R: Read>(mut reader: R, max_bytes: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if out.len() < max_bytes {
                    let take = n.min(max_bytes - out.len());
                    out.extend_from_slice(&buf[..take]);
                }
            }
            Err(_) => break,
        }
    }
    out
}

/// Runs a `Command` in its own process group with bounded output capture, timeout,
/// and automatic termination when application shutdown is requested.
pub fn run_command_managed(
    mut cmd: Command,
    timeout: Duration,
    max_capture_bytes: usize,
) -> std::io::Result<ManagedCommandOutput> {
    if is_shutdown_requested() {
        return Ok(ManagedCommandOutput {
            status: None,
            stdout: Vec::new(),
            stderr: Vec::new(),
            timed_out: false,
            aborted_for_shutdown: true,
        });
    }

    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());

    #[cfg(unix)]
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            libc::setpgid(0, 0);
            #[cfg(target_os = "linux")]
            {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            }
            Ok(())
        });
    }

    let mut child = cmd.spawn()?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let mut guard = ChildProcessGuard::new(child);

    let stdout_handle = stdout_pipe.map(|p| {
        std::thread::spawn(move || read_pipe_capped(p, max_capture_bytes))
    });
    let stderr_handle = stderr_pipe.map(|p| {
        std::thread::spawn(move || read_pipe_capped(p, max_capture_bytes))
    });

    let started = Instant::now();
    let mut final_status = None;
    let mut timed_out = false;
    let mut aborted_for_shutdown = false;

    loop {
        if let Some(ref mut ch) = guard.child {
            match ch.try_wait() {
                Ok(Some(st)) => {
                    final_status = Some(st);
                    break;
                }
                Ok(None) => {}
                Err(_) => break,
            }
        }
        if is_shutdown_requested() {
            aborted_for_shutdown = true;
            terminate_process_tree(guard.pid);
            if let Some(ref mut ch) = guard.child {
                let _ = ch.kill();
                let _ = ch.wait();
            }
            break;
        }
        if started.elapsed() >= timeout {
            timed_out = true;
            terminate_process_tree(guard.pid);
            if let Some(ref mut ch) = guard.child {
                let _ = ch.kill();
                let _ = ch.wait();
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(40));
    }

    let (stdout, stderr) = if aborted_for_shutdown {
        (Vec::new(), Vec::new())
    } else {
        (
            stdout_handle
                .and_then(|h| h.join().ok())
                .unwrap_or_default(),
            stderr_handle
                .and_then(|h| h.join().ok())
                .unwrap_or_default(),
        )
    };

    guard.unregister();
    guard.child = None;

    Ok(ManagedCommandOutput {
        status: final_status,
        stdout,
        stderr,
        timed_out,
        aborted_for_shutdown,
    })
}

/// Opens a verified external HTTP(S) URL in the user's default system browser.
pub fn open_url_in_browser(url: &str) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        Command::new("cmd")
            .args(["/C", "start", "", url])
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("Could not launch browser via Windows start: {e}"))
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(url)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("Could not launch browser via open: {e}"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        Command::new("xdg-open")
            .arg(url)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("Could not launch browser via xdg-open: {e}"))
    }
}

/// Prevents background child processes (like `latexmk` or `kpsewhich`) from flashing
/// console windows on Windows desktops.
pub fn configure_background_command(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

/// Resolves the current user's home directory across Linux, macOS, and Windows.
pub fn user_home_dir() -> PathBuf {
    if let Some(home) = env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home);
    }
    if let Some(profile) = env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
        return PathBuf::from(profile);
    }
    if let (Some(drive), Some(path)) = (env::var_os("HOMEDRIVE"), env::var_os("HOMEPATH")) {
        let mut combined = PathBuf::from(drive);
        combined.push(path);
        return combined;
    }
    env::temp_dir()
}

/// Strips the Windows `\\?\` UNC extended-length prefix from canonicalized paths so
/// external TeX tools (`latexmk`, `pdflatex`) receive normal drive paths.
pub fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let raw = path.to_string_lossy();
        if let Some(stripped) = raw.strip_prefix(r"\\?\") {
            return PathBuf::from(stripped);
        }
    }
    path.to_path_buf()
}

/// Searches `bin_dir` (if provided) and system `PATH` for a tool binary, checking
/// `.exe`/`.bat`/`.cmd` extensions on Windows.
pub fn find_binary_in_path(bin_dir: Option<&Path>, name: &str) -> Option<PathBuf> {
    let candidates: Vec<String> = if cfg!(windows) {
        vec![
            format!("{name}.exe"),
            format!("{name}.bat"),
            format!("{name}.cmd"),
            name.to_string(),
        ]
    } else {
        vec![name.to_string()]
    };

    if let Some(dir) = bin_dir {
        if !dir.as_os_str().is_empty() {
            for c in &candidates {
                let p = dir.join(c);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    if let Some(path_var) = env::var_os("PATH") {
        for dir in env::split_paths(&path_var) {
            for c in &candidates {
                let p = dir.join(c);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn managed_command_kills_hanging_process_tree_on_timeout_and_caps_output() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("child.pid");
        let script = format!("sleep 30 & echo $! > \"{}\"; wait", pid_file.display());

        let mut hang_cmd = Command::new("/bin/sh");
        hang_cmd.args(["-c", &script]);
        let started = Instant::now();
        let out = run_command_managed(hang_cmd, Duration::from_millis(250), 1024).unwrap();
        assert!(out.timed_out, "Expected hanging command to time out");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "Timeout should abort promptly"
        );

        if let Ok(raw_pid) = std::fs::read_to_string(&pid_file) {
            if let Ok(sub_pid) = raw_pid.trim().parse::<libc::pid_t>() {
                std::thread::sleep(Duration::from_millis(80));
                let still_running = unsafe { libc::kill(sub_pid, 0) == 0 } && {
                    #[cfg(target_os = "linux")]
                    {
                        std::fs::read_to_string(format!("/proc/{sub_pid}/stat"))
                            .map(|st| !st.contains(") Z "))
                            .unwrap_or(false)
                    }
                    #[cfg(not(target_os = "linux"))]
                    {
                        true
                    }
                };
                assert!(
                    !still_running,
                    "Background grandchild process {sub_pid} should have been killed with process group"
                );
            }
        }

        let mut noisy_cmd = Command::new("/bin/sh");
        noisy_cmd.args(["-c", "head -c 65536 /dev/zero | tr '\\0' 'A'"]);
        let noisy_out = run_command_managed(noisy_cmd, Duration::from_secs(5), 512).unwrap();
        assert!(!noisy_out.timed_out);
        assert!(noisy_out.status.is_some_and(|s| s.success()));
        assert_eq!(noisy_out.stdout.len(), 512);
    }
}
