use crate::lock::{LockError, TexLockGuard};
use chrono::{DateTime, Duration, Utc};
use latex_manuscript_shared::{
    AppSettings, AppManagedTexConfig, SystemOsTexConfig, TexDetectionReport,
    TexDistributionMode, UpdateLogEntry, UpdateOutcome, UpdateRunResult,
    DEFAULT_WEEKLY_INTERVAL_SECONDS,
};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use thiserror::Error;

const SYSTEMD_SERVICE_NAME: &str = "latex-manuscript-editor-updater.service";
const SYSTEMD_TIMER_NAME: &str = "latex-manuscript-editor-updater.timer";
const DEFAULT_RETRY_BACKOFF_SECONDS: i64 = 3600; // 1 hour retry on failed update
const DEFERRED_BUILD_RETRY_SECONDS: i64 = 300; // 5 min retry when deferred by active build

#[derive(Debug, Error)]
pub enum UpdaterError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub systemd_user_dir: PathBuf,
    pub settings_path: PathBuf,
    pub lock_path: PathBuf,
}

impl AppPaths {
    pub fn from_system_env() -> Self {
        #[cfg(windows)]
        {
            let home = crate::user_home_dir();
            let config_home = env::var_os("APPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join("AppData").join("Roaming"));
            let data_home = env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join("AppData").join("Local"));
            let config_dir = config_home.join("latex-manuscript-editor");
            let data_dir = data_home.join("latex-manuscript-editor");
            let systemd_user_dir = config_dir.join("scheduler");
            Self::from_roots(config_dir, data_dir, systemd_user_dir)
        }
        #[cfg(not(windows))]
        {
            let home = crate::user_home_dir();
            let config_home = env::var("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|_| home.join(".config"));
            let data_home = env::var("XDG_DATA_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|_| home.join(".local/share"));

            let config_dir = config_home.join("latex-manuscript-editor");
            let data_dir = data_home.join("latex-manuscript-editor");
            let systemd_user_dir = config_home.join("systemd/user");
            Self::from_roots(config_dir, data_dir, systemd_user_dir)
        }
    }

    pub fn from_roots(
        config_dir: PathBuf,
        data_dir: PathBuf,
        systemd_user_dir: PathBuf,
    ) -> Self {
        let settings_path = config_dir.join("settings.json");
        let lock_path = data_dir.join("texlive.lock");
        Self {
            config_dir,
            data_dir,
            systemd_user_dir,
            settings_path,
            lock_path,
        }
    }

    pub fn default_managed_texlive_dir(&self) -> PathBuf {
        self.data_dir.join("texlive")
    }
}

pub fn load_settings(paths: &AppPaths) -> Result<AppSettings, UpdaterError> {
    if paths.settings_path.exists() {
        let raw = fs::read_to_string(&paths.settings_path)?;
        let mut settings: AppSettings = serde_json::from_str(&raw)?;
        if settings.app_managed_tex.install_dir.is_empty() {
            settings.app_managed_tex.install_dir =
                paths.default_managed_texlive_dir().to_string_lossy().to_string();
        }
        return Ok(settings);
    }

    let report = detect_system_tex();
    let bin_dir = report
        .system_pdflatex
        .as_deref()
        .and_then(|p| Path::new(p).parent())
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| {
            if cfg!(windows) {
                String::new()
            } else {
                "/usr/bin".to_string()
            }
        });

    let default_tlmgr_rel = if cfg!(windows) {
        Path::new("bin").join("windows").join("tlmgr.bat")
    } else {
        Path::new("bin").join("x86_64-linux").join("tlmgr")
    };

    let mut settings = AppSettings::default();
    settings.system_os_tex = SystemOsTexConfig {
        bin_dir,
        detected_distro: report.detected_distro,
        update_instructions: report.os_update_instructions,
    };
    settings.app_managed_tex = AppManagedTexConfig {
        install_dir: paths
            .default_managed_texlive_dir()
            .to_string_lossy()
            .to_string(),
        tlmgr_path: paths
            .default_managed_texlive_dir()
            .join(default_tlmgr_rel)
            .to_string_lossy()
            .to_string(),
        repository: "https://mirror.ctan.org/systems/texlive/tlnet".to_string(),
        installed: false,
    };
    settings.scheduler.interval_seconds = DEFAULT_WEEKLY_INTERVAL_SECONDS;

    save_settings(paths, &settings)?;
    Ok(settings)
}

pub fn save_settings(paths: &AppPaths, settings: &AppSettings) -> Result<(), UpdaterError> {
    fs::create_dir_all(&paths.config_dir)?;
    fs::create_dir_all(&paths.data_dir)?;
    let json = serde_json::to_string_pretty(settings)?;
    fs::write(&paths.settings_path, json)?;
    Ok(())
}

fn which_tool(name: &str) -> Option<String> {
    crate::find_binary_in_path(None, name).map(|p| p.to_string_lossy().to_string())
}

pub fn detect_linux_distro() -> String {
    #[cfg(target_os = "windows")]
    {
        return "Windows".to_string();
    }
    #[cfg(target_os = "macos")]
    {
        return "macOS".to_string();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Ok(os_release) = fs::read_to_string("/etc/os-release") {
            for line in os_release.lines() {
                if let Some(rest) = line.strip_prefix("PRETTY_NAME=") {
                    return rest.trim_matches('"').to_string();
                }
            }
            for line in os_release.lines() {
                if let Some(rest) = line.strip_prefix("ID=") {
                    return rest.trim_matches('"').to_string();
                }
            }
        }
        "Linux".to_string()
    }
}

pub fn os_update_instructions_for_distro(distro: &str) -> String {
    let lower = distro.to_ascii_lowercase();
    if lower.contains("windows") {
        "On Windows, update TeX Live via TeX Live Manager (`tlmgr update --self --all`) or update MiKTeX via MiKTeX Console.".to_string()
    } else if lower.contains("macos") {
        "On macOS, update MacTeX via TeX Live Utility or `sudo tlmgr update --self --all`.".to_string()
    } else if lower.contains("arch") || lower.contains("manjaro") || lower.contains("endeavour") {
        "OS-managed TeX Live on Arch Linux receives updates via pacman: run `sudo pacman -Syu texlive-meta` (or switch to an app-managed per-user TeX Live installation in Settings for rootless weekly updates).".to_string()
    } else if lower.contains("ubuntu") || lower.contains("debian") || lower.contains("mint") || lower.contains("pop") {
        "OS-managed TeX Live on Debian/Ubuntu receives updates via apt: run `sudo apt update && sudo apt upgrade texlive-full` (or switch to an app-managed per-user TeX Live installation for automatic weekly tlmgr updates).".to_string()
    } else if lower.contains("fedora") || lower.contains("rhel") || lower.contains("centos") || lower.contains("rocky") {
        "OS-managed TeX Live on Fedora/RHEL receives updates via dnf: run `sudo dnf upgrade 'texlive-*'`.".to_string()
    } else if lower.contains("suse") {
        "OS-managed TeX Live on openSUSE receives updates via zypper: run `sudo zypper update 'texlive-*'`.".to_string()
    } else {
        "OS-managed TeX Live is updated through your Linux distribution package manager (or `sudo tlmgr update --all` if installed from upstream TeX Live).".to_string()
    }
}

pub fn detect_system_tex() -> TexDetectionReport {
    let detected_distro = detect_linux_distro();
    let os_update_instructions = os_update_instructions_for_distro(&detected_distro);
    TexDetectionReport {
        system_pdflatex: which_tool("pdflatex"),
        system_xelatex: which_tool("xelatex"),
        system_lualatex: which_tool("lualatex"),
        system_latexmk: which_tool("latexmk"),
        system_biber: which_tool("biber"),
        system_bibtex: which_tool("bibtex"),
        system_tlmgr: which_tool("tlmgr"),
        detected_distro,
        os_update_instructions,
    }
}

/// Resolves the effective TeX `bin` directory and managed root for compilation.
pub fn active_tex_paths(settings: &AppSettings) -> (Option<PathBuf>, Option<PathBuf>) {
    match settings.tex_mode {
        TexDistributionMode::AppManaged if settings.app_managed_tex.installed => {
            let tlmgr = Path::new(&settings.app_managed_tex.tlmgr_path);
            let bin_dir = tlmgr.parent().map(Path::to_path_buf);
            let root = Some(PathBuf::from(&settings.app_managed_tex.install_dir));
            (bin_dir, root)
        }
        _ => {
            let bin_dir = if settings.system_os_tex.bin_dir.is_empty() {
                None
            } else {
                Some(PathBuf::from(&settings.system_os_tex.bin_dir))
            };
            (bin_dir, None)
        }
    }
}

/// Configures a per-user app-managed TeX Live directory and initializes the 7-day schedule.
/// If `install_dir` already contains `bin/<arch>/tlmgr` (or a custom user-writable TL tree),
/// it marks it installed immediately; otherwise it writes a non-privileged `texlive.profile`
/// ready for `install-tl` without administrator privileges.
pub fn configure_app_managed_tex(
    paths: &AppPaths,
    install_dir: Option<&str>,
    repository: Option<&str>,
    now: DateTime<Utc>,
) -> Result<AppSettings, UpdaterError> {
    let mut settings = load_settings(paths)?;
    let target_root = install_dir
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| paths.default_managed_texlive_dir());

    fs::create_dir_all(&target_root)?;
    let repo = repository
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&settings.app_managed_tex.repository)
        .to_string();

    // Locate tlmgr inside the per-user TeX Live root if already present
    let candidate_tlmgr = find_managed_tlmgr(&target_root);
    let installed = candidate_tlmgr.is_some();
    let default_tlmgr = if cfg!(windows) {
        target_root.join("bin").join("windows").join("tlmgr.bat")
    } else {
        target_root.join("bin/x86_64-linux/tlmgr")
    };
    let tlmgr_path = candidate_tlmgr
        .unwrap_or(default_tlmgr)
        .to_string_lossy()
        .to_string();

    // Write a rootless install-tl profile so users can bootstrap without sudo
    let profile_path = target_root.join("texlive.profile");
    let profile = format!(
        "selected_scheme scheme-full\n\
TEXDIR {root}\n\
TEXMFCONFIG {root}/texmf-config\n\
TEXMFHOME {root}/texmf-home\n\
TEXMFLOCAL {root}/texmf-local\n\
TEXMFSYSCONFIG {root}/texmf-config\n\
TEXMFSYSVAR {root}/texmf-var\n\
TEXMFVAR {root}/texmf-var\n\
option_doc 0\n\
option_src 0\n",
        root = target_root.display()
    );
    fs::write(profile_path, profile)?;

    settings.tex_mode = TexDistributionMode::AppManaged;
    settings.app_managed_tex = AppManagedTexConfig {
        install_dir: target_root.to_string_lossy().to_string(),
        tlmgr_path,
        repository: repo,
        installed,
    };

    if settings.scheduler.first_setup_at.is_none() {
        settings.scheduler.first_setup_at = Some(now.to_rfc3339());
    }
    let interval = settings.scheduler.interval_seconds.max(1);
    settings.scheduler.next_scheduled_update =
        Some((now + Duration::seconds(interval as i64)).to_rfc3339());

    save_settings(paths, &settings)?;
    Ok(settings)
}

fn find_managed_tlmgr(root: &Path) -> Option<PathBuf> {
    let names: &[&str] = if cfg!(windows) {
        &["tlmgr.bat", "tlmgr.exe", "tlmgr"]
    } else {
        &["tlmgr"]
    };
    let bin_dir = root.join("bin");
    if let Ok(entries) = fs::read_dir(bin_dir) {
        for entry in entries.flatten() {
            for name in names {
                let p = entry.path().join(name);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    for name in names {
        let direct = root.join(name);
        if direct.is_file() {
            return Some(direct);
        }
    }
    None
}

/// Registers a persistent user-level background scheduler (`systemd --user` timer on Linux,
/// or Task Scheduler / scheduler metadata on Windows).
pub fn register_user_scheduler(
    paths: &AppPaths,
    updater_binary: &Path,
    interval_seconds: u64,
    activate_systemd: bool,
) -> Result<AppSettings, UpdaterError> {
    let mut settings = load_settings(paths)?;
    let interval = interval_seconds.max(1);
    settings.scheduler.interval_seconds = interval;

    #[cfg(target_os = "windows")]
    {
        fs::create_dir_all(&paths.systemd_user_dir)?;
        let mut backend = "windows-scheduler-configured".to_string();
        if activate_systemd {
            let cmd_line = format!(
                "\"{}\" --config-dir \"{}\" --data-dir \"{}\" --systemd-dir \"{}\"",
                updater_binary.display(),
                paths.config_dir.display(),
                paths.data_dir.display(),
                paths.systemd_user_dir.display()
            );
            let mut schtasks = Command::new("schtasks");
            schtasks.args([
                "/Create",
                "/F",
                "/SC",
                "WEEKLY",
                "/TN",
                "LaTeXManuscriptEditorUpdater",
                "/TR",
                &cmd_line,
            ]);
            crate::configure_background_command(&mut schtasks);
            if let Ok(out) = crate::run_command_managed(
                schtasks,
                std::time::Duration::from_secs(10),
                64 * 1024,
            ) {
                if out.status.is_some_and(|s| s.success()) {
                    backend = "windows-task-scheduler (active)".to_string();
                }
            }
        }
        settings.scheduler.scheduler_backend = backend;
        settings.scheduler.scheduler_registered = true;
        if settings.scheduler.first_setup_at.is_none() {
            let now = Utc::now();
            settings.scheduler.first_setup_at = Some(now.to_rfc3339());
            settings.scheduler.next_scheduled_update =
                Some((now + Duration::seconds(interval as i64)).to_rfc3339());
        }
        save_settings(paths, &settings)?;
        return Ok(settings);
    }

    #[cfg(not(target_os = "windows"))]
    {
        fs::create_dir_all(&paths.systemd_user_dir)?;

    let service_path = paths.systemd_user_dir.join(SYSTEMD_SERVICE_NAME);
    let timer_path = paths.systemd_user_dir.join(SYSTEMD_TIMER_NAME);

    let service_unit = format!(
        "[Unit]\n\
Description=LaTeX Manuscript Editor Managed TeX Live Updater\n\
After=network-online.target\n\
Wants=network-online.target\n\
\n\
[Service]\n\
Type=oneshot\n\
ExecStart={bin} --config-dir {cfg} --data-dir {data} --systemd-dir {sysd}\n",
        bin = updater_binary.display(),
        cfg = paths.config_dir.display(),
        data = paths.data_dir.display(),
        sysd = paths.systemd_user_dir.display(),
    );

    let timer_unit = format!(
        "[Unit]\n\
Description=Weekly TeX Live Package Update for LaTeX Manuscript Editor\n\
\n\
[Timer]\n\
OnBootSec=2m\n\
OnUnitActiveSec={interval}s\n\
Persistent=true\n\
Unit={SERVICE}\n\
\n\
[Install]\n\
WantedBy=timers.target\n",
        SERVICE = SYSTEMD_SERVICE_NAME,
    );

    fs::write(&service_path, service_unit)?;
    fs::write(&timer_path, timer_unit)?;

    let mut backend = "systemd-user-unit-files".to_string();
    let mut registered = true;

    if activate_systemd {
        let mut reload_cmd = Command::new("systemctl");
        reload_cmd.args(["--user", "daemon-reload"]);
        let mut enable_cmd = Command::new("systemctl");
        enable_cmd.args(["--user", "enable", "--now", SYSTEMD_TIMER_NAME]);
        let timeout = std::time::Duration::from_secs(10);
        let reload = crate::run_command_managed(reload_cmd, timeout, 64 * 1024);
        let enable = crate::run_command_managed(enable_cmd, timeout, 64 * 1024);
        if let (Ok(r), Ok(e)) = (reload, enable) {
            if r.status.is_some_and(|s| s.success()) && e.status.is_some_and(|s| s.success()) {
                backend = "systemd-user (active)".to_string();
                registered = true;
            } else {
                backend = "systemd-user (unit files written; user bus inactive in current session)"
                    .to_string();
            }
        }
    }

    settings.scheduler.scheduler_backend = backend;
    settings.scheduler.scheduler_registered = registered;
    if settings.scheduler.first_setup_at.is_none() {
        let now = Utc::now();
        settings.scheduler.first_setup_at = Some(now.to_rfc3339());
        settings.scheduler.next_scheduled_update =
            Some((now + Duration::seconds(interval as i64)).to_rfc3339());
    }
    save_settings(paths, &settings)?;
    Ok(settings)
    }
}

#[derive(Debug, Clone)]
pub struct TlmgrCommandOutput {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

/// Trait abstracting `tlmgr` invocation so real TeX Live and deterministic mock tests share
/// the exact scheduling, locking, retry, and log parsing code.
pub trait TlmgrRunner {
    fn run_update(
        &self,
        tlmgr_path: &Path,
        managed_root: &Path,
        repository: &str,
    ) -> Result<TlmgrCommandOutput, std::io::Error>;
}

pub struct SystemTlmgrRunner;

impl TlmgrRunner for SystemTlmgrRunner {
    fn run_update(
        &self,
        tlmgr_path: &Path,
        managed_root: &Path,
        repository: &str,
    ) -> Result<TlmgrCommandOutput, std::io::Error> {
        let mut cmd = Command::new(tlmgr_path);
        cmd.args(["--repository", repository, "update", "--self", "--all"]);
        // Restrict tlmgr strictly to the app-managed TeX Live tree, never project files
        cmd.env("TEXLIVE_INSTALL_PREFIX", managed_root);
        cmd.current_dir(managed_root);
        crate::configure_background_command(&mut cmd);
        let out = crate::run_command_managed(
            cmd,
            std::time::Duration::from_secs(300),
            2 * 1024 * 1024,
        )?;
        let stderr = if out.timed_out {
            let mut s = String::from_utf8_lossy(&out.stderr).to_string();
            s.push_str("\ntlmgr update timed out after 300s and was terminated.");
            s
        } else {
            String::from_utf8_lossy(&out.stderr).to_string()
        };
        Ok(TlmgrCommandOutput {
            success: out.status.is_some_and(|s| s.success()) && !out.timed_out && !out.aborted_for_shutdown,
            stdout: String::from_utf8_lossy(&out.stdout).to_string(),
            stderr,
        })
    }
}

pub fn parse_rfc3339(ts: Option<&str>) -> Option<DateTime<Utc>> {
    ts.and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Utc))
}

pub fn is_update_due(settings: &AppSettings, now: DateTime<Utc>) -> bool {
    if settings.scheduler.paused {
        return false;
    }
    if let Some(retry) = parse_rfc3339(settings.scheduler.retry_after.as_deref()) {
        if now >= retry {
            return true;
        }
    }
    match parse_rfc3339(settings.scheduler.next_scheduled_update.as_deref()) {
        Some(next) => now >= next,
        None => true,
    }
}

fn detect_upgrade_required(combined_output: &str) -> Option<String> {
    let lower = combined_output.to_ascii_lowercase();
    if lower.contains("remote repository is newer than local")
        || lower.contains("upgrade-tl")
        || lower.contains("has been frozen")
        || lower.contains("major version")
    {
        Some(
            "A major TeX Live distribution upgrade is available and requires a separate installation step (run TeX Live upgrade-tl or install the new year's managed TeX Live tree in Settings)."
                .to_string(),
        )
    } else {
        None
    }
}

/// Runs a scheduled or manual (`force_now = true`) update check on the app-managed TeX Live
/// installation, respecting pause flags, missed-run catch-up, build locks, and error retries.
pub fn run_update_cycle(
    paths: &AppPaths,
    runner: &dyn TlmgrRunner,
    force_now: bool,
    now: DateTime<Utc>,
) -> Result<UpdateRunResult, UpdaterError> {
    let mut settings = load_settings(paths)?;

    if !force_now && settings.scheduler.paused {
        let entry = UpdateLogEntry {
            timestamp: now.to_rfc3339(),
            outcome: UpdateOutcome::SkippedPaused,
            summary: "Automatic updates are paused.".to_string(),
            details: String::new(),
        };
        push_log(&mut settings, entry.clone());
        save_settings(paths, &settings)?;
        return Ok(UpdateRunResult {
            outcome: entry.outcome,
            summary: entry.summary,
            details: entry.details,
            settings,
        });
    }

    if !force_now && !is_update_due(&settings, now) {
        return Ok(UpdateRunResult {
            outcome: UpdateOutcome::NoUpdates,
            summary: "Update is not due yet.".to_string(),
            details: settings
                .scheduler
                .next_scheduled_update
                .clone()
                .unwrap_or_default(),
            settings,
        });
    }

    if settings.tex_mode != TexDistributionMode::AppManaged {
        let summary = "OS-managed TeX Live is active; package updates are handled by your OS package manager."
            .to_string();
        let entry = UpdateLogEntry {
            timestamp: now.to_rfc3339(),
            outcome: UpdateOutcome::NoUpdates,
            summary: summary.clone(),
            details: settings.system_os_tex.update_instructions.clone(),
        };
        if force_now {
            push_log(&mut settings, entry);
            save_settings(paths, &settings)?;
        }
        return Ok(UpdateRunResult {
            outcome: UpdateOutcome::NoUpdates,
            summary,
            details: settings.system_os_tex.update_instructions.clone(),
            settings,
        });
    }

    // Acquire shared/exclusive build lock: defer if a build is currently running!
    let _lock = match TexLockGuard::try_acquire_updater(&paths.lock_path) {
        Ok(guard) => guard,
        Err(LockError::BuildInProgress) => {
            let summary =
                "Deferred package update because a LaTeX build is currently running.".to_string();
            let retry_at = now + Duration::seconds(DEFERRED_BUILD_RETRY_SECONDS);
            settings.scheduler.retry_after = Some(retry_at.to_rfc3339());
            let entry = UpdateLogEntry {
                timestamp: now.to_rfc3339(),
                outcome: UpdateOutcome::DeferredBuildRunning,
                summary: summary.clone(),
                details: format!("Retry scheduled after {}", retry_at.to_rfc3339()),
            };
            push_log(&mut settings, entry.clone());
            save_settings(paths, &settings)?;
            return Ok(UpdateRunResult {
                outcome: UpdateOutcome::DeferredBuildRunning,
                summary,
                details: entry.details,
                settings,
            });
        }
        Err(LockError::Io(e)) => return Err(UpdaterError::Io(e)),
    };

    let tlmgr_path = PathBuf::from(&settings.app_managed_tex.tlmgr_path);
    let managed_root = PathBuf::from(&settings.app_managed_tex.install_dir);
    let repo = settings.app_managed_tex.repository.clone();

    let cmd_res = runner.run_update(&tlmgr_path, &managed_root, &repo);
    let interval = settings.scheduler.interval_seconds.max(1) as i64;

    let (outcome, summary, details) = match cmd_res {
        Ok(out) => {
            let combined = format!("{}\n{}", out.stdout, out.stderr).trim().to_string();
            if let Some(upgrade_msg) = detect_upgrade_required(&combined) {
                settings.distribution_upgrade_notice = Some(upgrade_msg.clone());
                settings.scheduler.retry_after = None;
                settings.scheduler.next_scheduled_update =
                    Some((now + Duration::seconds(interval)).to_rfc3339());
                (
                    UpdateOutcome::UpgradeRequired,
                    "TeX Live distribution upgrade requires a separate installation step."
                        .to_string(),
                    combined,
                )
            } else if out.success {
                let no_updates = combined.to_ascii_lowercase().contains("no updates available");
                settings.distribution_upgrade_notice = None;
                settings.scheduler.last_successful_update = Some(now.to_rfc3339());
                settings.scheduler.next_scheduled_update =
                    Some((now + Duration::seconds(interval)).to_rfc3339());
                settings.scheduler.retry_after = None;
                if no_updates {
                    (
                        UpdateOutcome::NoUpdates,
                        "Managed TeX Live is already up to date.".to_string(),
                        combined,
                    )
                } else {
                    (
                        UpdateOutcome::Success,
                        "Managed TeX Live packages updated successfully.".to_string(),
                        combined,
                    )
                }
            } else {
                let retry_at = now + Duration::seconds(DEFAULT_RETRY_BACKOFF_SECONDS);
                settings.scheduler.retry_after = Some(retry_at.to_rfc3339());
                (
                    UpdateOutcome::Failed,
                    "Package update failed; logged error and scheduled retry.".to_string(),
                    combined,
                )
            }
        }
        Err(e) => {
            let retry_at = now + Duration::seconds(DEFAULT_RETRY_BACKOFF_SECONDS);
            settings.scheduler.retry_after = Some(retry_at.to_rfc3339());
            (
                UpdateOutcome::Failed,
                format!("Failed to invoke managed tlmgr ({e}); scheduled retry."),
                e.to_string(),
            )
        }
    };

    push_log(
        &mut settings,
        UpdateLogEntry {
            timestamp: now.to_rfc3339(),
            outcome,
            summary: summary.clone(),
            details: details.clone(),
        },
    );
    save_settings(paths, &settings)?;

    Ok(UpdateRunResult {
        outcome,
        summary,
        details,
        settings,
    })
}

fn push_log(settings: &mut AppSettings, entry: UpdateLogEntry) {
    settings.update_log.insert(0, entry);
    if settings.update_log.len() > 100 {
        settings.update_log.truncate(100);
    }
}

pub fn set_updates_paused(paths: &AppPaths, paused: bool) -> Result<AppSettings, UpdaterError> {
    let mut settings = load_settings(paths)?;
    settings.scheduler.paused = paused;
    save_settings(paths, &settings)?;
    Ok(settings)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use tempfile::tempdir;

    struct MockTlmgrRunner {
        response: RefCell<Result<TlmgrCommandOutput, std::io::ErrorKind>>,
        invocations: RefCell<Vec<(PathBuf, PathBuf, String)>>,
    }

    impl MockTlmgrRunner {
        fn ok(stdout: &str) -> Self {
            Self {
                response: RefCell::new(Ok(TlmgrCommandOutput {
                    success: true,
                    stdout: stdout.to_string(),
                    stderr: String::new(),
                })),
                invocations: RefCell::new(Vec::new()),
            }
        }

        fn fail(stderr: &str) -> Self {
            Self {
                response: RefCell::new(Ok(TlmgrCommandOutput {
                    success: false,
                    stdout: String::new(),
                    stderr: stderr.to_string(),
                })),
                invocations: RefCell::new(Vec::new()),
            }
        }
    }

    impl TlmgrRunner for MockTlmgrRunner {
        fn run_update(
            &self,
            tlmgr_path: &Path,
            managed_root: &Path,
            repository: &str,
        ) -> Result<TlmgrCommandOutput, std::io::Error> {
            self.invocations.borrow_mut().push((
                tlmgr_path.to_path_buf(),
                managed_root.to_path_buf(),
                repository.to_string(),
            ));
            match &*self.response.borrow() {
                Ok(out) => Ok(out.clone()),
                Err(kind) => Err(std::io::Error::new(*kind, "mock error")),
            }
        }
    }

    fn test_paths(dir: &Path) -> AppPaths {
        AppPaths::from_roots(
            dir.join("config"),
            dir.join("data"),
            dir.join("systemd-user"),
        )
    }

    #[test]
    fn schedules_first_update_in_7_days_and_catches_up_missed_run() {
        let dir = tempdir().unwrap();
        let paths = test_paths(dir.path());
        let t0 = DateTime::parse_from_rfc3339("2026-12-01T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);

        let settings = configure_app_managed_tex(&paths, None, None, t0).unwrap();
        assert_eq!(settings.scheduler.interval_seconds, 604_800);
        assert_eq!(
            settings.scheduler.next_scheduled_update.as_deref(),
            Some("2026-12-08T10:00:00+00:00")
        );

        let runner = MockTlmgrRunner::ok("tlmgr: updating hyperref");
        // Not due at day 3
        let early = t0 + Duration::days(3);
        let early_res = run_update_cycle(&paths, &runner, false, early).unwrap();
        assert!(runner.invocations.borrow().is_empty());
        assert_eq!(early_res.outcome, UpdateOutcome::NoUpdates);

        // Missed run at day 10 -> catches up immediately!
        let missed = t0 + Duration::days(10);
        let catchup_res = run_update_cycle(&paths, &runner, false, missed).unwrap();
        assert_eq!(runner.invocations.borrow().len(), 1);
        assert_eq!(catchup_res.outcome, UpdateOutcome::Success);
        assert_eq!(
            catchup_res.settings.scheduler.last_successful_update.as_deref(),
            Some("2026-12-11T10:00:00+00:00")
        );
        assert_eq!(
            catchup_res.settings.scheduler.next_scheduled_update.as_deref(),
            Some("2026-12-18T10:00:00+00:00")
        );
    }

    #[test]
    fn defers_when_build_lock_active_and_retries_on_failure_and_upgrade_notice() {
        let dir = tempdir().unwrap();
        let paths = test_paths(dir.path());
        let t0 = DateTime::parse_from_rfc3339("2026-12-01T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);

        configure_app_managed_tex(&paths, None, None, t0).unwrap();

        // 1. Active build defers update
        let build_guard = TexLockGuard::acquire_build(&paths.lock_path).unwrap();
        let ok_runner = MockTlmgrRunner::ok("updated");
        let deferred = run_update_cycle(&paths, &ok_runner, true, t0).unwrap();
        assert_eq!(deferred.outcome, UpdateOutcome::DeferredBuildRunning);
        assert!(ok_runner.invocations.borrow().is_empty());
        drop(build_guard);

        // 2. Failed update logs error and sets retry_after without advancing last_successful_update
        let fail_runner = MockTlmgrRunner::fail("tlmgr: cannot contact mirror");
        let failed = run_update_cycle(&paths, &fail_runner, true, t0).unwrap();
        assert_eq!(failed.outcome, UpdateOutcome::Failed);
        assert!(failed.settings.scheduler.last_successful_update.is_none());
        assert!(failed.settings.scheduler.retry_after.is_some());

        // 3. Distribution upgrade message surfaces notice
        let upgrade_runner = MockTlmgrRunner::fail(
            "tlmgr: Remote repository is newer than local (2025 < 2026). Please run upgrade-tl.",
        );
        let upgrade = run_update_cycle(&paths, &upgrade_runner, true, t0).unwrap();
        assert_eq!(upgrade.outcome, UpdateOutcome::UpgradeRequired);
        assert!(upgrade.settings.distribution_upgrade_notice.is_some());
    }

    #[test]
    fn registers_systemd_user_units_with_configurable_interval() {
        let dir = tempdir().unwrap();
        let paths = test_paths(dir.path());
        let bin = PathBuf::from("/usr/local/bin/latex-manuscript-updater");

        let settings = register_user_scheduler(&paths, &bin, 5, false).unwrap();
        assert!(settings.scheduler.scheduler_registered);
        assert_eq!(settings.scheduler.interval_seconds, 5);

        let timer_text = fs::read_to_string(paths.systemd_user_dir.join(SYSTEMD_TIMER_NAME)).unwrap();
        assert!(timer_text.contains("OnUnitActiveSec=5s"));
        assert!(timer_text.contains("Persistent=true"));
    }
}
