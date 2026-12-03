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

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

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
