//! Graphic Packet — Tokio serial worker + egui pixel UI (icons + analog clock).

// `--release` does not hide a console by itself. Rust links a CONSOLE-subsystem
// exe unless told otherwise, and Windows then allocates a terminal on launch.
// Debug builds stay console apps so `cargo run` still shows logs.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use graphic_packet::config::Config;
use graphic_packet::shelllog;
use graphic_packet::tnc::RadioLink;
use graphic_packet::ui;
use graphic_packet::version::{self, APP_NAME};
use tracing::{error, info};

fn main() -> Result<()> {
    let tui = std::env::args().any(|a| a == "--tui");
    // WINDOWS-subsystem release builds have no console. The text UI needs one.
    #[cfg(all(windows, not(debug_assertions)))]
    if tui {
        attach_console();
    }

    shelllog::init();

    info!(
        "{APP_NAME} v{} — {}",
        version::APP_VERSION,
        if tui { "TUI" } else { "pixel UI" }
    );
    info!(
        "shell log {}",
        graphic_packet::paths::data_dir()
            .join("LOG")
            .join("gpng.log")
            .display()
    );

    let config_path = resolve_config_path()?;
    let mut cfg = Config::load(&config_path)
        .map_err(|err| {
            error!("loading config from {}: {err}", config_path.display());
            err
        })
        .with_context(|| format!("loading config from {}", config_path.display()))?;
    graphic_packet::tnc::apply_configured_paclen(&mut cfg);
    if let Err(err) = graphic_packet::transfer::sevenplus::ensure_user_dir(&cfg.paths.user_dir) {
        tracing::warn!("USER dir {}: {err}", cfg.paths.user_dir.display());
    }
    if let Err(err) = graphic_packet::paths::ensure_dir(&cfg.paths.external_dir) {
        tracing::warn!("EXTERNAL dir {}: {err}", cfg.paths.external_dir.display());
    }
    if let Err(err) = graphic_packet::paths::ensure_dir(&cfg.paths.log_dir) {
        tracing::warn!("LOG dir {}: {err}", cfg.paths.log_dir.display());
    }
    if let Err(err) =
        graphic_packet::paths::ensure_dir(&graphic_packet::ui::padlog::pads_dir(&cfg.paths.log_dir))
    {
        tracing::warn!("PADS dir: {err}");
    }
    if let Err(err) = graphic_packet::paths::ensure_dir(&cfg.paths.save_dir) {
        tracing::warn!("SAVE dir {}: {err}", cfg.paths.save_dir.display());
    }
    let mail_dir = graphic_packet::remote::mail::mail_dir();
    if let Err(err) = graphic_packet::remote::mail::ensure_mail_dir(&mail_dir) {
        tracing::warn!("mail dir {}: {err}", mail_dir.display());
    }

    // eframe owns the main thread; drive Tokio in the background.
    // The pixel UI opens the radio from the startup card. `--tui` opens it now.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("tokio runtime")?;

    let radio = RadioLink::with_config(rt.handle().clone(), &cfg.tnc);
    shelllog::watch_termination(rt.handle());
    let ui_result = if tui {
        let mut tnc = cfg.tnc.clone();
        tnc.runtime_log_dir = cfg.paths.log_dir.clone();
        tnc.runtime_modem_max = cfg.session.channels.clamp(1, 10) as u8;
        let (events, cmd_tx) = radio.open(cfg.serial.clone(), tnc);
        ui::run_tui(cfg, events, cmd_tx)
    } else {
        ui::run_gui(cfg, config_path, radio.clone())
    };

    let stopped_driver = radio.shutdown();
    if stopped_driver {
        // Brief pause so Windows releases the COM handle before a quick relaunch.
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    rt.shutdown_timeout(std::time::Duration::from_millis(500));
    if let Err(err) = ui_result {
        error!("UI error: {err}");
        shelllog::mark_clean_exit();
        return Err(err);
    }

    shelllog::mark_clean_exit();
    info!("Graphic Packet stopped");
    Ok(())
}

/// Release builds are GUI-subsystem executables, so they start with no console.
/// `--tui` attaches to the parent terminal, or opens one when launched from Explorer.
#[cfg(all(windows, not(debug_assertions)))]
fn attach_console() {
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    unsafe extern "system" {
        fn AttachConsole(dw_process_id: u32) -> i32;
        fn AllocConsole() -> i32;
    }
    unsafe {
        if AttachConsole(ATTACH_PARENT_PROCESS) == 0 {
            let _ = AllocConsole();
        }
    }
}

fn resolve_config_path() -> Result<PathBuf> {
    for name in ["Config.toml", "config.toml"] {
        if let Some(path) = graphic_packet::paths::find_file(name) {
            return Ok(path);
        }
    }
    let legacy = ["CONFIG.GP", "config.gp"]
        .iter()
        .find_map(|name| graphic_packet::paths::find_file(name));
    let example = graphic_packet::paths::find_file("Config.example.toml");
    let root = legacy
        .as_ref()
        .and_then(|path| path.parent())
        .or_else(|| example.as_ref().and_then(|path| path.parent()))
        .map(Path::to_path_buf)
        .or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|path| path.parent().map(Path::to_path_buf))
        })
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default();
    let config_path = root.join("Config.toml");
    create_config_file(&config_path, example.as_deref())?;
    Ok(config_path)
}

fn create_config_file(path: &Path, example: Option<&Path>) -> Result<()> {
    let contents = if let Some(example) = example {
        fs::read(example)
            .with_context(|| format!("reading config template {}", example.display()))?
    } else {
        toml::to_string_pretty(&Config::default())
            .context("serializing built-in config defaults")?
            .into_bytes()
    };
    let mut file = match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => return Ok(()),
        Err(err) => {
            return Err(err).with_context(|| format!("creating config file {}", path.display()))
        }
    };
    if let Err(err) = file.write_all(&contents) {
        drop(file);
        if let Err(cleanup_err) = fs::remove_file(path) {
            tracing::warn!(
                "could not remove incomplete config {}: {cleanup_err}",
                path.display()
            );
        }
        return Err(err).with_context(|| format!("writing config file {}", path.display()));
    }
    Ok(())
}

#[cfg(test)]
mod startup_config_tests {
    use super::*;

    fn test_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("gpng-config-init-{}-{name}", std::process::id()))
    }

    #[test]
    fn copies_example_without_overwriting_existing_config() {
        let root = test_dir("example");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let example = root.join("Config.example.toml");
        let config = root.join("Config.toml");
        fs::write(&example, "# example\n").unwrap();

        create_config_file(&config, Some(&example)).unwrap();
        assert_eq!(fs::read_to_string(&config).unwrap(), "# example\n");

        let loaded = Config::load(&config).unwrap();
        assert_eq!(
            loaded.station.mycall.first().map(String::as_str),
            Some("N0CALL")
        );
        assert!(fs::read_to_string(&config).unwrap().contains("[station]"));

        fs::write(&config, "# operator config\n").unwrap();
        create_config_file(&config, Some(&example)).unwrap();
        assert_eq!(fs::read_to_string(&config).unwrap(), "# operator config\n");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn creates_parseable_config_when_no_example_exists() {
        let root = test_dir("defaults");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let config = root.join("Config.toml");

        create_config_file(&config, None).unwrap();
        assert!(Config::from_toml_file(&config).is_ok());
        fs::remove_dir_all(root).unwrap();
    }
}
