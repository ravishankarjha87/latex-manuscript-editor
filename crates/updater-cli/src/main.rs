use anyhow::Result;
use chrono::Utc;
use latex_manuscript_core::{run_update_cycle, AppPaths, SystemTlmgrRunner};
use std::env;
use std::path::PathBuf;

fn parse_arg(args: &[String], flag: &str) -> Option<PathBuf> {
    args.windows(2)
        .find(|w| w[0] == flag)
        .map(|w| PathBuf::from(&w[1]))
}

fn main() -> Result<()> {
    let args: Vec<String> = env::args().collect();
    let force_now = args.iter().any(|a| a == "--now");

    let mut paths = AppPaths::from_system_env();
    if let Some(cfg) = parse_arg(&args, "--config-dir") {
        paths.config_dir = cfg.clone();
        paths.settings_path = cfg.join("settings.json");
    }
    if let Some(data) = parse_arg(&args, "--data-dir") {
        paths.data_dir = data.clone();
        paths.lock_path = data.join("texlive.lock");
    }
    if let Some(sysd) = parse_arg(&args, "--systemd-dir") {
        paths.systemd_user_dir = sysd;
    }

    let runner = SystemTlmgrRunner;
    let res = run_update_cycle(&paths, &runner, force_now, Utc::now())?;
    println!("[{:?}] {}", res.outcome, res.summary);
    if !res.details.is_empty() {
        println!("{}", res.details);
    }
    Ok(())
}
