//! Configuration for the modern Graphic Packet rewrite.
//!
//! Classic GP stored settings in `CONFIG.GP` (and baked defaults into
//! `GP2862K.EXE`). This module:
//!
//! 1. Exposes a typed [`Config`] tree for `Config.toml`.
//! 2. Accepts the historical key names (`MYCALL`, `SERBAUD`, `CHANNELS`, …)
//!    when loading a legacy-style key=value file.
//! 3. Normalises both sources into one runtime structure.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde::de::{self, Deserializer, Visitor};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::ui::channel_bits::{
    MASK_BELL, MASK_ECHO, MASK_REMOTE, MASK_SEVEN_PLUS, MASK_SOFTSCROLL, MASK_UMLAUT,
};

/// Accept a legacy bool (`true` → all bits of `mask`) or an integer bit mask.
fn deserialize_channel_bits<'de, D>(deserializer: D, mask: u32) -> Result<u32, D::Error>
where
    D: Deserializer<'de>,
{
    struct BitsVisitor {
        mask: u32,
    }
    impl<'de> Visitor<'de> for BitsVisitor {
        type Value = u32;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            write!(f, "bool or integer channel bit mask")
        }
        fn visit_bool<E: de::Error>(self, v: bool) -> Result<u32, E> {
            Ok(if v { self.mask } else { 0 })
        }
        fn visit_u64<E: de::Error>(self, v: u64) -> Result<u32, E> {
            Ok((v as u32) & self.mask)
        }
        fn visit_i64<E: de::Error>(self, v: i64) -> Result<u32, E> {
            if v < 0 {
                return Ok(0);
            }
            Ok((v as u32) & self.mask)
        }
    }
    deserializer.deserialize_any(BitsVisitor { mask })
}

fn de_umlaut<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    deserialize_channel_bits(d, MASK_UMLAUT)
}
fn de_softscroll<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    deserialize_channel_bits(d, MASK_SOFTSCROLL)
}
fn de_echo<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    deserialize_channel_bits(d, MASK_ECHO)
}
fn de_bell<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    deserialize_channel_bits(d, MASK_BELL)
}
fn de_seven_plus<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    deserialize_channel_bits(d, MASK_SEVEN_PLUS)
}
fn de_remote<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    deserialize_channel_bits(d, MASK_REMOTE)
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to read config from {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid TOML in {path}: {source}")]
    Toml {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },
    #[error("legacy config parse error in {path}: {message}")]
    Legacy { path: PathBuf, message: String },
}

// ---------------------------------------------------------------------------
// Root configuration
// ---------------------------------------------------------------------------

/// Complete runtime configuration (modern + legacy-mapped).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub station: StationConfig,
    pub serial: SerialConfig,
    pub session: SessionConfig,
    pub buffers: BufferConfig,
    /// Subscription rooms, per-room scrollback, and chat repeats.
    pub subscriptions: SubscriptionConfig,
    pub paths: PathConfig,
    pub tnc: TncConfig,
    /// Extra radio on MQTT. The node is this PC, not a callsign. Plain TCP, no TLS.
    pub mqtt: MqttConfig,
    pub colors: ColorConfig,
    pub beacon: BeaconConfig,
    pub print: PrintConfig,
    /// Last native window place and size.
    pub window: WindowConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            station: StationConfig::default(),
            serial: SerialConfig::default(),
            session: SessionConfig::default(),
            buffers: BufferConfig::default(),
            subscriptions: SubscriptionConfig::default(),
            paths: PathConfig::default(),
            tnc: TncConfig::default(),
            mqtt: MqttConfig::default(),
            colors: ColorConfig::default(),
            beacon: BeaconConfig::default(),
            print: PrintConfig::default(),
            window: WindowConfig::default(),
        }
    }
}

impl Config {
    /// Load `Config.toml` if present; otherwise return defaults.
    ///
    /// Also tries a sibling legacy `CONFIG.GP` / `config.gp` and merges
    /// recognised keys on top of the TOML (or defaults).
    pub fn load(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let path = path.as_ref();
        let mut cfg = if path.exists() {
            let text = fs::read_to_string(path).map_err(|source| ConfigError::Io {
                path: path.to_path_buf(),
                source,
            })?;
            // A previous save could leave `chrome.qrg_mhz` inside `[session]`
            // and a real `[session.chrome]` as well. TOML rejects that, so
            // drop the dotted copy and keep the section the operator saved.
            let opened = drop_shadowed_dotted_keys(&text);
            let upgraded = upgrade_document(&opened).map_err(|source| ConfigError::Toml {
                path: path.to_path_buf(),
                source,
            })?;
            let patched = insert_missing_keys(&opened, &upgraded.missing);
            if patched != text {
                if !upgraded.missing.is_empty() {
                    let names = upgraded
                        .missing
                        .iter()
                        .map(|(key, _)| key.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    tracing::info!("stored missing settings in {}: {names}", path.display());
                }
                if let Err(err) = fs::write(path, &patched) {
                    tracing::warn!(
                        "could not store missing settings in {}: {err}",
                        path.display()
                    );
                }
            }
            for key in &upgraded.replaced {
                tracing::warn!(
                    "config {key} cannot be read by this version — using the built-in default"
                );
            }
            let store_aliases = links_missing_alias(&opened);
            if store_aliases {
                if let Err(err) =
                    put_key(path, "tnc", "links", &links_toml(&upgraded.cfg.tnc.links))
                {
                    tracing::warn!("could not store modem names in {}: {err}", path.display());
                } else {
                    tracing::info!("stored modem names in {}", path.display());
                }
            }
            upgraded.cfg
        } else {
            tracing::warn!(
                "config file {} not found — using built-in defaults",
                path.display()
            );
            Self::default()
        };

        // Optional legacy overlay next to the modern file, or classic name.
        let legacy_candidates = [
            path.with_file_name("CONFIG.GP"),
            path.with_file_name("config.gp"),
            PathBuf::from("CONFIG.GP"),
        ];
        for candidate in &legacy_candidates {
            if candidate.exists() && candidate != path {
                tracing::info!("merging legacy settings from {}", candidate.display());
                cfg.merge_legacy_file(candidate)?;
                break;
            }
        }

        cfg.capture_own_calls();
        cfg.normalize_spy_calls();
        // CHANNELS = per-modem max connections (not GUI slot count). GUI is always 10..16.
        cfg.session.channels = cfg.session.channels.clamp(1, 10);
        cfg.tnc.runtime_modem_max = cfg.session.channels.clamp(1, 10) as u8;
        cfg.session.language = crate::i18n::migrate_language(&cfg.session.language);
        crate::i18n::set_language(&cfg.session.language);
        // Relative dirs follow Config.toml, so a release copy works even when
        // the process is started with a different working directory.
        let base = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        cfg.paths.user_dir = anchor_to(base, cfg.paths.user_dir);
        cfg.paths.external_dir = anchor_to(base, cfg.paths.external_dir);
        cfg.paths.save_dir = anchor_to(base, cfg.paths.save_dir);
        cfg.paths.log_dir = anchor_to(base, cfg.paths.log_dir);
        cfg.paths.spy_dir = anchor_to(base, cfg.paths.spy_dir);
        cfg.buffers.snap_steps();
        cfg.normalize_subscriptions();
        Ok(cfg)
    }

    /// Parse a modern TOML configuration file.
    ///
    /// Settings this version added are filled from [`Config::default`] when
    /// the file does not have them. A value the new field cannot read is
    /// replaced with that default so one old line cannot reject the file.
    pub fn from_toml_file(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let path = path.as_ref();
        let text = fs::read_to_string(path).map_err(|source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        upgrade_document(&text)
            .map(|upgraded| {
                let mut cfg = upgraded.cfg;
                cfg.normalize_subscriptions();
                cfg
            })
            .map_err(|source| ConfigError::Toml {
                path: path.to_path_buf(),
                source,
            })
    }

    /// Rooms live under `[subscriptions]`. An older file that only has
    /// `session.subscriptions` is copied across once. No rooms at all
    /// becomes `GLOBAL` and `GPNG`.
    pub fn normalize_subscriptions(&mut self) {
        let defaults = ["GLOBAL", "GPNG"];
        let rooms_are_default = self.subscriptions.rooms.is_empty()
            || (self.subscriptions.rooms.len() == defaults.len()
                && self
                    .subscriptions
                    .rooms
                    .iter()
                    .zip(defaults)
                    .all(|(have, want)| have.eq_ignore_ascii_case(want)));
        if rooms_are_default && !self.session.subscriptions.is_empty() {
            let legacy_is_default = self.session.subscriptions.len() == defaults.len()
                && self
                    .session
                    .subscriptions
                    .iter()
                    .zip(defaults)
                    .all(|(have, want)| have.eq_ignore_ascii_case(want));
            if self.subscriptions.rooms.is_empty() || !legacy_is_default {
                self.subscriptions.rooms = self.session.subscriptions.clone();
            }
        }
        self.subscriptions.clamp();
        if self.subscriptions.rooms.is_empty() {
            self.subscriptions.rooms = defaults.iter().map(|room| (*room).to_string()).collect();
        }
        self.session.subscriptions = self.subscriptions.rooms.clone();
    }

    /// Overlay values from a classic `CONFIG.GP` key=value document.
    pub fn merge_legacy_file(&mut self, path: impl AsRef<Path>) -> Result<(), ConfigError> {
        let path = path.as_ref();
        let text = fs::read_to_string(path).map_err(|source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        self.merge_legacy_text(&text)
            .map_err(|message| ConfigError::Legacy {
                path: path.to_path_buf(),
                message,
            })
    }

    /// Apply legacy `KEY = value` lines (semicolon comments, case-insensitive keys).
    pub fn merge_legacy_text(&mut self, text: &str) -> Result<(), String> {
        // TNCINI / TNCDEI / TNCDOS may appear multiple times — collect then replace.
        let mut tnc_init = Vec::new();
        let mut tnc_dei = Vec::new();
        let mut tnc_dos = Vec::new();
        let mut saw_tnc_init = false;
        let mut saw_tnc_dei = false;
        let mut saw_tnc_dos = false;

        for (lineno, raw) in text.lines().enumerate() {
            let line = strip_legacy_comment(raw).trim();
            if line.is_empty() {
                continue;
            }

            let (key, value) = split_legacy_kv(line)
                .ok_or_else(|| format!("line {}: expected KEY = VALUE, got `{raw}`", lineno + 1))?;
            let key_upper = key.to_ascii_uppercase();
            let value = value.trim();

            match key_upper.as_str() {
                // --- station ------------------------------------------------
                "MYCALL" => {
                    self.station.mycall = split_csv(value);
                }
                "ZONE" => self.station.zone = value.to_string(),
                "TIME" => {
                    self.station.time_offset_minutes = parse_i32(value, "TIME")?;
                }

                // --- serial -------------------------------------------------
                "SERBAUD" => self.serial.baud = parse_u32(value, "SERBAUD")?,
                "SERNR" => {
                    self.serial.com_number = parse_u32(value, "SERNR")?;
                    // Windows: synthesise COMn when the operator only set SERNR.
                    // Other OSes keep the existing port (or leave it empty).
                    #[cfg(windows)]
                    if self.serial.port.is_empty() || self.serial.port.starts_with("COM") {
                        self.serial.port = format!("COM{}", self.serial.com_number);
                    }
                }
                "SERPORT" => {
                    self.serial.io_port = Some(parse_hex_or_dec(value)?);
                }
                "SERIRQ" => self.serial.irq = Some(parse_u32(value, "SERIRQ")?),
                "FASTPOLL" => self.serial.fast_poll = value.to_ascii_lowercase(),
                "MULTIPORT" => self.serial.multiport = value.to_ascii_lowercase(),

                // --- session ------------------------------------------------
                "CHANNELS" => self.session.channels = parse_u32(value, "CHANNELS")?,
                "MAXSPY" => self.session.max_spy = parse_u32(value, "MAXSPY")?,
                "CONNECTBELL" => {
                    self.session.connect_bell = parse_u32(value, "CONNECTBELL")?;
                }
                "RXCLICK" => self.session.rx_click = parse_u32(value, "RXCLICK")?,
                "SCREENSAVE" => {
                    self.session.screensave_minutes = parse_u32(value, "SCREENSAVE")?;
                }
                "POPUPTIME" => {
                    self.session.popup_time_seconds = parse_u32(value, "POPUPTIME")?;
                }
                "POPUPENABLEKEYBOARD" => {
                    self.session.popup_enable_keyboard = parse_boolish(value);
                }
                "INSERTMONLINE" => self.session.insert_mon_line = parse_boolish(value),
                "QUESTIONS" => self.session.questions = parse_boolish(value),
                "BACKUP" => self.session.backup = parse_boolish(value),
                "ZOOM" => self.session.zoom = parse_u32(value, "ZOOM")?,
                "PADFONT" => {
                    self.session.pad_font_size = parse_u32(value, "PADFONT")?;
                }
                "PROMPT" => self.session.prompt = value.to_string(),
                "NONAME" => self.session.noname = value.to_string(),
                "REMOTELANGUAGE" | "LANGUAGE" => {
                    self.session.language = crate::i18n::migrate_language(value);
                }
                "SECURITY" => self.session.security = parse_boolish(value),
                "REMOTE" => self.session.remote = split_csv(value),
                "NOREMOTE" => self.session.no_remote = split_csv(value),
                // Comma-separated phrases; spaces inside a phrase matter (`fm DB0SGL`).
                "AUTOSPY" => self.session.auto_spy = split_csv(value),
                "NOAUTOSPY" => self.session.no_auto_spy = split_csv(value),
                "AUTOSPYMINIMUMSAVE" => {
                    self.session.auto_spy_minimum_save = parse_u32(value, "AUTOSPYMINIMUMSAVE")?;
                }

                // --- buffers ------------------------------------------------
                "TEXTBUFFER" => {
                    self.buffers.text_buffer = parse_u32_list(value, "TEXTBUFFER")?;
                }
                "EDITBUFFER" => {
                    self.buffers.edit_buffer = parse_u32(value, "EDITBUFFER")?;
                }
                "CHECKBUFFER" => {
                    self.buffers.check_buffer = parse_u32(value, "CHECKBUFFER")?;
                }
                "LISTBUFFER" => {
                    self.buffers.list_buffer = parse_u32(value, "LISTBUFFER")?;
                }
                "SPYBUFFER" => {
                    self.buffers.spy_buffer = parse_u32(value, "SPYBUFFER")?;
                }
                "MHBUFFER" => self.buffers.mh_buffer = parse_u32(value, "MHBUFFER")?,
                "INPUTBUFFER" => {
                    self.buffers.input_buffer = parse_u32(value, "INPUTBUFFER")?;
                }
                "PACLEN" | "PACKETPAYLOAD" => {
                    self.buffers.packet_payload = parse_u32(value, "PACLEN")?;
                }

                // --- paths --------------------------------------------------
                "USERDIR" => self.paths.user_dir = PathBuf::from(value),
                "EXTERNALDIR" => self.paths.external_dir = PathBuf::from(value),
                "SAVEDIR" => self.paths.save_dir = PathBuf::from(value),
                "LOGDIR" => self.paths.log_dir = PathBuf::from(value),
                "SPYDIR" => self.paths.spy_dir = PathBuf::from(value),

                // --- TNC command lists (multi-valued) -----------------------
                "TNCINI" => {
                    saw_tnc_init = true;
                    tnc_init.push(value.to_string());
                }
                "TNCDEI" => {
                    saw_tnc_dei = true;
                    tnc_dei.push(value.to_string());
                }
                "TNCDOS" => {
                    saw_tnc_dos = true;
                    tnc_dos.push(value.to_string());
                }

                // --- colours (legacy VGA names) -----------------------------
                "CLOCKBACKGROUND" => self.colors.clock_background = value.to_string(),
                "INPUTFOREGROUND" => self.colors.input_foreground = value.to_string(),
                "INPUTBACKGROUND" => self.colors.input_background = value.to_string(),
                "MONITORFOREGROUND" => {
                    self.colors.monitor_foreground = value.to_string();
                }
                "MONITORBACKGROUND" => {
                    self.colors.monitor_background = value.to_string();
                }
                "CONNECTFOREGROUND" => {
                    self.colors.connect_foreground = value.to_string();
                }
                "CONNECTBACKGROUND" => {
                    self.colors.connect_background = value.to_string();
                }
                "STATEBACKGROUND" => self.colors.state_background = value.to_string(),
                "STATEFOREGROUND" => self.colors.state_foreground = value.to_string(),
                "MENUBACKGROUND" => self.colors.menu_background = value.to_string(),
                "MENUFOREGROUND" => self.colors.menu_foreground = value.to_string(),
                "MENUINVERSATTR" => self.colors.menu_invers_attr = value.to_string(),
                "BORDERATTR" => self.colors.border_attr = value.to_string(),
                "CONNECTINVERSATTR" => {
                    self.colors.connect_invers_attr = value.to_string();
                }
                "MONITORINVERSATTR" => {
                    self.colors.monitor_invers_attr = value.to_string();
                }
                "MONITORINFOERROR" => {
                    self.colors.monitor_infoerror = value.to_string();
                }
                "EDITORFOREGROUND" => {
                    self.colors.editor_foreground = value.to_string();
                }
                "EDITORBACKGROUND" => {
                    self.colors.editor_background = value.to_string();
                }
                "CHECKFOREGROUND" => self.colors.check_foreground = value.to_string(),
                "CHECKBACKGROUND" => self.colors.check_background = value.to_string(),
                "CHECKINVERSATTR" => {
                    self.colors.check_invers_attr = value.to_string();
                }
                "EDITORINVERSATTR" => {
                    self.colors.editor_invers_attr = value.to_string();
                }
                "LISTBACKGROUND" => self.colors.list_background = value.to_string(),
                "LISTFOREGROUND" => self.colors.list_foreground = value.to_string(),
                "LISTINVERSATTR" => self.colors.list_invers_attr = value.to_string(),
                "MHBACKGROUND" => self.colors.mh_background = value.to_string(),
                "MHFOREGROUND" => self.colors.mh_foreground = value.to_string(),
                "MHINVERSATTR" => self.colors.mh_invers_attr = value.to_string(),
                "SPYBACKGROUND" => self.colors.spy_background = value.to_string(),
                "SPYFOREGROUND" => self.colors.spy_foreground = value.to_string(),
                "SPYINVERSATTR" => self.colors.spy_invers_attr = value.to_string(),

                // --- printer ------------------------------------------------
                "DEFAULTPRINT" => {
                    self.print.default_print = parse_u8_list(value, "DEFAULTPRINT")?;
                }
                "INVERSPRINT" => {
                    self.print.invers_print = parse_u8_list(value, "INVERSPRINT")?;
                }

                "LOG" => {
                    self.session.log = parse_on_off(value);
                }
                "QRG" => {
                    if let Ok(text) = crate::journal::normalize_qrg(value) {
                        if let Ok(mhz) = text.parse::<f64>() {
                            self.session.chrome.qrg_mhz = mhz;
                        }
                        self.session.qrg_text = text;
                    } else {
                        self.session.qrg_text = value.trim().chars().take(7).collect();
                    }
                }
                "UTC" => {
                    self.session.utc_offset_min = parse_i32(value, "UTC")?;
                }

                // Known but ignored modern-irrelevant keys (e.g. GRAPHIC=VGA).
                "GRAPHIC" => {
                    tracing::debug!("ignoring legacy display key `{key_upper}`");
                }

                other => {
                    tracing::debug!("unrecognised legacy key `{other}` — skipped");
                }
            }
        }

        if saw_tnc_init {
            self.tnc.init = tnc_init;
        }
        if saw_tnc_dei {
            self.tnc.deinit = tnc_dei;
        }
        if saw_tnc_dos {
            self.tnc.dos_shell = tnc_dos;
        }

        Ok(())
    }

    /// Primary station callsign (monitor / channel-0 MYCALL).
    pub fn primary_mycall(&self) -> &str {
        self.station
            .mycall
            .first()
            .map(String::as_str)
            .unwrap_or("N0CALL")
    }

    /// Callsign base without `-SSID` (`NL0MSK-2` → `NL0MSK`).
    pub fn mycall_base(call: &str) -> &str {
        call.split('-').next().unwrap_or(call)
    }

    /// Classic per-channel identity: `{base}-{channel}` (channel `0` = bare base).
    pub fn channel_ssid_mycall(primary: &str, channel: u8) -> String {
        let base = Self::mycall_base(primary);
        if channel == 0 {
            base.to_string()
        } else {
            format!("{base}-{channel}")
        }
    }

    /// True if `call` is our station (same base as primary MYCALL).
    pub fn is_own_call(&self, call: &str) -> bool {
        Self::mycall_base(call).eq_ignore_ascii_case(Self::mycall_base(self.primary_mycall()))
    }

    /// MYCALL for a slot: `0` = monitor / global, `1..=N` = channel.
    /// Channels without an override fall back to the primary call.
    pub fn mycall_for_slot(&self, slot: u8) -> &str {
        let idx = slot as usize;
        self.station
            .mycall
            .get(idx)
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.primary_mycall())
    }

    /// Set MYCALL for a slot (extends the list as needed). Returns the
    /// normalised callsign. An empty channel call joins the global pool.
    pub fn set_mycall_for_slot(&mut self, slot: u8, call: &str) -> Result<String, String> {
        if slot != 0 && call.trim().is_empty() {
            let idx = slot as usize;
            let primary = self.primary_mycall().to_string();
            while self.station.mycall.len() <= idx {
                self.station.mycall.push(primary.clone());
            }
            self.station.mycall[idx].clear();
            return Ok(primary);
        }
        let call = normalize_mycall(call)?;
        let idx = slot as usize;
        let primary = self.primary_mycall().to_string();
        while self.station.mycall.len() <= idx {
            self.station.mycall.push(primary.clone());
        }
        self.station.mycall[idx] = call.clone();
        if slot == 0 {
            self.tnc.runtime_mycall = call.clone();
        }
        self.capture_own_calls();
        Ok(call)
    }

    /// Refresh the calls TFPCX treats as local. Those never go into the host file.
    pub fn capture_own_calls(&mut self) {
        self.tnc.runtime_mycall = self.primary_mycall().to_string();
        let mut own: Vec<String> = self
            .station
            .mycall
            .iter()
            .filter(|call| !call.trim().is_empty())
            .cloned()
            .collect();
        if own.is_empty() && !self.tnc.runtime_mycall.is_empty() {
            own.push(self.tnc.runtime_mycall.clone());
        }
        self.tnc.runtime_own_calls = own;
    }

    /// Rewrite the `mycall = [...]` line in a Config.toml, keeping comments.
    pub fn persist_mycall(&self, path: impl AsRef<Path>) -> Result<(), String> {
        let path = path.as_ref();
        let list = self
            .station
            .mycall
            .iter()
            .map(|c| format!("\"{}\"", c.replace('"', "")))
            .collect::<Vec<_>>()
            .join(", ");
        upsert_toml_key(path, None, "mycall", &format!("[{list}]"))
    }

    /// Rewrite `locator` under `[station]` in Config.toml.
    pub fn persist_locator(&self, path: impl AsRef<Path>) -> Result<(), String> {
        put_key(
            path.as_ref(),
            "station",
            "locator",
            &toml_string(&self.station.locator),
        )
    }

    /// Rewrite / create the `[session.chrome]` block for session-bar buttons.
    pub fn persist_chrome(&self, path: impl AsRef<Path>) -> Result<(), String> {
        let path = path.as_ref();
        let c = &self.session.chrome;
        let ctext = toml_string(&c.ctext);
        let channel_ctext = c
            .channel_ctext
            .iter()
            .map(|path| toml_string(path))
            .collect::<Vec<_>>()
            .join(", ");
        let qrg = crate::journal::format_mhz(c.qrg_mhz);
        let body = format!(
            "qrg_mhz = {qrg}\n\
             ctext = {ctext}\n\
             channel_ctext = [{channel_ctext}]\n\
             umlaut = {}\n\
             softscroll = {}\n\
             echo = {}\n\
             bell = {}\n\
             seven_plus = {}\n\
             remote = {}\n\
             scr_lock = {}\n\
             hour_gong = {}\n",
            c.umlaut, c.softscroll, c.echo, c.bell, c.seven_plus, c.remote, c.scr_lock, c.hour_gong,
        );
        upsert_toml_section(path, "session.chrome", &body)
    }

    /// Keep `//Language` / Setup language across a restart (`language` in Config.toml).
    pub fn persist_language(&self, path: impl AsRef<Path>) -> Result<(), String> {
        let value = toml_string(&self.session.language);
        upsert_toml_key(path.as_ref(), None, "language", &value)
    }

    /// Ensure `spy_calls` has 10 entries; rewrite the TOML array.
    pub fn normalize_spy_calls(&mut self) {
        self.session.spy_calls.resize(10, String::new());
    }

    pub fn persist_spy_calls(&self, path: impl AsRef<Path>) -> Result<(), String> {
        let path = path.as_ref();
        let mut calls = self.session.spy_calls.clone();
        calls.resize(10, String::new());
        let list = calls
            .iter()
            .map(|c| toml_string(c))
            .collect::<Vec<_>>()
            .join(", ");
        // Prefer updating existing key; if missing, append under [session].
        match upsert_toml_key(path, None, "spy_calls", &format!("[{list}]")) {
            Ok(()) => Ok(()),
            Err(_) => append_section_key(path, "session", "spy_calls", &format!("[{list}]")),
        }
    }

    /// Setup menu values. Written into Config.toml (DOS used `CSTAT.GPB`).
    pub fn persist_setup(&self, path: impl AsRef<Path>) -> Result<(), String> {
        let path = path.as_ref();
        let s = &self.session;
        put_key(
            path,
            "session",
            "backup",
            if s.backup { "true" } else { "false" },
        )?;
        put_key(path, "session", "rx_click", &s.rx_click.to_string())?;
        put_key(
            path,
            "session",
            "max_spy",
            &s.max_spy.clamp(1, 8).to_string(),
        )?;
        put_key(path, "session", "connect_bell", &s.connect_bell.to_string())?;
        put_key(
            path,
            "session",
            "insert_mon_line",
            if s.insert_mon_line { "true" } else { "false" },
        )?;
        put_key(
            path,
            "session",
            "digipeater",
            if s.digipeater { "true" } else { "false" },
        )?;
        put_key(
            path,
            "session",
            "digipeat_routes_configured",
            if s.digipeat_routes_configured {
                "true"
            } else {
                "false"
            },
        )?;
        let routes = s
            .digipeat_routes
            .iter()
            .map(|pair| format!("[{}, {}]", pair[0], pair[1]))
            .collect::<Vec<_>>()
            .join(", ");
        put_key(path, "session", "digipeat_routes", &format!("[{routes}]"))?;
        put_key(path, "session", "prompt", &toml_string(&s.prompt))?;
        put_key(path, "session", "language", &toml_string(&s.language))?;
        put_key(path, "session", "zoom", &s.zoom.to_string())?;
        put_key(
            path,
            "session",
            "pad_font_size",
            &clamp_pad_font(s.pad_font_size).to_string(),
        )?;
        put_key(path, "session", "icon_file", &toml_string(&s.icon_file))?;
        put_key(
            path,
            "session",
            "input_columns",
            &s.input_columns.to_string(),
        )?;
        put_key(path, "session", "editor_wrap", &s.editor_wrap.to_string())?;
        put_key(
            path,
            "session",
            "editor_bak",
            if s.editor_bak { "true" } else { "false" },
        )?;
        put_key(path, "session", "bbs_channel", &s.bbs_channel.to_string())?;
        put_key(path, "session", "list_channel", &s.list_channel.to_string())?;
        put_key(path, "session", "file_drawer", &toml_string(&s.file_drawer))?;
        put_key(
            path,
            "session",
            "subscriptions",
            &toml_string_list(&self.subscriptions.rooms),
        )?;
        put_key(path, "session", "auto_spy", &toml_string_list(&s.auto_spy))?;
        put_key(
            path,
            "session",
            "no_auto_spy",
            &toml_string_list(&s.no_auto_spy),
        )?;
        put_key(
            path,
            "session",
            "mheard_clean_days",
            &s.mheard_clean_days.clamp(0, 365).to_string(),
        )?;
        put_key(
            path,
            "buffers",
            "packet_payload",
            &self.buffers.packet_payload.to_string(),
        )?;
        put_key(
            path,
            "buffers",
            "text_buffer",
            &format!(
                "[{}, {}]",
                self.buffers.monitor_lines(),
                self.buffers.channel_lines()
            ),
        )?;
        put_key(
            path,
            "buffers",
            "check_buffer",
            &self.buffers.check_buffer.to_string(),
        )?;
        put_key(
            path,
            "buffers",
            "list_buffer",
            &self.buffers.list_buffer.to_string(),
        )?;
        put_key(
            path,
            "buffers",
            "spy_buffer",
            &self.buffers.spy_buffer.to_string(),
        )?;
        put_key(
            path,
            "buffers",
            "mh_buffer",
            &self.buffers.mh_buffer.to_string(),
        )?;
        let rooms = toml_string_list(&self.subscriptions.rooms);
        let body = format!(
            "# Lines kept in each Subscription room.\nbuffer = {}\n# Times our chat is sent. 1 is once.\nrepeats = {}\n# Minutes between those sends. At most 15.\ninterval_minutes = {}\n# WIDEx-y hops requested on our Subscription sends. Above 0, any WIDEn-x\n# with hops left is relayed and y is counted down. 0 is off. At most 8.\nmax_hops = {}\n# UI destinations. ADD / DEL write this list. Empty becomes GLOBAL and GPNG.\nrooms = {rooms}\n",
            self.subscriptions.buffer,
            self.subscriptions.repeats,
            self.subscriptions.interval_minutes,
            self.subscriptions.max_hops,
        );
        upsert_toml_section(path, "subscriptions", &body)?;
        put_key(path, "session", "subscriptions", &rooms)?;
        let c = &self.colors;
        for (key, value) in [
            ("clock_background", c.clock_background.as_str()),
            ("input_background", c.input_background.as_str()),
            ("input_foreground", c.input_foreground.as_str()),
            ("input_invers_attr", c.input_invers_attr.as_str()),
            ("monitor_background", c.monitor_background.as_str()),
            ("monitor_foreground", c.monitor_foreground.as_str()),
            ("monitor_invers_attr", c.monitor_invers_attr.as_str()),
            ("monitor_infoerror", c.monitor_infoerror.as_str()),
            ("connect_background", c.connect_background.as_str()),
            ("connect_foreground", c.connect_foreground.as_str()),
            ("connect_invers_attr", c.connect_invers_attr.as_str()),
            ("editor_background", c.editor_background.as_str()),
            ("editor_foreground", c.editor_foreground.as_str()),
            ("editor_invers_attr", c.editor_invers_attr.as_str()),
            ("check_background", c.check_background.as_str()),
            ("check_foreground", c.check_foreground.as_str()),
            ("check_invers_attr", c.check_invers_attr.as_str()),
            ("list_background", c.list_background.as_str()),
            ("list_foreground", c.list_foreground.as_str()),
            ("list_invers_attr", c.list_invers_attr.as_str()),
            ("mh_background", c.mh_background.as_str()),
            ("mh_foreground", c.mh_foreground.as_str()),
            ("mh_invers_attr", c.mh_invers_attr.as_str()),
            ("spy_background", c.spy_background.as_str()),
            ("spy_foreground", c.spy_foreground.as_str()),
            ("spy_invers_attr", c.spy_invers_attr.as_str()),
            ("map_background", c.map_background.as_str()),
            ("map_foreground", c.map_foreground.as_str()),
            ("map_grid", c.map_grid.as_str()),
            ("map_qth", c.map_qth.as_str()),
            ("map_heard", c.map_heard.as_str()),
            ("state_background", c.state_background.as_str()),
            ("state_foreground", c.state_foreground.as_str()),
            ("state_invers_attr", c.state_invers_attr.as_str()),
            ("menu_background", c.menu_background.as_str()),
            ("menu_foreground", c.menu_foreground.as_str()),
            ("menu_invers_attr", c.menu_invers_attr.as_str()),
        ] {
            put_key(path, "colors", key, &toml_string(value))?;
        }
        put_key(
            path,
            "station",
            "locator",
            &toml_string(&self.station.locator),
        )?;
        let b = &self.beacon;
        let radios = b
            .radios
            .iter()
            .map(|r| {
                format!(
                    "{{ port = {}, source = {}, text = {}, file = {} }}",
                    r.port,
                    toml_string(&r.source),
                    toml_string(&r.text),
                    toml_string(&r.file)
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        let body = format!(
            "address = {}\nsource = {}\ntext = {}\nfile = {}\nperiod_minutes = {}\nradios = [{}]\n",
            toml_string(&b.address),
            toml_string(&b.source),
            toml_string(&b.text),
            toml_string(&b.file),
            b.period_minutes,
            radios,
        );
        upsert_toml_section(path, "beacon", &body)?;
        self.persist_mqtt(path)
    }

    /// iNET broker, login, and country. Written under `[mqtt]`.
    pub fn persist_mqtt(&self, path: impl AsRef<Path>) -> Result<(), String> {
        let path = path.as_ref();
        let m = &self.mqtt;
        let country = normalize_mqtt_country(&m.country);
        let body = format!(
            "# Plain TCP to the broker. No TLS and no websocket.\n\
             # The node is this PC, at GPng/{{HAM or CBR}}/{{country}}/{{node}}. It is not stored here.\n\
             # status is online or offline. callsign is its own retained value.\n\
             host = {}\nport = {}\nusername = {}\npassword = {}\nmount = {}\ncountry = {}\nlicensed_amateur = {}\nlocal_only = {}\nenabled = {}\n",
            toml_string(m.host.trim()),
            m.port,
            toml_string(m.username.trim()),
            toml_string(&m.password),
            toml_string(if m.mount.trim().is_empty() {
                "GPng"
            } else {
                m.mount.trim()
            }),
            toml_string(&country),
            m.licensed_amateur,
            if m.local_only { "true" } else { "false" },
            if m.enabled { "true" } else { "false" },
        );
        upsert_toml_section(path, "mqtt", &body)
    }

    /// Startup radio card: protocol, KISS serial/TCP, COM port, baud, and modem names.
    pub fn persist_radio(&self, path: impl AsRef<Path>) -> Result<(), String> {
        let path = path.as_ref();
        put_key(path, "tnc", "protocol", &toml_string(&self.tnc.protocol))?;
        put_key(
            path,
            "tnc",
            "kiss_transport",
            &toml_string(&self.tnc.kiss_transport),
        )?;
        put_key(
            path,
            "tnc",
            "kiss_axlora_probe",
            &self.tnc.kiss_axlora_probe.to_string(),
        )?;
        put_key(
            path,
            "tnc",
            "kiss_axlora_port",
            &self.tnc.kiss_axlora_port.to_string(),
        )?;
        put_key(
            path,
            "tnc",
            "kiss_tcp_host",
            &toml_string(&self.tnc.kiss_tcp_host),
        )?;
        put_key(
            path,
            "tnc",
            "kiss_tcp_port",
            &self.tnc.kiss_tcp_port.to_string(),
        )?;
        put_key(path, "serial", "port", &toml_string(&self.serial.port))?;
        put_key(
            path,
            "serial",
            "port_detail",
            &toml_string(&self.serial.port_detail),
        )?;
        put_key(path, "serial", "baud", &self.serial.baud.to_string())?;
        put_key(
            path,
            "serial",
            "com_number",
            &self.serial.com_number.to_string(),
        )?;
        put_key(path, "tnc", "links", &links_toml(&self.tnc.links))?;
        for slot in 0..3 {
            put_key(
                path,
                "tnc",
                &format!("kiss_ini_modem_{slot}"),
                &toml_string(self.tnc.kiss_ini_modem(slot)),
            )?;
            put_key(
                path,
                "tnc",
                &format!("kiss_close_modem_{slot}"),
                &toml_string(self.tnc.kiss_close_modem(slot)),
            )?;
            if let Some(on) = self.tnc.kiss_dtr_modem_saved(slot) {
                put_key(
                    path,
                    "tnc",
                    &format!("kiss_dtr_pulse_modem_{slot}"),
                    if on { "true" } else { "false" },
                )?;
            }
            if let Some(on) = self.tnc.kiss_defaults_modem_saved(slot) {
                put_key(
                    path,
                    "tnc",
                    &format!("kiss_defaults_modem_{slot}"),
                    if on { "true" } else { "false" },
                )?;
            }
        }
        Ok(())
    }

    /// Outer position and inner size of the native window.
    pub fn persist_window(&self, path: impl AsRef<Path>) -> Result<(), String> {
        let w = &self.window;
        let pos = match (w.x, w.y) {
            (Some(x), Some(y)) => format!("x = {x:.0}\ny = {y:.0}\n"),
            _ => String::new(),
        };
        let body = format!(
            "{pos}width = {width:.0}\nheight = {height:.0}\nmaximized = {}\n",
            w.maximized,
            width = w.width,
            height = w.height,
        );
        upsert_toml_section(path.as_ref(), "window", &body)
    }
}

fn put_key(path: &Path, section: &str, key: &str, value: &str) -> Result<(), String> {
    match upsert_toml_key(path, None, key, value) {
        Ok(()) => Ok(()),
        Err(_) => append_section_key(path, section, key, value),
    }
}

fn append_section_key(path: &Path, section: &str, key: &str, value: &str) -> Result<(), String> {
    let text = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let header = format!("[{section}]");
    let mut out = String::with_capacity(text.len() + 64);
    let mut inserted = false;
    let ends_nl = text.ends_with('\n');
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0usize;
    while i < lines.len() {
        out.push_str(lines[i]);
        out.push('\n');
        if !inserted && lines[i].trim().eq_ignore_ascii_case(&header) {
            // Insert after [session] header (before next section or at end of session keys).
            let mut j = i + 1;
            while j < lines.len() {
                let t = lines[j].trim();
                if t.starts_with('[') && t.ends_with(']') {
                    break;
                }
                j += 1;
            }
            for line in &lines[i + 1..j] {
                out.push_str(line);
                out.push('\n');
            }
            out.push_str(&format!("{key} = {value}\n"));
            inserted = true;
            i = j;
            continue;
        }
        i += 1;
    }
    if !inserted {
        out.push_str(&format!("\n{header}\n{key} = {value}\n"));
    }
    if !ends_nl && out.ends_with('\n') {
        out.pop();
    }
    fs::write(path, out).map_err(|e| format!("write {}: {e}", path.display()))
}

/// `#` comment after the value. A hash inside quotes stays part of the value.
fn trailing_hash_comment(line: &str) -> &str {
    let mut quote = false;
    let mut escape = false;
    for (i, c) in line.char_indices() {
        if escape {
            escape = false;
            continue;
        }
        match c {
            '\\' if quote => escape = true,
            '"' => quote = !quote,
            '#' if !quote => return line[i..].trim_end(),
            _ => {}
        }
    }
    ""
}

/// A saved modem with no `alias` still means `fm`, and that default is written back.
fn links_missing_alias(text: &str) -> bool {
    let Ok(doc) = toml::from_str::<toml::Value>(text) else {
        return false;
    };
    let Some(links) = doc
        .get("tnc")
        .and_then(|tnc| tnc.get("links"))
        .and_then(|links| links.as_array())
    else {
        return false;
    };
    links.iter().any(|link| {
        let Some(table) = link.as_table() else {
            return false;
        };
        match table.get("alias").and_then(|value| value.as_str()) {
            Some(raw) if !raw.trim().is_empty() => false,
            _ => true,
        }
    })
}

fn links_toml(links: &[TncLink]) -> String {
    let body = links
        .iter()
        .map(|link| {
            let ports = link
                .ports
                .iter()
                .map(u8::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            let axlora = link
                .axlora_probe
                .map(|enabled| format!(", axlora_probe = {enabled}"))
                .unwrap_or_default();
            format!(
                "{{ protocol = {}, ports = [{ports}], transport = {}, serial_port = {}, baud = {}, tcp_host = {}, tcp_port = {}, alias = {}{axlora} }}",
                toml_string(&link.protocol),
                toml_string(&link.transport),
                toml_string(&link.serial_port),
                link.baud,
                toml_string(&link.tcp_host),
                link.tcp_port,
                toml_string(&normalize_link_alias(&link.alias)),
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!("[{body}]")
}

fn toml_string(s: &str) -> String {
    // Basic TOML basic-string escaping.
    let escaped = s
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t");
    format!("\"{escaped}\"")
}

fn toml_string_list(items: &[String]) -> String {
    let body = items
        .iter()
        .map(|s| toml_string(s))
        .collect::<Vec<_>>()
        .join(", ");
    format!("[{body}]")
}

/// Replace or insert `key = value` at file top-level (or under first match of key).
fn upsert_toml_key(
    path: &Path,
    _section: Option<&str>,
    key: &str,
    value: &str,
) -> Result<(), String> {
    let text = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let replacement = format!("{key} = {value}");
    let key_lc = key.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len() + 32);
    let mut replaced = false;
    let ends_nl = text.ends_with('\n');
    for line in text.lines() {
        let trimmed = line.trim_start();
        let is_key = {
            let head = trimmed.split('=').next().unwrap_or("").trim();
            !replaced && head.eq_ignore_ascii_case(&key_lc)
        };
        if is_key {
            let indent_len = line.len() - trimmed.len();
            out.push_str(&line[..indent_len]);
            out.push_str(&replacement);
            let comment = trailing_hash_comment(line);
            if !comment.is_empty() {
                out.push(' ');
                out.push_str(comment);
            }
            out.push('\n');
            replaced = true;
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    if !replaced {
        return Err(format!("no {key} = line found in {}", path.display()));
    }
    if !ends_nl && out.ends_with('\n') {
        out.pop();
    }
    fs::write(path, out).map_err(|e| format!("write {}: {e}", path.display()))
}

/// Replace an existing `[name]` section body, or append the section.
///
/// Nested settings that were filled in as `chrome.qrg_mhz` under `[session]`
/// are removed in the same write. Leaving both forms makes the next load
/// reject the file, so the saved call and QRG never come back.
fn upsert_toml_section(path: &Path, name: &str, body: &str) -> Result<(), String> {
    let text = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let text = if let Some((parent, child)) = name.rsplit_once('.') {
        remove_dotted_child_keys(&text, parent, child)
    } else {
        text
    };
    let header = format!("[{name}]");
    let header_lc = header.to_ascii_lowercase();
    let ends_nl = text.ends_with('\n');
    let lines: Vec<&str> = text.lines().collect();

    let mut start = None;
    for (i, line) in lines.iter().enumerate() {
        if line.trim().eq_ignore_ascii_case(&header_lc) {
            start = Some(i);
            break;
        }
    }

    let mut out = String::with_capacity(text.len() + body.len() + 32);
    if let Some(s) = start {
        for line in &lines[..s] {
            out.push_str(line);
            out.push('\n');
        }
        out.push_str(&header);
        out.push('\n');
        out.push_str(body);
        if !body.ends_with('\n') {
            out.push('\n');
        }
        let mut i = s + 1;
        while i < lines.len() {
            let t = lines[i].trim();
            if t.starts_with('[') && t.ends_with(']') {
                break;
            }
            i += 1;
        }
        for line in &lines[i..] {
            out.push_str(line);
            out.push('\n');
        }
    } else {
        out.push_str(&text);
        if !text.is_empty() && !text.ends_with('\n') {
            out.push('\n');
        }
        out.push('\n');
        out.push_str(&header);
        out.push('\n');
        out.push_str(body);
        if !body.ends_with('\n') {
            out.push('\n');
        }
    }
    if !ends_nl && out.ends_with('\n') && start.is_some() {
        // keep trailing newline if original had one; section append always ends with \n
    }
    fs::write(path, out).map_err(|e| format!("write {}: {e}", path.display()))
}

/// Uppercase callsign with optional `-SSID` (1–15).
pub fn normalize_mycall(raw: &str) -> Result<String, String> {
    let t = raw.trim().to_ascii_uppercase();
    if t.is_empty() {
        return Err("mycall is empty".into());
    }
    let (base, ssid) = match t.split_once('-') {
        Some((b, s)) => (b, Some(s)),
        None => (t.as_str(), None),
    };
    if base.is_empty() || base.len() > 6 || !base.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(format!("invalid call '{t}'"));
    }
    if let Some(s) = ssid {
        let n: u8 = s.parse().map_err(|_| format!("invalid SSID in '{t}'"))?;
        if n > 15 {
            return Err(format!("SSID out of range in '{t}'"));
        }
        Ok(format!("{base}-{n}"))
    } else {
        Ok(base.to_string())
    }
}

// ---------------------------------------------------------------------------
// Sections
// ---------------------------------------------------------------------------

/// Station identity — legacy `MYCALL`, `ZONE`, `TIME`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct StationConfig {
    /// Monitor call first, then optional per-channel overrides.
    pub mycall: Vec<String>,
    pub zone: String,
    pub time_offset_minutes: i32,
    /// Own QTH as a 6- or 8-character Maidenhead locator (`JO32KX` / `JO32MW49`).
    /// Empty = unset.
    #[serde(default)]
    pub locator: String,
}

impl Default for StationConfig {
    fn default() -> Self {
        Self {
            mycall: vec!["N0CALL".into()],
            zone: "UTC".into(),
            time_offset_minutes: 0,
            locator: String::new(),
        }
    }
}

/// Serial / USB-TNC attachment — legacy `SER*`, `FASTPOLL`, `MULTIPORT`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SerialConfig {
    /// Modern device path (`COM3`, `/dev/ttyUSB0`, …).
    pub port: String,
    /// USB product seen on `port` last time. Empty if the OS gave none.
    /// A later start reuses `port` only while this still matches.
    pub port_detail: String,
    /// Legacy `SERBAUD`.
    pub baud: u32,
    /// Legacy `SERNR` (COM index); informational when `port` is explicit.
    pub com_number: u32,
    /// Legacy `SERPORT` IO base (e.g. `0x3F8`); unused for USB-serial.
    pub io_port: Option<u32>,
    /// Legacy `SERIRQ`; unused for USB-serial.
    pub irq: Option<u32>,
    pub fast_poll: String,
    pub multiport: String,
}

impl Default for SerialConfig {
    fn default() -> Self {
        Self {
            port: "COM3".into(),
            port_detail: String::new(),
            baud: 9600,
            com_number: 3,
            io_port: None,
            irq: None,
            fast_poll: "auto".into(),
            multiport: "auto".into(),
        }
    }
}

impl SerialConfig {
    /// Hostmode poll sleep from legacy `FASTPOLL` (`on` / `off` / `auto`).
    pub fn poll_interval_ms(&self) -> u64 {
        match self.fast_poll.to_ascii_lowercase().as_str() {
            "on" | "1" | "true" | "yes" => 25,
            "off" | "0" | "false" | "no" => 150,
            _ => 50, // auto
        }
    }
}

/// Session / UI behaviour — channels, spy, remote, bells, …
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionConfig {
    /// Per-modem max connections (`CHANNELS`), `1..=10`. Not the GUI slot count.
    pub channels: u32,
    /// `MAXSPY`. How many spy windows the session bar shows. GP DOS allows 1..=8.
    pub max_spy: u32,
    /// `CONNECTBELL`. Times `CONNECT.WAV` plays on connect. `0` is off and
    /// also skips `DISCONECT.WAV`. `2`..=`4` play again as soon as the last ends.
    pub connect_bell: u32,
    /// `RXCLICK`. Times `NEWLINE.WAV` plays for a channel line. `0` is off.
    /// `2` is the Graphic Packet default: twice, one second apart.
    pub rx_click: u32,
    pub screensave_minutes: u32,
    pub popup_time_seconds: u32,
    pub popup_enable_keyboard: bool,
    pub insert_mon_line: bool,
    /// Repeat UI frames between the selected radio routes.
    #[serde(default)]
    pub digipeater: bool,
    /// False until routes are customized; existing setups keep their default routes.
    pub digipeat_routes_configured: bool,
    /// Enabled bidirectional pairs of logical ports.
    pub digipeat_routes: Vec<[u8; 2]>,
    pub questions: bool,
    pub backup: bool,
    /// DOS `Zoom`. `1` is off (JetBrains Mono Regular). `2` is on (Bold).
    pub zoom: u32,
    /// Monospace size for Monitor, channel, BBS-Menu, and Subscription. Default 14.
    #[serde(default = "default_pad_font_size")]
    pub pad_font_size: u32,
    pub prompt: String,
    pub noname: String,
    /// ISO 639-1 UI / remote-help language (`en`, `de`, …). Legacy
    /// `remote_language` / DOS tokens are migrated on load.
    #[serde(default = "default_language", alias = "remote_language")]
    pub language: String,
    /// Icon library file name. Empty or `ICONS.GP` is `data/ICONS.GP`.
    /// Any other name is a file in `data/ICONS`.
    #[serde(default)]
    pub icon_file: String,
    /// `LOG=ON` — append a line to `<base call>.GPL` when a QSO ends.
    pub log: bool,
    /// `UTC=` minutes added to the PC clock for the journal.
    pub utc_offset_min: i32,
    /// `QRG=` text, at most 7 characters (`430.625` or `70cm`).
    pub qrg_text: String,
    /// Compose line length from the setup menu.
    pub input_columns: u32,
    /// Editor "Word wrapping" value. The editor does not hard-wrap yet.
    pub editor_wrap: u32,
    /// Copy the previous file to `name.BAK` before an editor save.
    pub editor_bak: bool,
    /// BBS-Menu reference channel.
    pub bbs_channel: u32,
    /// Legacy Box-List reference channel. Kept so old Config.toml still loads.
    pub list_channel: u32,
    /// Legacy Box-List file drawer. Kept so old Config.toml still loads.
    pub file_drawer: String,
    /// Older room list. `[subscriptions].rooms` is the live copy.
    #[serde(default)]
    pub subscriptions: Vec<String>,
    pub security: bool,
    pub remote: Vec<String>,
    pub no_remote: Vec<String>,
    pub auto_spy: Vec<String>,
    pub no_auto_spy: Vec<String>,
    pub auto_spy_minimum_save: u32,
    /// MHeard Auto Clean. Stations last heard more than this many days ago
    /// are removed about once an hour. `0` disables. Maximum 365.
    #[serde(default)]
    pub mheard_clean_days: u32,
    /// Channel and monitor: apply ESC `[0m` / `[1m` / `[30m`–`[37m` in a payload.
    /// Background codes are always removed. `false` strips every colour sequence.
    #[serde(default = "default_allow_color_ansi")]
    pub allow_color_ansi: bool,
    /// Session-bar button state (QRG, Echo, ScrLock, …).
    pub chrome: SessionChromeConfig,
    /// Spy window callsigns (`1..=10`); empty string = slot inactive.
    #[serde(default = "default_spy_calls")]
    pub spy_calls: Vec<String>,
}

fn default_spy_calls() -> Vec<String> {
    vec![String::new(); 10]
}

fn default_language() -> String {
    "en".into()
}

fn default_pad_font_size() -> u32 {
    14
}

/// Monitor, channel, BBS-Menu, and Subscription size. `0` is the default.
pub fn clamp_pad_font(size: u32) -> u32 {
    let size = if size == 0 {
        default_pad_font_size()
    } else {
        size
    };
    size.clamp(10, 28)
}

fn default_allow_color_ansi() -> bool {
    true
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            channels: 10,
            max_spy: 1,
            connect_bell: 1,
            rx_click: 2,
            screensave_minutes: 0,
            popup_time_seconds: 3,
            popup_enable_keyboard: false,
            insert_mon_line: false,
            digipeater: false,
            digipeat_routes_configured: false,
            digipeat_routes: Vec::new(),
            questions: false,
            backup: true,
            zoom: 1,
            pad_font_size: default_pad_font_size(),
            prompt: "%c to %y>".into(),
            noname: "%c".into(),
            language: default_language(),
            icon_file: String::new(),
            log: false,
            utc_offset_min: 0,
            qrg_text: String::new(),
            input_columns: 80,
            editor_wrap: 255,
            editor_bak: false,
            bbs_channel: 1,
            list_channel: 1,
            file_drawer: String::new(),
            subscriptions: Vec::new(),
            security: false,
            remote: Vec::new(),
            no_remote: Vec::new(),
            auto_spy: Vec::new(),
            no_auto_spy: Vec::new(),
            auto_spy_minimum_save: 512,
            mheard_clean_days: 0,
            allow_color_ansi: default_allow_color_ansi(),
            chrome: SessionChromeConfig::default(),
            spy_calls: default_spy_calls(),
        }
    }
}

/// Session-strip toggles persisted under `[session.chrome]`.
///
/// Umlaut / softscroll / echo / bell / 7+ / remote are compact `u32` bit
/// masks (see [`crate::ui::channel_bits`]). Legacy bool values still load.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionChromeConfig {
    pub qrg_mhz: f64,
    /// Connect-text path (`CT:` on the Monitor). Channels with an empty
    /// entry use this file.
    pub ctext: String,
    /// Connect text per channel. Index is the channel number. Empty uses `ctext`.
    #[serde(default)]
    pub channel_ctext: Vec<String>,
    /// Per-slot umlaut / CP437. Legacy key `extended_ascii` (bool) still loads.
    #[serde(
        default = "default_zero_bits",
        alias = "extended_ascii",
        deserialize_with = "de_umlaut",
        serialize_with = "ser_u32"
    )]
    pub umlaut: u32,
    /// Per-slot softscroll. Legacy key `smooth_scroll` (bool) still loads.
    #[serde(
        default = "default_zero_bits",
        alias = "smooth_scroll",
        deserialize_with = "de_softscroll",
        serialize_with = "ser_u32"
    )]
    pub softscroll: u32,
    /// Per-slot echo bit mask. Legacy bool still loads.
    #[serde(
        default = "default_echo_bits",
        deserialize_with = "de_echo",
        serialize_with = "ser_u32"
    )]
    pub echo: u32,
    /// Legacy per-channel echo overrides (`1`/`0`/`-1`). Applied once on load.
    #[serde(default)]
    #[serde(skip_serializing)]
    pub channel_echo: Vec<i8>,
    /// Per-channel ♪ bit mask. Legacy bool still loads.
    #[serde(
        default = "default_bell_bits",
        deserialize_with = "de_bell",
        serialize_with = "ser_u32"
    )]
    pub bell: u32,
    #[serde(
        default = "default_zero_bits",
        deserialize_with = "de_seven_plus",
        serialize_with = "ser_u32"
    )]
    pub seven_plus: u32,
    /// Per-channel Remote bit mask (not the callsign allow-list).
    #[serde(
        default = "default_zero_bits",
        deserialize_with = "de_remote",
        serialize_with = "ser_u32"
    )]
    pub remote: u32,
    pub scr_lock: bool,
    /// Clock ♫ hourly chime (ALT-G). Missing in an older file stays on.
    #[serde(default = "default_hour_gong")]
    pub hour_gong: bool,
}

fn default_hour_gong() -> bool {
    true
}

fn ser_u32<S: serde::Serializer>(v: &u32, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_u32(*v)
}

fn default_zero_bits() -> u32 {
    0
}

fn default_echo_bits() -> u32 {
    MASK_ECHO
}

fn default_bell_bits() -> u32 {
    MASK_BELL
}

impl Default for SessionChromeConfig {
    fn default() -> Self {
        Self {
            qrg_mhz: 27.235,
            ctext: String::new(),
            channel_ctext: Vec::new(),
            umlaut: 0,
            softscroll: 0,
            echo: default_echo_bits(),
            channel_echo: Vec::new(),
            bell: default_bell_bits(),
            seven_plus: 0,
            remote: 0,
            scr_lock: true,
            hour_gong: true,
        }
    }
}

/// Subscription window settings (`[subscriptions]`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SubscriptionConfig {
    /// Lines kept in each room pad.
    pub buffer: u32,
    /// Times our chat goes out. The first send counts. `1` is once.
    pub repeats: u32,
    /// Minutes between those sends. At most 15.
    pub interval_minutes: u32,
    /// UI destinations the window listens to (`CQ`, `APZ001`, …).
    pub rooms: Vec<String>,
    /// Hops requested on our Subscription sends, as `WIDEn-n`. Default `2` is `WIDE2-2`.
    /// `0` sends with no WIDE path and does not relay WIDE frames. A value above
    /// `0` relays any `WIDEn-x` that still has hops left, counting `x` down.
    /// At most `8`.
    pub max_hops: u32,
}

impl Default for SubscriptionConfig {
    fn default() -> Self {
        Self {
            buffer: 512,
            repeats: 3,
            interval_minutes: 10,
            rooms: vec!["GLOBAL".into(), "GPNG".into()],
            max_hops: 2,
        }
    }
}

impl SubscriptionConfig {
    pub fn clamp(&mut self) {
        self.buffer = nearest_buffer_step(self.buffer);
        self.repeats = self.repeats.clamp(1, 9);
        self.interval_minutes = self.interval_minutes.clamp(1, 15);
        self.max_hops = self.max_hops.min(8);
        let mut rooms = Vec::new();
        for raw in &self.rooms {
            let Some(dest) = crate::ui::subscribe::normalize_dest(raw) else {
                continue;
            };
            if rooms
                .iter()
                .any(|have: &String| crate::ui::subscribe::dest_matches(have, &dest))
            {
                continue;
            }
            rooms.push(dest);
            if rooms.len() >= crate::ui::subscribe::MAX_ROOMS {
                break;
            }
        }
        self.rooms = rooms;
    }

    /// How long a `{from, dest, payload}` stays known, so a later repeat is ignored.
    pub fn seen_secs(&self) -> u64 {
        u64::from(self.interval_minutes.max(1)) * u64::from(self.repeats.max(1)) * 60
    }
}

/// Scroll-back sizes in lines (classic GP: ~80 columns).
///
/// The menu offers [`BUFFER_STEPS`] for the sizes the windows actually keep.
/// `edit_buffer` and `input_buffer` are still stored. Nothing reads them.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BufferConfig {
    /// `[monitor lines, channel lines]`. Every channel uses the second value.
    pub text_buffer: Vec<u32>,
    pub edit_buffer: u32,
    pub check_buffer: u32,
    pub list_buffer: u32,
    pub spy_buffer: u32,
    /// Most stations kept on the MHeard list. Not a line buffer.
    pub mh_buffer: u32,
    pub input_buffer: u32,
    /// Max bytes of operator text in one TX packet (classic GP: 128).
    #[serde(default = "default_packet_payload")]
    pub packet_payload: u32,
}

/// Classic GP info-field size.
fn default_packet_payload() -> u32 {
    128
}

/// Line counts and the MHeard station cap. Packet payload is not one of these.
pub const BUFFER_STEPS: [u32; 6] = [128, 256, 512, 1024, 2048, 4096];

/// Closest step. A tie keeps the larger step.
pub fn nearest_buffer_step(value: u32) -> u32 {
    BUFFER_STEPS
        .into_iter()
        .min_by(|a, b| a.abs_diff(value).cmp(&b.abs_diff(value)).then(b.cmp(a)))
        .unwrap_or(128)
}

/// One step up or down. The ends stay put.
pub fn step_buffer(value: u32, step: i32) -> u32 {
    let current = nearest_buffer_step(value);
    let idx = BUFFER_STEPS
        .iter()
        .position(|item| *item == current)
        .unwrap_or(0) as i32;
    let next = (idx + step.signum()).clamp(0, BUFFER_STEPS.len() as i32 - 1);
    BUFFER_STEPS[next as usize]
}

impl BufferConfig {
    /// Monitor scrollback, then one size shared by every channel.
    /// BBS, Box, and Spy use the same steps. MHeard keeps a station count:
    /// a value that is not already a step becomes 128.
    pub fn snap_steps(&mut self) {
        let monitor = nearest_buffer_step(self.text_buffer.first().copied().unwrap_or(512));
        let channel = nearest_buffer_step(self.text_buffer.get(1).copied().unwrap_or(256));
        self.text_buffer = vec![monitor, channel];
        self.check_buffer = nearest_buffer_step(self.check_buffer);
        self.list_buffer = nearest_buffer_step(self.list_buffer);
        self.spy_buffer = nearest_buffer_step(self.spy_buffer);
        if !BUFFER_STEPS.contains(&self.mh_buffer) {
            self.mh_buffer = 128;
        }
    }

    pub fn monitor_lines(&self) -> u32 {
        self.text_buffer.first().copied().unwrap_or(512)
    }

    pub fn channel_lines(&self) -> u32 {
        self.text_buffer.get(1).copied().unwrap_or(256)
    }
}

impl Default for BufferConfig {
    fn default() -> Self {
        Self {
            text_buffer: vec![600, 300],
            edit_buffer: 1000,
            check_buffer: 200,
            list_buffer: 200,
            spy_buffer: 100,
            mh_buffer: 50,
            input_buffer: 200,
            packet_payload: 128,
        }
    }
}

#[cfg(test)]
mod buffer_step_tests {
    use super::BufferConfig;

    #[test]
    fn current_sizes_land_on_a_step_and_mheard_starts_at_128() {
        let mut buffers = BufferConfig {
            text_buffer: vec![1200, 600, 50],
            edit_buffer: 1000,
            check_buffer: 200,
            list_buffer: 200,
            spy_buffer: 300,
            mh_buffer: 50,
            input_buffer: 200,
            packet_payload: 144,
        };
        buffers.snap_steps();
        assert_eq!(buffers.text_buffer, vec![1024, 512]);
        assert_eq!(buffers.check_buffer, 256);
        assert_eq!(buffers.list_buffer, 256);
        assert_eq!(buffers.spy_buffer, 256);
        assert_eq!(buffers.mh_buffer, 128);
        assert_eq!(buffers.edit_buffer, 1000);
        assert_eq!(buffers.input_buffer, 200);
        assert_eq!(buffers.packet_payload, 144);
        assert_eq!(super::step_buffer(128, -1), 128);
        assert_eq!(super::step_buffer(128, 1), 256);
        assert_eq!(super::step_buffer(4096, 1), 4096);
    }

    #[test]
    fn subscription_defaults_and_legacy_rooms_survive_reload() {
        let cfg = super::Config::default();
        assert_eq!(cfg.subscriptions.buffer, 512);
        assert_eq!(cfg.subscriptions.repeats, 3);
        assert_eq!(cfg.subscriptions.interval_minutes, 10);
        let mut wide_interval = cfg.subscriptions.clone();
        wide_interval.interval_minutes = 40;
        wide_interval.clamp();
        assert_eq!(wide_interval.interval_minutes, 15);
        assert_eq!(cfg.subscriptions.max_hops, 2);
        assert_eq!(cfg.subscriptions.rooms, vec!["GLOBAL", "GPNG"]);

        let path =
            std::env::temp_dir().join(format!("gpng-sub-config-{}.toml", std::process::id()));
        std::fs::write(&path, "[session]\nsubscriptions = [\"cq\", \"NEWS\"]\n").unwrap();
        let mut loaded = super::Config::from_toml_file(&path).unwrap();
        loaded.normalize_subscriptions();
        assert_eq!(loaded.subscriptions.rooms, vec!["CQ", "NEWS"]);
        loaded.subscriptions.rooms = vec!["BEACON".into()];
        loaded.subscriptions.repeats = 2;
        loaded.persist_setup(&path).unwrap();
        let restored = super::Config::from_toml_file(&path).unwrap();
        assert_eq!(restored.subscriptions.rooms, vec!["BEACON"]);
        assert_eq!(restored.subscriptions.repeats, 2);
        assert_eq!(restored.subscriptions.buffer, 512);

        std::fs::write(&path, "[subscriptions]\nrooms = []\n").unwrap();
        let empty = super::Config::from_toml_file(&path).unwrap();
        assert_eq!(empty.subscriptions.rooms, vec!["GLOBAL", "GPNG"]);
        std::fs::remove_file(path).unwrap();
    }
}

#[cfg(test)]
mod modem_name_tests {
    use super::{display_modem_name, TncLink};

    #[test]
    fn custom_alias_wins_over_com_and_tcp() {
        assert_eq!(display_modem_name("CB24", "COM6", false), "CB24");
        assert_eq!(display_modem_name("Lora", "COM8", true), "Lora");
    }

    #[test]
    fn fm_or_empty_falls_back_to_physical() {
        assert_eq!(display_modem_name("fm", "COM6", false), "COM6");
        assert_eq!(display_modem_name("", "COM7", false), "COM7");
        assert_eq!(display_modem_name("fm", "", true), "TCP");
        assert_eq!(display_modem_name("", "", false), "COM");
    }

    #[test]
    fn link_display_name_matches_helper() {
        let mut link = TncLink::default();
        link.serial_port = "COM6".into();
        link.alias = "70CM".into();
        assert_eq!(link.display_name(), "70CM");
        link.alias = "fm".into();
        assert_eq!(link.display_name(), "COM6");
    }

    #[test]
    fn axlora_probe_defaults_off_and_survives_radio_save() {
        let path =
            std::env::temp_dir().join(format!("gpng-axlora-radio-{}.toml", std::process::id()));
        std::fs::write(&path, "[tnc]\nprotocol = \"kiss\"\n").unwrap();
        let old = super::Config::from_toml_file(&path).unwrap();
        assert!(!old.tnc.kiss_axlora_probe);
        assert_eq!(old.tnc.kiss_axlora_port, 0);
        assert_eq!(old.tnc.axlora_control_ports(), Vec::<u8>::new());
        let mut cfg = old;
        cfg.tnc.kiss_axlora_probe = true;
        assert_eq!(cfg.tnc.axlora_control_ports(), vec![0]);
        cfg.persist_radio(&path).unwrap();
        let saved = super::Config::from_toml_file(&path).unwrap();
        assert!(saved.tnc.kiss_axlora_probe);
        assert_eq!(saved.tnc.axlora_control_ports(), vec![0]);

        cfg.tnc.protocol = "tfpcx".into();
        cfg.tnc.kiss_axlora_port = 0;
        cfg.tnc.links = vec![
            super::TncLink {
                protocol: "kiss".into(),
                ports: vec![2],
                ..super::TncLink::default()
            },
            super::TncLink {
                protocol: "kiss".into(),
                ports: vec![0, 1],
                ..super::TncLink::default()
            },
        ];
        assert_eq!(cfg.tnc.axlora_control_ports(), vec![0]);
        cfg.tnc.kiss_axlora_port = 1;
        assert!(cfg.tnc.axlora_control_ports().is_empty());
        cfg.tnc.kiss_axlora_port = 2;
        assert_eq!(cfg.tnc.axlora_control_ports(), vec![2]);
        cfg.persist_radio(&path).unwrap();
        let saved = super::Config::from_toml_file(&path).unwrap();
        assert_eq!(saved.tnc.kiss_axlora_port, 2);
        cfg.tnc.links[0].axlora_probe = Some(true);
        cfg.tnc.links[1].axlora_probe = Some(true);
        assert_eq!(cfg.tnc.axlora_control_ports(), vec![2, 0]);
        cfg.persist_radio(&path).unwrap();
        let saved = super::Config::from_toml_file(&path).unwrap();
        assert_eq!(saved.tnc.axlora_control_ports(), vec![2, 0]);
        cfg.tnc.links[0].axlora_probe = Some(false);
        assert_eq!(cfg.tnc.axlora_control_ports(), vec![0]);
        cfg.tnc.links[1].protocol = "wa8ded".into();
        assert!(cfg.tnc.axlora_control_ports().is_empty());
        std::fs::remove_file(path).unwrap();
    }
}

/// Filesystem layout — legacy `*DIR` keys.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PathConfig {
    pub user_dir: PathBuf,
    pub external_dir: PathBuf,
    pub save_dir: PathBuf,
    pub log_dir: PathBuf,
    pub spy_dir: PathBuf,
}

impl Default for PathConfig {
    fn default() -> Self {
        let data = PathBuf::from("data");
        Self {
            user_dir: data.join("USER"),
            external_dir: data.join("EXTERNAL"),
            save_dir: data.join("SAVE"),
            log_dir: data.join("LOG"),
            spy_dir: data.join("SPY"),
        }
    }
}

/// Hostmode dialect and startup/shutdown command lists.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TncConfig {
    /// Suppress duplicate incoming SABMs across radio and iNet paths (ms); 0 disables.
    pub sabm_dedup_ms: u64,
    /// Legacy `TNCINI` rows (including the GP pseudo-command `DateTime`).
    pub init: Vec<String>,
    /// Legacy `TNCDEI` rows.
    pub deinit: Vec<String>,
    /// Legacy `TNCDOS` rows (applied around an external shell).
    pub dos_shell: Vec<String>,
    /// `"wa8ded"` / `"jhost"` (TNC2 TheFirmware), `"tfpcx"`, `"kiss"`, or `"baycom"` (hardware unavailable).
    pub protocol: String,
    /// KISSINIT-style file (default `KISS.INI`). `[params]` holds PACLEN and
    /// the TXDELAY / PERSIST / SLOTTIME values a modem sends when Defaults is ON.
    /// Open and close command scripts are per modem (`kiss_ini_modem_N`).
    pub kiss_ini: String,
    /// Section used when a modem has no saved open script yet.
    pub kiss_section: String,
    /// Delay after each character when sending KISS.INI (ms). Classic default 30.
    pub kiss_char_delay_ms: u64,
    /// Delay after each CR line (ms). Classic default 300.
    pub kiss_line_delay_ms: u64,
    /// Settle delay after the section (ms). Classic `-D` exit time; Kenwood often 5000.
    pub kiss_exit_delay_ms: u64,
    /// Pulse DTR low/high before the KISS exit. Many TNCs and USB-serial cables reset on it.
    /// A modem uses this until its own `kiss_dtr_pulse_modem_N` is saved.
    pub kiss_dtr_pulse: bool,
    /// Open commands for modem 0 (the single KISS radio, or TFPCX modem 1).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub kiss_ini_modem_0: String,
    /// Open commands for TFPCX modem 2.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub kiss_ini_modem_1: String,
    /// Open commands for TFPCX modem 3.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub kiss_ini_modem_2: String,
    /// Close commands for modem 0.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub kiss_close_modem_0: String,
    /// Close commands for TFPCX modem 2.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub kiss_close_modem_1: String,
    /// Close commands for TFPCX modem 3.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub kiss_close_modem_2: String,
    /// DTR pulse for modem 0. Absent keeps [`Self::kiss_dtr_pulse`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kiss_dtr_pulse_modem_0: Option<bool>,
    /// DTR pulse for TFPCX modem 2. Absent keeps [`Self::kiss_dtr_pulse`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kiss_dtr_pulse_modem_1: Option<bool>,
    /// DTR pulse for TFPCX modem 3. Absent keeps [`Self::kiss_dtr_pulse`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kiss_dtr_pulse_modem_2: Option<bool>,
    /// Send `[params]` timing after KISS for modem 0. Absent means ON, unless the script is AXLoRa.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kiss_defaults_modem_0: Option<bool>,
    /// Send `[params]` timing after KISS for TFPCX modem 2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kiss_defaults_modem_1: Option<bool>,
    /// Send `[params]` timing after KISS for TFPCX modem 3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kiss_defaults_modem_2: Option<bool>,
    /// Open script the driver that is about to run should send. Not stored.
    #[serde(skip)]
    pub kiss_open_script: String,
    /// Close script the driver that is about to run should send. Not stored.
    #[serde(skip)]
    pub kiss_close_script: String,
    /// Whether the driver that is about to run should send `[params]` timing. Not stored.
    #[serde(skip)]
    pub kiss_send_defaults: bool,
    /// WA8DED open/close INI (`[open]` / `[status]` / `[close]`). Empty → use `init`/`deinit` vectors.
    pub wa8ded_ini: String,
    /// Pause after each WA8DED.INI hostmode command while waiting for a reply (ms).
    pub wa8ded_line_delay_ms: u64,
    /// Monitor flags sent at connect (`M IUSC` / `%M` in INI). Classic default IUSC.
    pub monitor_mode: String,
    /// Section used when a modem has no saved close script yet (default `close`).
    pub kiss_close_section: String,
    /// KISS wire: `"serial"` (Kenwood COM) or `"tcp"` (Soundmodem / Direwolf).
    pub kiss_transport: String,
    /// Opt in to AXLoRaTNC discovery. Off unless the operator enables it.
    pub kiss_axlora_probe: bool,
    /// TFPCX logical radio flagged as AXLoRaTNC. Commands go only to that port.
    pub kiss_axlora_port: u8,
    /// TCP KISS host (only when `kiss_transport = "tcp"`).
    pub kiss_tcp_host: String,
    /// TCP KISS port — UZ7HO Soundmodem often `8100`, Direwolf `8001`.
    pub kiss_tcp_port: u16,
    /// KISS radio port for monitor/unproto and modem parameters (0..15).
    pub kiss_port: u8,
    /// KISS radio port per terminal channel, starting at channel 1.
    /// Missing entries use `kiss_port`. Hostmode adapters currently require port 0.
    pub channel_ports: Vec<u8>,
    /// Filled at load from `[station].mycall` for the timing banner (not in TOML).
    #[serde(skip)]
    pub runtime_mycall: String,
    /// Station calls TFPCX must not write into the known-host file (not in TOML).
    #[serde(skip)]
    pub runtime_own_calls: Vec<String>,
    /// Log folder for files this station keeps (`MHEARD.json`, `TFPCX.HOSTS`).
    /// Not stored. Empty uses `data/LOG`.
    #[serde(skip)]
    pub runtime_log_dir: PathBuf,
    /// Per-modem max connections from `[session].channels` (`1..=10`). Not in TOML.
    #[serde(skip)]
    pub runtime_modem_max: u8,
    /// Alias for this driver instance (TFPCX child). Empty means resolve from
    /// [`Self::links`] or fall back to the COM / TCP name.
    #[serde(skip)]
    pub runtime_alias: String,
    /// Modem slot whose KISS script and Defaults switch this driver is running.
    /// Not stored. Standalone KISS is 0.
    #[serde(skip)]
    pub runtime_kiss_modem: usize,
    /// TFPCX hardware links. Empty unless protocol is `tfpcx`. At most three are used.
    pub links: Vec<TncLink>,
}

/// One modem behind the TFPCX switch.
///
/// `protocol` is `off`, `kiss`, or `wa8ded`. A WA8DED link owns one serial port.
/// A KISS link owns the logical ports in `ports` (hardware order is 0, 1, …).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct TncLink {
    pub protocol: String,
    pub ports: Vec<u8>,
    /// KISS only: `serial` or `tcp`.
    pub transport: String,
    pub serial_port: String,
    pub baud: u32,
    pub tcp_host: String,
    pub tcp_port: u16,
    /// Name shown on the monitor and in `//MHeard`. `fm` keeps `fm` / `fm1`.
    /// At most four letters or digits (`Lora`, `70cm`, `cb27`).
    pub alias: String,
    /// Opt in per KISS modem; absent retains the legacy global selection.
    pub axlora_probe: Option<bool>,
}

impl Default for TncConfig {
    fn default() -> Self {
        Self {
            sabm_dedup_ms: 2000,
            init: vec!["DateTime".into(), "@V0".into(), "K 2".into(), "M %M".into()],
            deinit: vec!["MN".into(), "U1Away!".into(), "K2".into(), "JHOST0".into()],
            dos_shell: vec!["MN".into()],
            protocol: "wa8ded".into(),
            kiss_ini: "data/KISS.INI".into(),
            kiss_section: "TM-D710".into(),
            kiss_char_delay_ms: 30,
            kiss_line_delay_ms: 300,
            kiss_exit_delay_ms: 5000,
            kiss_dtr_pulse: false,
            kiss_ini_modem_0: String::new(),
            kiss_ini_modem_1: String::new(),
            kiss_ini_modem_2: String::new(),
            kiss_close_modem_0: String::new(),
            kiss_close_modem_1: String::new(),
            kiss_close_modem_2: String::new(),
            kiss_dtr_pulse_modem_0: None,
            kiss_dtr_pulse_modem_1: None,
            kiss_dtr_pulse_modem_2: None,
            kiss_defaults_modem_0: None,
            kiss_defaults_modem_1: None,
            kiss_defaults_modem_2: None,
            kiss_open_script: String::new(),
            kiss_close_script: String::new(),
            kiss_send_defaults: true,
            wa8ded_ini: "data/WA8DED.INI".into(),
            wa8ded_line_delay_ms: 300,
            monitor_mode: "IUSC".into(),
            kiss_close_section: "close".into(),
            kiss_transport: "serial".into(),
            kiss_axlora_probe: false,
            kiss_axlora_port: 0,
            kiss_tcp_host: "127.0.0.1".into(),
            kiss_tcp_port: 8100,
            kiss_port: 0,
            channel_ports: Vec::new(),
            runtime_mycall: String::new(),
            runtime_own_calls: Vec::new(),
            runtime_log_dir: PathBuf::new(),
            runtime_modem_max: 10,
            runtime_alias: String::new(),
            runtime_kiss_modem: 0,
            links: Vec::new(),
        }
    }
}

impl TncConfig {
    /// Max simultaneous connects on one modem (`1..=10`).
    pub fn modem_max(&self) -> u8 {
        self.runtime_modem_max.clamp(1, 10)
    }
}

impl Default for TncLink {
    fn default() -> Self {
        Self {
            protocol: "off".into(),
            ports: Vec::new(),
            transport: "serial".into(),
            serial_port: String::new(),
            baud: 9600,
            tcp_host: "127.0.0.1".into(),
            tcp_port: 8100,
            alias: "fm".into(),
            axlora_probe: None,
        }
    }
}

/// Letters and digits only, at most four. An empty name is the default `fm`.
pub fn normalize_link_alias(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(4)
        .collect();
    if cleaned.is_empty() {
        "fm".into()
    } else {
        cleaned
    }
}

/// `fm` in any case still prints the port number. Any other name replaces it.
pub fn link_alias_is_default(alias: &str) -> bool {
    let alias = alias.trim();
    alias.is_empty() || alias.eq_ignore_ascii_case("fm")
}

/// Status-bar and message name for one modem.
///
/// A custom alias (`CB24`, `70CM`, …) wins. When the alias is empty or `fm`,
/// the physical link is shown: `TCP` or the COM port string (`COM6`).
pub fn display_modem_name(alias: &str, serial_port: &str, tcp: bool) -> String {
    let alias = normalize_link_alias(alias);
    if !link_alias_is_default(&alias) {
        return alias;
    }
    if tcp {
        return "TCP".into();
    }
    let port = serial_port.trim();
    if port.is_empty() {
        "COM".into()
    } else {
        port.to_string()
    }
}

/// Resolve the on-screen modem name from live serial settings and TNC config.
///
/// Prefers [`TncConfig::runtime_alias`], then a matching TFPCX link row, then
/// the physical COM / TCP name. Call this from drivers and UI instead of
/// formatting `COM…` locally.
pub fn display_modem_name_for(serial: &SerialConfig, tnc: &TncConfig) -> String {
    if !link_alias_is_default(&tnc.runtime_alias) {
        return normalize_link_alias(&tnc.runtime_alias);
    }
    if let Some(link) = tnc
        .links
        .iter()
        .find(|link| link.is_enabled() && link_matches_modem(link, serial, tnc))
    {
        return link.display_name();
    }
    display_modem_name("", &serial.port, tnc.kiss_use_tcp())
}

fn link_matches_modem(link: &TncLink, serial: &SerialConfig, tnc: &TncConfig) -> bool {
    if link.uses_tcp() {
        tnc.kiss_use_tcp()
            && link
                .tcp_host
                .trim()
                .eq_ignore_ascii_case(tnc.kiss_tcp_host.trim())
            && link.tcp_port == tnc.kiss_tcp_port
    } else {
        !tnc.kiss_use_tcp()
            && !serial.port.trim().is_empty()
            && link
                .serial_port
                .trim()
                .eq_ignore_ascii_case(serial.port.trim())
    }
}

impl TncLink {
    /// Status-bar / message name: custom alias, else `TCP` or the COM port.
    pub fn display_name(&self) -> String {
        display_modem_name(&self.alias, &self.serial_port, self.uses_tcp())
    }

    pub fn is_enabled(&self) -> bool {
        !matches!(
            self.protocol.trim().to_ascii_lowercase().as_str(),
            "" | "off" | "none"
        )
    }

    pub fn is_wa8ded(&self) -> bool {
        self.protocol.trim().eq_ignore_ascii_case("wa8ded")
    }

    pub fn is_kiss(&self) -> bool {
        self.protocol.trim().eq_ignore_ascii_case("kiss")
    }

    pub fn uses_tcp(&self) -> bool {
        self.is_kiss() && self.transport.trim().eq_ignore_ascii_case("tcp")
    }
}

impl TncConfig {
    pub fn channel_port(&self, channel: u8) -> u8 {
        channel
            .checked_sub(1)
            .and_then(|i| self.channel_ports.get(usize::from(i)).copied())
            .unwrap_or(self.kiss_port)
    }

    pub fn protocol_kind(&self) -> HostProtocol {
        match self.protocol.trim().to_ascii_lowercase().as_str() {
            "tfpcx" => HostProtocol::Tfpcx,
            "kiss" => HostProtocol::Kiss,
            "baycom" => HostProtocol::Baycom,
            // `wa8ded`, `jhost`, `hostmode`, or anything else → WA8DED.
            _ => HostProtocol::Wa8ded,
        }
    }

    /// Logical radio for each modem explicitly opted in to AXLoRaTNC control.
    pub fn axlora_control_ports(&self) -> Vec<u8> {
        match self.protocol_kind() {
            HostProtocol::Kiss if self.kiss_axlora_probe => vec![0],
            HostProtocol::Tfpcx => self
                .links
                .iter()
                .filter_map(|link| {
                    let port = *link.ports.first()?;
                    let enabled = link
                        .axlora_probe
                        .unwrap_or(self.kiss_axlora_probe && port == self.kiss_axlora_port);
                    (link.is_enabled() && link.protocol.eq_ignore_ascii_case("kiss") && enabled)
                        .then_some(port)
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Saved open commands for this modem slot. Empty means not saved yet.
    pub fn kiss_ini_modem(&self, slot: usize) -> &str {
        match slot {
            0 => self.kiss_ini_modem_0.as_str(),
            1 => self.kiss_ini_modem_1.as_str(),
            2 => self.kiss_ini_modem_2.as_str(),
            _ => "",
        }
    }

    pub fn set_kiss_ini_modem(&mut self, slot: usize, value: String) {
        match slot {
            0 => self.kiss_ini_modem_0 = value,
            1 => self.kiss_ini_modem_1 = value,
            2 => self.kiss_ini_modem_2 = value,
            _ => {}
        }
    }

    /// Saved close commands for this modem slot. Empty means not saved yet.
    pub fn kiss_close_modem(&self, slot: usize) -> &str {
        match slot {
            0 => self.kiss_close_modem_0.as_str(),
            1 => self.kiss_close_modem_1.as_str(),
            2 => self.kiss_close_modem_2.as_str(),
            _ => "",
        }
    }

    pub fn set_kiss_close_modem(&mut self, slot: usize, value: String) {
        match slot {
            0 => self.kiss_close_modem_0 = value,
            1 => self.kiss_close_modem_1 = value,
            2 => self.kiss_close_modem_2 = value,
            _ => {}
        }
    }

    /// `Some` once this modem's DTR pulse has been saved. `None` keeps the global pulse.
    pub fn kiss_dtr_modem_saved(&self, slot: usize) -> Option<bool> {
        match slot {
            0 => self.kiss_dtr_pulse_modem_0,
            1 => self.kiss_dtr_pulse_modem_1,
            2 => self.kiss_dtr_pulse_modem_2,
            _ => None,
        }
    }

    pub fn set_kiss_dtr_modem(&mut self, slot: usize, on: bool) {
        let saved = Some(on);
        match slot {
            0 => self.kiss_dtr_pulse_modem_0 = saved,
            1 => self.kiss_dtr_pulse_modem_1 = saved,
            2 => self.kiss_dtr_pulse_modem_2 = saved,
            _ => {}
        }
    }

    /// DTR pulse for this modem: its own switch, or the global one until that is saved.
    pub fn kiss_dtr_for(&self, slot: usize) -> bool {
        self.kiss_dtr_modem_saved(slot)
            .unwrap_or(self.kiss_dtr_pulse)
    }

    /// `Some` once this modem's Defaults switch has been saved.
    pub fn kiss_defaults_modem_saved(&self, slot: usize) -> Option<bool> {
        match slot {
            0 => self.kiss_defaults_modem_0,
            1 => self.kiss_defaults_modem_1,
            2 => self.kiss_defaults_modem_2,
            _ => None,
        }
    }

    pub fn set_kiss_defaults_modem(&mut self, slot: usize, on: bool) {
        let saved = Some(on);
        match slot {
            0 => self.kiss_defaults_modem_0 = saved,
            1 => self.kiss_defaults_modem_1 = saved,
            2 => self.kiss_defaults_modem_2 = saved,
            _ => {}
        }
    }

    /// Defaults for this modem. Unsaved AXLoRa stays OFF; every other radio starts ON.
    pub fn kiss_defaults_for(&self, slot: usize, axlora: bool) -> bool {
        self.kiss_defaults_modem_saved(slot).unwrap_or(!axlora)
    }

    /// True when KISS should use a TCP socket (Soundmodem, Direwolf, …).
    pub fn kiss_use_tcp(&self) -> bool {
        self.protocol_kind() == HostProtocol::Kiss
            && self.kiss_transport.eq_ignore_ascii_case("tcp")
    }

    /// `host:port` for TCP KISS status / reconnect.
    pub fn kiss_tcp_addr(&self) -> String {
        format!("{}:{}", self.kiss_tcp_host.trim(), self.kiss_tcp_port)
    }

    /// Highest radio port a TFPCX link can use. Ports are `0..=TFPCX_MAX_PORT`.
    pub const TFPCX_MAX_PORT: u8 = 11;

    /// Enabled TFPCX links, in order. Ports are exclusive. At most three.
    pub fn validated_links(&self) -> Result<Vec<TncLink>, String> {
        let active: Vec<TncLink> = self
            .links
            .iter()
            .filter(|link| link.is_enabled())
            .cloned()
            .collect();
        if active.is_empty() {
            return Err("Choose at least one TFPCX link".into());
        }
        if active.len() > 3 {
            return Err("TFPCX allows at most 3 links".into());
        }
        let mut used = Vec::new();
        for (index, link) in active.iter().enumerate() {
            check_link(index + 1, link, &mut used)?;
        }
        Ok(active)
    }

    /// Logical ports owned by enabled KISS links.
    pub fn kiss_logical_ports(&self) -> Vec<u8> {
        self.validated_links()
            .unwrap_or_default()
            .into_iter()
            .filter(|link| link.is_kiss())
            .flat_map(|link| link.ports)
            .collect()
    }

    /// Two or more enabled TFPCX modems. A lone KISS or WA8DED radio is not.
    pub fn multi_modem(&self) -> bool {
        self.protocol_kind() == HostProtocol::Tfpcx
            && self
                .validated_links()
                .map(|links| links.len() >= 2)
                .unwrap_or(false)
    }

    /// KISS ports on the other modems. The radio that heard the beacon is left out,
    /// including every port on that same modem.
    pub fn digipeat_kiss_ports(&self, heard: u8) -> Vec<u8> {
        if !self.multi_modem() {
            return Vec::new();
        }
        let Ok(links) = self.validated_links() else {
            return Vec::new();
        };
        let Some(heard_at) = links.iter().position(|link| link.ports.contains(&heard)) else {
            return Vec::new();
        };
        links
            .into_iter()
            .enumerate()
            .filter(|(index, link)| *index != heard_at && link.is_kiss())
            .flat_map(|(_, link)| link.ports)
            .collect()
    }

    /// The WA8DED modem should carry this beacon too, when it was not the one
    /// that heard it.
    pub fn digipeat_to_wa8ded(&self, heard: u8) -> bool {
        self.multi_modem() && self.wa8ded_logical_port().is_some_and(|port| port != heard)
    }

    /// Monitor name for this radio port, when the modem is not left on `fm`.
    ///
    /// The port number itself is unchanged. `None` means the monitor and the
    /// heard report keep showing that port.
    pub fn monitor_alias(&self, port: u8) -> Option<&str> {
        if self.protocol_kind() != HostProtocol::Tfpcx {
            return None;
        }
        let alias = self
            .links
            .iter()
            .find(|link| link.is_enabled() && link.ports.contains(&port))?
            .alias
            .as_str();
        if link_alias_is_default(alias) {
            None
        } else {
            Some(alias)
        }
    }

    /// The single WA8DED logical port, when that link is enabled.
    pub fn wa8ded_logical_port(&self) -> Option<u8> {
        self.validated_links()
            .ok()
            .and_then(|links| links.into_iter().find(|link| link.is_wa8ded()))
            .and_then(|link| link.ports.first().copied())
    }
}

fn check_link(slot: usize, link: &TncLink, used: &mut Vec<u8>) -> Result<(), String> {
    if link.is_wa8ded() {
        if link.uses_tcp() || link.transport.trim().eq_ignore_ascii_case("tcp") {
            return Err(format!("Link {slot}: WA8DED is serial only"));
        }
        if link.ports.len() != 1 {
            return Err(format!("Link {slot}: WA8DED uses one port"));
        }
        check_serial(slot, link)?;
    } else if link.is_kiss() {
        if link.ports.is_empty() {
            return Err(format!("Link {slot}: choose at least one KISS port"));
        }
        if link.uses_tcp() {
            if link.tcp_host.trim().is_empty() {
                return Err(format!("Link {slot}: enter the IP address"));
            }
            if link.tcp_port == 0 {
                return Err(format!("Link {slot}: TCP port needs a number (1–65535)"));
            }
        } else {
            check_serial(slot, link)?;
        }
    } else {
        return Err(format!("Link {slot}: protocol must be KISS or WA8DED"));
    }
    for port in &link.ports {
        if *port > TncConfig::TFPCX_MAX_PORT {
            return Err(format!(
                "Link {slot}: port {port} is outside 0–{}",
                TncConfig::TFPCX_MAX_PORT
            ));
        }
        if used.contains(port) {
            return Err(format!("Link {slot}: port {port} is already used"));
        }
        used.push(*port);
    }
    Ok(())
}

fn check_serial(slot: usize, link: &TncLink) -> Result<(), String> {
    if link.serial_port.trim().is_empty() {
        return Err(format!("Link {slot}: choose a serial port"));
    }
    if link.baud == 0 {
        return Err(format!("Link {slot}: choose a baud rate"));
    }
    Ok(())
}

/// Which modem driver to construct at startup (only one is loaded).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostProtocol {
    /// WA8DED TNC2 / NORD><LINK TheFirmware hostmode (`JHOST1` / `JHOST0`).
    Wa8ded,
    /// TFPCX switch in front of the KISS and WA8DED drivers.
    Tfpcx,
    /// TAPR KISS over serial or TCP (`FEND` / `FESC`).
    Kiss,
    /// Experimental FT232R direct-USB BayCom ser12 backend (1200 bit/s).
    Baycom,
}

impl HostProtocol {
    pub fn uses_software_ax25(self) -> bool {
        matches!(self, Self::Kiss | Self::Baycom)
    }
}

impl TncConfig {
    /// KISS or BayCom, or TFPCX with at least one KISS modem.
    /// Beacons and monitor text are AX.25 UI frames on that path.
    pub fn runs_kiss_ax25(&self) -> bool {
        match self.protocol_kind() {
            HostProtocol::Kiss | HostProtocol::Baycom => true,
            HostProtocol::Tfpcx => self
                .links
                .iter()
                .any(|link| link.is_enabled() && link.is_kiss()),
            HostProtocol::Wa8ded => false,
        }
    }

    /// A WA8DED TNC is on this station, either alone or as one TFPCX modem.
    pub fn has_wa8ded(&self) -> bool {
        match self.protocol_kind() {
            HostProtocol::Wa8ded => true,
            HostProtocol::Tfpcx => self.wa8ded_logical_port().is_some(),
            _ => false,
        }
    }

    /// Port used for monitor UI text.
    /// TFPCX uses `kiss_port` when that radio is one of its KISS ports.
    pub fn kiss_tx_port(&self) -> u8 {
        if self.protocol_kind() != HostProtocol::Tfpcx {
            return self.kiss_port;
        }
        let ports = self.kiss_logical_ports();
        if ports.contains(&self.kiss_port) {
            self.kiss_port
        } else {
            ports.first().copied().unwrap_or(self.kiss_port)
        }
    }

    /// Every KISS port a beacon must key.
    ///
    /// A single serial or TCP KISS radio is just `kiss_port`. TFPCX lists
    /// every port on every enabled KISS link, serial and TCP together.
    /// Known-host routing does not apply: a beacon is not a directed call.
    pub fn kiss_beacon_ports(&self) -> Vec<u8> {
        match self.protocol_kind() {
            HostProtocol::Kiss | HostProtocol::Baycom => vec![self.kiss_port],
            HostProtocol::Tfpcx => {
                let mut ports = self.kiss_logical_ports();
                ports.sort_unstable();
                ports.dedup();
                ports
            }
            HostProtocol::Wa8ded => Vec::new(),
        }
    }
}

impl Config {
    pub fn digipeat_targets(&self, source: u8, inet_up: bool) -> Vec<u8> {
        if !self.session.digipeater {
            return Vec::new();
        }
        let mut targets = self.tnc.kiss_beacon_ports();
        if inet_up {
            targets.push(crate::tnc::mqtt::MQTT_PORT);
        }
        targets.sort_unstable();
        targets.dedup();
        targets.retain(|&target| self.digipeat_route_enabled(source, target));
        targets
    }

    /// Transparent digipeater routes use logical KISS/BayCom ports and iNET.
    pub fn digipeat_route_enabled(&self, a: u8, b: u8) -> bool {
        let inet = crate::tnc::mqtt::MQTT_PORT;
        let ports = self.tnc.kiss_beacon_ports();
        if a == b || (a != inet && !ports.contains(&a)) || (b != inet && !ports.contains(&b)) {
            return false;
        }
        let pair = [a.min(b), a.max(b)];
        if self.session.digipeat_routes_configured {
            return self
                .session
                .digipeat_routes
                .iter()
                .any(|route| [route[0].min(route[1]), route[0].max(route[1])] == pair);
        }
        if a == inet || b == inet {
            return true;
        }
        if self.tnc.protocol_kind() != HostProtocol::Tfpcx {
            return false;
        }
        let Ok(links) = self.tnc.validated_links() else {
            return false;
        };
        let owner = |port| links.iter().position(|link| link.ports.contains(&port));
        matches!((owner(a), owner(b)), (Some(left), Some(right)) if left != right)
    }

    pub fn set_digipeat_route(&mut self, a: u8, b: u8, enabled: bool) {
        if !self.session.digipeat_routes_configured {
            let mut ports = self.tnc.kiss_beacon_ports();
            ports.push(crate::tnc::mqtt::MQTT_PORT);
            ports.sort_unstable();
            ports.dedup();
            let mut routes = Vec::new();
            for (index, &left) in ports.iter().enumerate() {
                for &right in &ports[index + 1..] {
                    if self.digipeat_route_enabled(left, right) {
                        routes.push([left, right]);
                    }
                }
            }
            self.session.digipeat_routes = routes;
            self.session.digipeat_routes_configured = true;
        }
        let pair = [a.min(b), a.max(b)];
        self.session
            .digipeat_routes
            .retain(|route| [route[0].min(route[1]), route[0].max(route[1])] != pair);
        if enabled && a != b {
            self.session.digipeat_routes.push(pair);
        }
    }
}

fn default_white_name() -> String {
    "White".into()
}

fn default_orange_name() -> String {
    "Orange".into()
}

/// Longest line the beacon text box accepts.
pub const BEACON_TEXT_MAX: usize = 78;
/// Once a day. Zero minutes means the beacon is off.
pub const BEACON_MINUTES_MAX: u32 = 24 * 60;
/// Monitor beacon (setup menu). `period_minutes = 0` is off.
///
/// `source` is `text` or `file`. Text mode stays off while `text` is empty.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BeaconConfig {
    pub address: String,
    /// `text` sends the typed line. `file` sends the contents of `file`.
    #[serde(default = "default_beacon_source")]
    pub source: String,
    pub text: String,
    /// Path from the file browser or relative to an install root.
    #[serde(default)]
    pub file: String,
    pub period_minutes: u32,
    /// Overrides by logical radio port; missing entries inherit the shared beacon.
    pub radios: Vec<BeaconRadioConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BeaconRadioConfig {
    pub port: u8,
    pub source: String,
    pub text: String,
    pub file: String,
}

fn default_beacon_source() -> String {
    "text".into()
}

impl Default for BeaconConfig {
    fn default() -> Self {
        Self {
            address: "CQ".into(),
            source: default_beacon_source(),
            text: String::new(),
            file: String::new(),
            period_minutes: 0,
            radios: Vec::new(),
        }
    }
}

impl BeaconConfig {
    pub fn radio(&self, port: u8) -> BeaconRadioConfig {
        self.radios
            .iter()
            .find(|radio| radio.port == port)
            .cloned()
            .unwrap_or_else(|| BeaconRadioConfig {
                port,
                source: self.source.clone(),
                text: self.text.clone(),
                file: self.file.clone(),
            })
    }

    pub fn set_radio(&mut self, radio: BeaconRadioConfig) {
        if let Some(existing) = self.radios.iter_mut().find(|r| r.port == radio.port) {
            *existing = radio;
        } else {
            self.radios.push(radio);
        }
    }

    pub fn for_radio(&self, port: u8) -> Self {
        let radio = self.radio(port);
        let mut beacon = self.clone();
        beacon.source = radio.source;
        beacon.text = radio.text;
        beacon.file = radio.file;
        beacon
    }

    pub fn uses_file(&self) -> bool {
        self.source.eq_ignore_ascii_case("file")
    }

    pub fn set_uses_file(&mut self, file: bool) {
        self.source = if file {
            "file".into()
        } else {
            default_beacon_source()
        };
    }

    /// A period is set and the chosen source has something to send.
    /// Does not open the file.
    pub fn armed(&self) -> bool {
        if self.period_minutes == 0 || self.source.eq_ignore_ascii_case("none") {
            return false;
        }
        if self.uses_file() {
            !self.file.trim().is_empty()
        } else {
            !self.text.trim().is_empty()
        }
    }

    /// Body of the next UI frame.
    ///
    /// `Ok(None)` stays quiet: no period, text mode with no text, or an empty
    /// file. `Err` means the chosen file could not be read.
    pub fn body(&self) -> Result<Option<String>, String> {
        if self.period_minutes == 0 {
            return Ok(None);
        }
        self.body_for_transmit()
    }

    pub(crate) fn body_for_transmit(&self) -> Result<Option<String>, String> {
        if self.source.eq_ignore_ascii_case("none") {
            return Ok(None);
        }
        if self.uses_file() {
            let path = self.file.trim();
            if path.is_empty() {
                return Ok(None);
            }
            let path = crate::paths::resolve_configured(path);
            let bytes =
                std::fs::read(path).map_err(|e| format!("Beacon file cannot be read ({e})"))?;
            let text = crate::ui::editor::decode_text_file(&bytes)
                .map_err(|e| format!("Beacon file contains invalid UTF-8 ({e})"))?;
            if text.trim().is_empty() {
                return Ok(None);
            }
            return Ok(Some(text));
        }
        let text = clip_beacon(self.text.trim(), BEACON_TEXT_MAX);
        if text.is_empty() {
            Ok(None)
        } else {
            Ok(Some(text))
        }
    }
}

pub fn clip_beacon(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// Minutes typed in the beacon box. Empty is off. Above once a day clamps.
pub fn beacon_minutes(text: &str) -> u32 {
    text.trim()
        .parse::<u32>()
        .unwrap_or(0)
        .min(BEACON_MINUTES_MAX)
}

#[cfg(test)]
mod beacon_radio_tests {
    use super::*;

    #[test]
    fn beacon_file_resolves_relative_to_install_root() {
        let beacon = BeaconConfig {
            source: "file".into(),
            file: "data/BEACON.GPI".into(),
            ..BeaconConfig::default()
        };
        assert!(beacon.body_for_transmit().unwrap().is_some());
    }

    #[test]
    fn radio_overrides_inherit_and_survive_setup_save() {
        let path =
            std::env::temp_dir().join(format!("gpng-beacon-config-{}.toml", std::process::id()));
        std::fs::write(&path, "[beacon]\nsource = \"text\"\ntext = \"Original\"\n").unwrap();
        let mut cfg = Config::from_toml_file(&path).unwrap();
        assert_eq!(cfg.beacon.radio(2).text, "Original");
        let mut radio = cfg.beacon.radio(2);
        radio.source = "file".into();
        radio.file = "C:\\beacon \"two\".gpi".into();
        cfg.beacon.set_radio(radio.clone());
        let mut disabled = cfg.beacon.radio(crate::tnc::mqtt::MQTT_PORT);
        disabled.source = "none".into();
        cfg.beacon.set_radio(disabled.clone());
        cfg.persist_setup(&path).unwrap();
        let restored = Config::from_toml_file(&path).unwrap();
        assert_eq!(restored.beacon.radio(2), radio);
        assert_eq!(restored.beacon.radio(crate::tnc::mqtt::MQTT_PORT), disabled);
        assert_eq!(restored.beacon.radio(3).text, "Original");
        assert!(restored
            .beacon
            .for_radio(crate::tnc::mqtt::MQTT_PORT)
            .body_for_transmit()
            .unwrap()
            .is_none());
        std::fs::remove_file(path).unwrap();
    }
}

#[cfg(test)]
mod digipeat_route_tests {
    use super::*;
    use crate::tnc::mqtt::MQTT_PORT;

    fn multi_radio_config() -> Config {
        let mut cfg = Config::default();
        cfg.tnc.protocol = "tfpcx".into();
        cfg.tnc.links = vec![
            TncLink {
                protocol: "kiss".into(),
                ports: vec![0, 1],
                transport: "tcp".into(),
                ..TncLink::default()
            },
            TncLink {
                protocol: "kiss".into(),
                ports: vec![2],
                transport: "tcp".into(),
                ..TncLink::default()
            },
            TncLink {
                protocol: "wa8ded".into(),
                ports: vec![3],
                serial_port: "COM3".into(),
                ..TncLink::default()
            },
        ];
        cfg
    }

    #[test]
    fn legacy_defaults_and_custom_routes_are_bidirectional() {
        let mut cfg = multi_radio_config();
        let legacy = upgrade_document("[session]\ndigipeater = true\n").unwrap();
        assert!(legacy.cfg.session.digipeater);
        assert!(!legacy.cfg.session.digipeat_routes_configured);
        assert!(cfg.tnc.validated_links().is_ok());
        assert!(cfg.digipeat_targets(0, true).is_empty());
        cfg.session.digipeater = true;
        assert_eq!(cfg.digipeat_targets(0, true), vec![2, MQTT_PORT]);
        assert_eq!(cfg.digipeat_targets(2, false), vec![0, 1]);
        assert!(!cfg.digipeat_route_enabled(0, 1));
        assert!(!cfg.digipeat_route_enabled(0, 3));

        cfg.set_digipeat_route(0, 2, false);
        cfg.set_digipeat_route(1, 0, true);
        cfg.set_digipeat_route(1, MQTT_PORT, false);
        assert_eq!(cfg.digipeat_targets(0, true), vec![1, MQTT_PORT]);
        assert_eq!(cfg.digipeat_targets(1, false), vec![0, 2]);
        assert_eq!(cfg.digipeat_targets(MQTT_PORT, true), vec![0, 2]);
        assert!(cfg.digipeat_targets(3, true).is_empty());
        assert!(!cfg.digipeat_route_enabled(0, 0));
    }

    #[test]
    fn single_radio_inet_and_saved_routes() {
        let mut cfg = Config::default();
        cfg.tnc.protocol = "kiss".into();
        cfg.session.digipeater = true;
        assert_eq!(cfg.digipeat_targets(0, true), vec![MQTT_PORT]);
        assert_eq!(cfg.digipeat_targets(MQTT_PORT, true), vec![0]);
        assert!(cfg.digipeat_targets(0, false).is_empty());
        cfg.set_digipeat_route(0, MQTT_PORT, false);
        assert!(cfg.digipeat_targets(0, true).is_empty());

        let path =
            std::env::temp_dir().join(format!("gpng-digipeat-routes-{}.toml", std::process::id()));
        std::fs::write(&path, toml::to_string(&cfg).unwrap()).unwrap();
        cfg.persist_setup(&path).unwrap();
        let restored = Config::from_toml_file(&path).unwrap();
        assert!(restored.session.digipeat_routes_configured);
        assert!(restored.digipeat_targets(0, true).is_empty());

        let mut cfg = multi_radio_config();
        cfg.session.digipeater = true;
        cfg.set_digipeat_route(0, 2, false);
        cfg.set_digipeat_route(0, 1, true);
        std::fs::write(&path, toml::to_string(&cfg).unwrap()).unwrap();
        cfg.persist_setup(&path).unwrap();
        let restored = Config::from_toml_file(&path).unwrap();
        assert!(restored.session.digipeat_routes_configured);
        assert_eq!(restored.digipeat_targets(0, true), vec![1, MQTT_PORT]);
        assert_eq!(restored.digipeat_targets(2, true), vec![1, MQTT_PORT]);
        std::fs::remove_file(path).unwrap();
    }
}

/// Classic VGA colour attribute names (kept as strings for theme migration).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ColorConfig {
    pub clock_background: String,
    pub input_foreground: String,
    pub input_background: String,
    #[serde(default = "default_white_name")]
    pub input_invers_attr: String,
    pub monitor_foreground: String,
    pub monitor_background: String,
    pub connect_foreground: String,
    pub connect_background: String,
    pub state_background: String,
    pub state_foreground: String,
    #[serde(default = "default_white_name")]
    pub state_invers_attr: String,
    pub menu_background: String,
    pub menu_foreground: String,
    pub menu_invers_attr: String,
    pub border_attr: String,
    pub connect_invers_attr: String,
    pub monitor_invers_attr: String,
    /// Monitor warning and info lines (TNC, COM port, errors, "Local call set to").
    #[serde(default = "default_orange_name")]
    pub monitor_infoerror: String,
    pub editor_foreground: String,
    pub editor_background: String,
    pub check_foreground: String,
    pub check_background: String,
    pub check_invers_attr: String,
    pub editor_invers_attr: String,
    pub list_background: String,
    pub list_foreground: String,
    pub list_invers_attr: String,
    pub mh_background: String,
    pub mh_foreground: String,
    pub mh_invers_attr: String,
    pub spy_background: String,
    pub spy_foreground: String,
    pub spy_invers_attr: String,
    /// Map pane sea / background.
    #[serde(default = "default_map_background")]
    pub map_background: String,
    /// Map country outlines and labels.
    #[serde(default = "default_map_foreground")]
    pub map_foreground: String,
    /// Maidenhead grid lines.
    #[serde(default = "default_map_grid")]
    pub map_grid: String,
    /// Own QTH marker.
    #[serde(default = "default_map_qth")]
    pub map_qth: String,
    /// Heard-station markers.
    #[serde(default = "default_map_heard")]
    pub map_heard: String,
}

fn default_map_background() -> String {
    // Sea — same VGA Blue as the Monitor pad.
    "Blue".into()
}
fn default_map_foreground() -> String {
    // Land fill — same VGA DarkGreen as the clock face.
    "DarkGreen".into()
}
fn default_map_grid() -> String {
    // Field/square labels need to read on blue sea + green land.
    "Orange".into()
}
fn default_map_qth() -> String {
    "Red".into()
}
fn default_map_heard() -> String {
    "Green".into()
}

impl Default for ColorConfig {
    fn default() -> Self {
        Self {
            clock_background: "DarkGreen".into(),
            input_foreground: "White".into(),
            input_background: "LightBlue".into(),
            input_invers_attr: "White".into(),
            monitor_foreground: "Yellow".into(),
            monitor_background: "Blue".into(),
            connect_foreground: "White".into(),
            connect_background: "DarkGray".into(),
            state_background: "Magenta".into(),
            state_foreground: "White".into(),
            state_invers_attr: "White".into(),
            menu_background: "Red".into(),
            menu_foreground: "LightGray".into(),
            menu_invers_attr: "White".into(),
            border_attr: "White".into(),
            connect_invers_attr: "LightGreen".into(),
            monitor_invers_attr: "LightGray".into(),
            monitor_infoerror: "Orange".into(),
            editor_foreground: "White".into(),
            editor_background: "Blue".into(),
            check_foreground: "White".into(),
            check_background: "Blue".into(),
            check_invers_attr: "Yellow".into(),
            editor_invers_attr: "LightGreen".into(),
            list_background: "Cyan".into(),
            list_foreground: "White".into(),
            list_invers_attr: "Yellow".into(),
            mh_background: "LightGray".into(),
            mh_foreground: "Black".into(),
            mh_invers_attr: "LightBlue".into(),
            spy_background: "Blue".into(),
            spy_foreground: "White".into(),
            spy_invers_attr: "LightCyan".into(),
            map_background: default_map_background(),
            map_foreground: default_map_foreground(),
            map_grid: default_map_grid(),
            map_qth: default_map_qth(),
            map_heard: default_map_heard(),
        }
    }
}

/// Native window, restored on the next start. Missing keys keep the built-in size.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowConfig {
    /// Outer left edge, in points. Empty until the window has been shown.
    pub x: Option<f32>,
    /// Outer top edge, in points.
    pub y: Option<f32>,
    /// Inner width, in points.
    #[serde(default = "default_window_width")]
    pub width: f32,
    /// Inner height, in points.
    #[serde(default = "default_window_height")]
    pub height: f32,
    pub maximized: bool,
}

/// MQTT broker for logical radio port 99 (iNET). The socket is plain TCP: no TLS and no websocket.
///
/// The station occupies topic `{mount}/{HAM or CBR}/{country}/{node}`, where `{node}` is this
/// computer and is not stored in the file. `status` is online or offline.
/// `callsign` is a separate retained value.
/// With local only off, the station subscribes to its selected network globally.
/// With it on, it subscribes only to its country or group in that network.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MqttConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    /// Topic root, default `GPng`.
    pub mount: String,
    /// Country or local group, up to eight letters or digits, stored in capitals.
    /// Missing from the file means `XX`.
    #[serde(default = "default_mqtt_country")]
    pub country: String,
    /// Select HAM when on, CBR when off.
    #[serde(default)]
    pub licensed_amateur: bool,
    /// Hear only the selected country or group instead of the whole network.
    #[serde(default)]
    pub local_only: bool,
    /// Bring the link up on the next launch. Set when iNET was on at exit.
    #[serde(default)]
    pub enabled: bool,
}

fn default_mqtt_country() -> String {
    "XX".into()
}

/// Up to eight letters or digits, in capitals. Empty is `XX`.
pub fn normalize_mqtt_country(raw: &str) -> String {
    let code: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .flat_map(|c| c.to_uppercase())
        .collect();
    if code.is_empty() {
        default_mqtt_country()
    } else {
        code
    }
}

impl Default for MqttConfig {
    fn default() -> Self {
        Self {
            host: "mivabe.org".into(),
            port: 1883,
            username: "gpngdev".into(),
            password: "hobbyradio".into(),
            mount: "GPng".into(),
            country: default_mqtt_country(),
            licensed_amateur: false,
            local_only: false,
            enabled: false,
        }
    }
}

#[cfg(test)]
mod mqtt_config_tests {
    use super::*;

    #[test]
    fn license_setting_defaults_to_cbr_and_survives_save() {
        let path =
            std::env::temp_dir().join(format!("gpng-mqtt-config-{}.toml", std::process::id()));
        std::fs::write(&path, "[mqtt]\ncountry = \"NL\"\nlocal_only = true\n").unwrap();
        let mut cfg = Config::from_toml_file(&path).unwrap();
        assert!(!cfg.mqtt.licensed_amateur);
        assert!(cfg.mqtt.local_only);
        cfg.mqtt.licensed_amateur = true;
        cfg.persist_mqtt(&path).unwrap();
        let restored = Config::from_toml_file(&path).unwrap();
        assert!(restored.mqtt.licensed_amateur);
        assert!(restored.mqtt.local_only);
        assert_eq!(restored.mqtt.country, "NL");
        cfg.mqtt.licensed_amateur = false;
        cfg.persist_mqtt(&path).unwrap();
        assert!(!Config::from_toml_file(&path).unwrap().mqtt.licensed_amateur);
        std::fs::remove_file(path).unwrap();
    }
}

fn default_window_width() -> f32 {
    1024.0
}

fn default_window_height() -> f32 {
    820.0
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            x: None,
            y: None,
            width: default_window_width(),
            height: default_window_height(),
            maximized: false,
        }
    }
}

impl WindowConfig {
    /// Fold one frame of the native window into the saved place.
    ///
    /// A minimized or not-yet-shown window is ignored. While maximized, the
    /// restored size stays as it was and only the screen corner is updated.
    pub fn remember(
        &self,
        outer_xy: Option<(f32, f32)>,
        inner_wh: Option<(f32, f32)>,
        maximized: bool,
        minimized: bool,
    ) -> Self {
        if minimized {
            return self.clone();
        }
        let Some((w, h)) = inner_wh else {
            return self.clone();
        };
        let w = w.round();
        let h = h.round();
        if !(200.0..=16000.0).contains(&w) || !(200.0..=16000.0).contains(&h) {
            return self.clone();
        }
        let pos = outer_xy.and_then(|(x, y)| {
            let (x, y) = (x.round(), y.round());
            (x.is_finite()
                && y.is_finite()
                && (-16000.0..=16000.0).contains(&x)
                && (-16000.0..=16000.0).contains(&y))
            .then_some((x, y))
        });
        let close = |a: f32, b: f32| (a - b).abs() < 3.0;
        if maximized {
            let mut next = self.clone();
            next.maximized = true;
            if let Some((x, y)) = pos {
                let same = self
                    .x
                    .zip(self.y)
                    .is_some_and(|(ox, oy)| close(ox, x) && close(oy, y));
                if !same {
                    next.x = Some(x);
                    next.y = Some(y);
                }
            }
            return next;
        }
        let Some((x, y)) = pos else {
            return self.clone();
        };
        let unchanged = !self.maximized
            && self
                .x
                .zip(self.y)
                .is_some_and(|(ox, oy)| close(ox, x) && close(oy, y))
            && close(self.width, w)
            && close(self.height, h);
        if unchanged {
            return self.clone();
        }
        Self {
            x: Some(x),
            y: Some(y),
            width: w,
            height: h,
            maximized: false,
        }
    }
}

/// ESC/P printer attribute streams — legacy `DEFAULTPRINT` / `INVERSPRINT`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PrintConfig {
    pub default_print: Vec<u8>,
    pub invers_print: Vec<u8>,
}

impl Default for PrintConfig {
    fn default() -> Self {
        Self {
            default_print: vec![27, 53, 27, 70],
            invers_print: vec![27, 52, 27, 69],
        }
    }
}

// ---------------------------------------------------------------------------
// Old Config.toml files
// ---------------------------------------------------------------------------

/// A file from an older GPNG. Missing settings were filled, and values this
/// version cannot read were replaced.
struct UpgradedToml {
    cfg: Config,
    /// Dotted keys that were not in the file, with the default value.
    missing: Vec<(String, toml::Value)>,
    /// Dotted keys whose saved value was replaced with the default.
    replaced: Vec<String>,
}

/// Canonical name → key an older file may still use.
const SETTING_ALIASES: &[(&str, &str)] = &[
    ("language", "remote_language"),
    ("umlaut", "extended_ascii"),
    ("softscroll", "smooth_scroll"),
];

fn upgrade_document(text: &str) -> Result<UpgradedToml, toml::de::Error> {
    let opened = drop_shadowed_dotted_keys(text);
    let mut doc: toml::Value = toml::from_str(&opened)?;
    let Some(defaults) = default_document() else {
        return Ok(UpgradedToml {
            cfg: toml::from_str(&opened)?,
            missing: Vec::new(),
            replaced: Vec::new(),
        });
    };
    let mut missing = Vec::new();
    fill_missing(&mut doc, &defaults, "", &mut missing);
    let mut replaced = Vec::new();
    if Config::deserialize(doc.clone()).is_err() {
        scrub_incompatible(&mut doc, &defaults, &defaults, &[], &mut replaced);
        strip_extra_keys(&mut doc, &defaults, &mut replaced);
    }
    if Config::deserialize(doc.clone()).is_err() {
        tracing::warn!(
            "config still has unreadable settings — those use the built-in default, saved settings stay"
        );
        doc = keep_saved_leaves(&doc, &defaults);
    }
    let cfg = Config::deserialize(doc.clone())
        .unwrap_or_else(|_| Config::deserialize(defaults).unwrap_or_else(|_| Config::default()));
    Ok(UpgradedToml {
        cfg,
        missing,
        replaced,
    })
}

fn default_document() -> Option<toml::Value> {
    match toml::Value::try_from(Config::default()) {
        Ok(value) => Some(value),
        Err(err) => {
            tracing::warn!("built-in defaults could not be prepared: {err}");
            None
        }
    }
}

fn alias_for(key: &str) -> Option<&'static str> {
    SETTING_ALIASES
        .iter()
        .find(|(name, _)| *name == key)
        .map(|(_, alias)| *alias)
}

fn table_has(table: &toml::Table, key: &str) -> bool {
    table.contains_key(key) || alias_for(key).is_some_and(|alias| table.contains_key(alias))
}

fn fill_missing(
    user: &mut toml::Value,
    proto: &toml::Value,
    path: &str,
    missing: &mut Vec<(String, toml::Value)>,
) {
    let toml::Value::Table(proto_map) = proto else {
        return;
    };
    let proto_keys: Vec<(String, toml::Value)> = proto_map
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    let toml::Value::Table(user_map) = user else {
        return;
    };
    for (key, proto_val) in proto_keys {
        let child = if path.is_empty() {
            key.clone()
        } else {
            format!("{path}.{key}")
        };
        if table_has(user_map, &key) {
            if proto_val.is_table() {
                if let Some(child_val) = user_map.get_mut(&key) {
                    if child_val.is_table() {
                        fill_missing(child_val, &proto_val, &child, missing);
                    }
                }
            }
            continue;
        }
        if proto_val.is_table() {
            record_leaves(&child, &proto_val, missing);
        } else {
            missing.push((child, proto_val.clone()));
        }
        user_map.insert(key, proto_val);
    }
}

fn record_leaves(path: &str, value: &toml::Value, missing: &mut Vec<(String, toml::Value)>) {
    if let toml::Value::Table(map) = value {
        for (key, child) in map {
            let child_path = format!("{path}.{key}");
            if child.is_table() {
                record_leaves(&child_path, child, missing);
            } else {
                missing.push((child_path, child.clone()));
            }
        }
    } else {
        missing.push((path.to_string(), value.clone()));
    }
}

fn scrub_incompatible(
    doc: &mut toml::Value,
    defaults: &toml::Value,
    proto: &toml::Value,
    path: &[String],
    replaced: &mut Vec<String>,
) {
    let toml::Value::Table(proto_map) = proto else {
        return;
    };
    let keys: Vec<(String, toml::Value)> = proto_map
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    for (key, proto_child) in keys {
        let mut child_path = path.to_vec();
        child_path.push(key);
        let Some(current) = get_path(doc, &child_path).cloned() else {
            continue;
        };
        if current.is_table() && proto_child.is_table() {
            scrub_incompatible(doc, defaults, &proto_child, &child_path, replaced);
            continue;
        }
        if isolated_ok(defaults, &child_path, &current) {
            continue;
        }
        if current.is_array()
            && scrub_array(doc, defaults, &child_path, &current, &proto_child, replaced)
        {
            continue;
        }
        set_path(doc, &child_path, proto_child);
        replaced.push(child_path.join("."));
    }
}

fn scrub_array(
    doc: &mut toml::Value,
    defaults: &toml::Value,
    path: &[String],
    current: &toml::Value,
    proto: &toml::Value,
    replaced: &mut Vec<String>,
) -> bool {
    let Some(items) = current.as_array() else {
        return false;
    };
    let elem_proto = proto
        .as_array()
        .and_then(|items| items.first())
        .cloned()
        .or_else(|| {
            if path.last().map(String::as_str) == Some("links") {
                toml::Value::try_from(TncLink::default()).ok()
            } else {
                None
            }
        });
    let Some(elem_proto) = elem_proto else {
        return false;
    };
    let mut fixed = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        if array_item_ok(defaults, path, item) {
            fixed.push(item.clone());
            continue;
        }
        if item.is_table() && elem_proto.is_table() {
            let mut elem = elem_proto.clone();
            if let Some(user_map) = item.as_table() {
                for (key, user_val) in user_map {
                    let Some(saved) = elem.as_table().and_then(|table| table.get(key)).cloned()
                    else {
                        continue;
                    };
                    if let Some(table) = elem.as_table_mut() {
                        table.insert(key.clone(), user_val.clone());
                    }
                    if !array_item_ok(defaults, path, &elem) {
                        if let Some(table) = elem.as_table_mut() {
                            table.insert(key.clone(), saved);
                        }
                        replaced.push(format!("{}[{index}].{key}", path.join(".")));
                    }
                }
            }
            fixed.push(elem);
        } else {
            fixed.push(elem_proto.clone());
            replaced.push(format!("{}[{index}]", path.join(".")));
        }
    }
    set_path(doc, path, toml::Value::Array(fixed));
    get_path(doc, path).is_some_and(|value| isolated_ok(defaults, path, value))
}

/// Drop a saved key that is not part of the current defaults (for example a
/// field that is no longer written) when that key is why the file will not load.
fn strip_extra_keys(doc: &mut toml::Value, proto: &toml::Value, replaced: &mut Vec<String>) {
    if Config::deserialize(doc.clone()).is_ok() {
        return;
    }
    let extras = extra_key_paths(doc, proto, &[]);
    for path in &extras {
        let mut trial = doc.clone();
        remove_path(&mut trial, path);
        if Config::deserialize(trial.clone()).is_ok() {
            *doc = trial;
            replaced.push(path.join("."));
            return;
        }
    }
    if extras.is_empty() {
        return;
    }
    let mut trial = doc.clone();
    for path in &extras {
        remove_path(&mut trial, path);
    }
    if Config::deserialize(trial.clone()).is_ok() {
        *doc = trial;
        for path in extras {
            replaced.push(path.join("."));
        }
    }
}

fn extra_key_paths(doc: &toml::Value, proto: &toml::Value, path: &[String]) -> Vec<Vec<String>> {
    let Some(user_map) = get_path(doc, path).and_then(|value| value.as_table()) else {
        return Vec::new();
    };
    let Some(proto_map) = get_path(proto, path).and_then(|value| value.as_table()) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for key in user_map.keys() {
        if proto_map.contains_key(key) || SETTING_ALIASES.iter().any(|(_, alias)| alias == key) {
            continue;
        }
        let mut child = path.to_vec();
        child.push(key.clone());
        found.push(child);
    }
    for key in user_map.keys() {
        if proto_map.get(key).is_some_and(|value| value.is_table()) {
            let mut child = path.to_vec();
            child.push(key.clone());
            found.extend(extra_key_paths(doc, proto, &child));
        }
    }
    found
}

fn remove_path(doc: &mut toml::Value, path: &[String]) -> bool {
    if path.is_empty() {
        return false;
    }
    let mut cur = doc;
    for key in &path[..path.len() - 1] {
        cur = match cur.as_table_mut().and_then(|table| table.get_mut(key)) {
            Some(next) => next,
            None => return false,
        };
    }
    cur.as_table_mut()
        .is_some_and(|table| table.remove(&path[path.len() - 1]).is_some())
}

fn isolated_ok(defaults: &toml::Value, path: &[String], candidate: &toml::Value) -> bool {
    let mut doc = defaults.clone();
    set_path(&mut doc, path, candidate.clone()) && Config::deserialize(doc).is_ok()
}

fn array_item_ok(defaults: &toml::Value, path: &[String], item: &toml::Value) -> bool {
    isolated_ok(defaults, path, &toml::Value::Array(vec![item.clone()]))
}

fn get_path<'a>(doc: &'a toml::Value, path: &[String]) -> Option<&'a toml::Value> {
    let mut cur = doc;
    for key in path {
        cur = cur.as_table()?.get(key)?;
    }
    Some(cur)
}

/// Keep every saved leaf that this version can read. Unreadable leaves stay
/// at the built-in default. The rest of the file is not replaced.
fn keep_saved_leaves(user: &toml::Value, defaults: &toml::Value) -> toml::Value {
    let mut out = defaults.clone();
    copy_readable_leaves(&mut out, user, defaults, &[]);
    out
}

fn copy_readable_leaves(
    out: &mut toml::Value,
    user: &toml::Value,
    defaults: &toml::Value,
    path: &[String],
) {
    let Some(table) = get_path(user, path).and_then(|value| value.as_table()) else {
        return;
    };
    for (key, value) in table {
        let mut child = path.to_vec();
        child.push(key.clone());
        if value.is_table() {
            copy_readable_leaves(out, user, defaults, &child);
            continue;
        }
        if isolated_ok(defaults, &child, value) {
            set_path(out, &child, value.clone());
        }
    }
}

fn set_path(doc: &mut toml::Value, path: &[String], value: toml::Value) -> bool {
    if path.is_empty() {
        return false;
    }
    let mut cur = doc;
    for key in &path[..path.len() - 1] {
        cur = match cur.as_table_mut().and_then(|table| table.get_mut(key)) {
            Some(next) => next,
            None => return false,
        };
    }
    let Some(table) = cur.as_table_mut() else {
        return false;
    };
    table.insert(path[path.len() - 1].clone(), value);
    true
}

/// Drop `chrome.qrg_mhz` lines inside `[session]` when `[session.chrome]`
/// is also present. The section is the copy written by a save.
fn drop_shadowed_dotted_keys(text: &str) -> String {
    let headers: Vec<String> = text
        .lines()
        .filter_map(section_name)
        .map(str::to_string)
        .collect();
    let mut text = text.to_string();
    for header in headers {
        if let Some((parent, child)) = header.rsplit_once('.') {
            text = remove_dotted_child_keys(&text, parent, child);
        }
    }
    text
}

/// Remove `child.key` lines from `[parent]` only.
/// The original text is returned unchanged when no such line is present.
fn remove_dotted_child_keys(text: &str, parent: &str, child: &str) -> String {
    let prefix = format!("{child}.");
    let mut removed = false;
    let mut out = String::new();
    let mut section = String::new();
    let ends_nl = text.ends_with('\n');
    for line in text.lines() {
        if let Some(name) = section_name(line) {
            section = name.to_string();
        } else if section.eq_ignore_ascii_case(parent)
            && line_key(line).is_some_and(|key| {
                key.len() > prefix.len() && key[..prefix.len()].eq_ignore_ascii_case(&prefix)
            })
        {
            removed = true;
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    if !removed {
        return text.to_string();
    }
    if !ends_nl && out.ends_with('\n') {
        out.pop();
    }
    out
}

fn insert_missing_keys(text: &str, missing: &[(String, toml::Value)]) -> String {
    let mut text = text.to_string();
    for (path, value) in missing {
        let Some(rendered) = format_toml_value(value) else {
            continue;
        };
        let (section, key) = match path.rfind('.') {
            Some(split) => (Some(&path[..split]), &path[split + 1..]),
            None => (None, path.as_str()),
        };
        text = match section {
            Some(section) => insert_key_in_section(&text, section, key, &rendered),
            None => {
                if !text.ends_with('\n') {
                    text.push('\n');
                }
                format!("{text}{key} = {rendered}\n")
            }
        };
    }
    text
}

fn format_toml_value(value: &toml::Value) -> Option<String> {
    let mut table = toml::Table::new();
    table.insert("v".into(), value.clone());
    let text = toml::to_string(&table).ok()?;
    let line = text.lines().next()?.trim();
    line.strip_prefix("v = ").map(str::to_string)
}

fn section_name(line: &str) -> Option<&str> {
    let inner = line.trim().strip_prefix('[')?.strip_suffix(']')?.trim();
    if inner.is_empty() || inner.contains('[') || inner.contains(']') {
        None
    } else {
        Some(inner)
    }
}

fn line_key(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let head = trimmed.split('=').next()?.trim();
    if head.is_empty() || head.starts_with('[') {
        None
    } else {
        Some(head)
    }
}

fn insert_key_in_section(text: &str, section: &str, key: &str, rendered: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let header_at = lines
        .iter()
        .position(|line| section_name(line).is_some_and(|name| name.eq_ignore_ascii_case(section)));
    let Some(start) = header_at else {
        // A missing `[session.chrome]` becomes its own section. Folding the
        // keys in as `chrome.qrg_mhz` under `[session]` leaves the default in
        // place when a later save writes `[session.chrome]`, and TOML then
        // rejects the file.
        let mut out = text.to_string();
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push('\n');
        out.push_str(&format!("[{section}]\n{key} = {rendered}\n"));
        return out;
    };
    let end = lines
        .iter()
        .enumerate()
        .skip(start + 1)
        .find_map(|(index, line)| section_name(line).map(|_| index))
        .unwrap_or(lines.len());
    if lines[start + 1..end]
        .iter()
        .any(|line| line_key(line).is_some_and(|have| have.eq_ignore_ascii_case(key)))
    {
        return text.to_string();
    }
    let mut out = String::new();
    for (index, line) in lines.iter().enumerate() {
        if index == end {
            out.push_str(&format!("{key} = {rendered}\n"));
        }
        out.push_str(line);
        out.push('\n');
    }
    if end == lines.len() {
        out.push_str(&format!("{key} = {rendered}\n"));
    }
    out
}

// ---------------------------------------------------------------------------
// Legacy parsing helpers
// ---------------------------------------------------------------------------

fn anchor_to(base: &Path, path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        path
    } else {
        base.join(path)
    }
}

fn strip_legacy_comment(line: &str) -> &str {
    match line.find(';') {
        Some(idx) => &line[..idx],
        None => line,
    }
}

fn split_legacy_kv(line: &str) -> Option<(&str, &str)> {
    let eq = line.find('=')?;
    Some((line[..eq].trim(), line[eq + 1..].trim()))
}

fn split_csv(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn parse_boolish(value: &str) -> bool {
    matches!(
        value.to_ascii_uppercase().as_str(),
        "1" | "ON" | "YES" | "TRUE" | "ENABLE" | "ENABLED"
    )
}

fn parse_u32(value: &str, key: &str) -> Result<u32, String> {
    value
        .trim()
        .parse::<u32>()
        .map_err(|e| format!("{key}: cannot parse `{value}` as u32 ({e})"))
}

fn parse_on_off(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "on" | "1" | "true" | "yes"
    )
}

fn parse_i32(value: &str, key: &str) -> Result<i32, String> {
    value
        .trim()
        .parse::<i32>()
        .map_err(|e| format!("{key}: cannot parse `{value}` as i32 ({e})"))
}

fn parse_hex_or_dec(value: &str) -> Result<u32, String> {
    let v = value.trim();
    if let Some(hex) = v
        .strip_prefix("$")
        .or_else(|| v.strip_prefix("0x"))
        .or_else(|| v.strip_prefix("0X"))
    {
        u32::from_str_radix(hex, 16).map_err(|e| format!("SERPORT: invalid hex `{v}` ({e})"))
    } else {
        parse_u32(v, "SERPORT")
    }
}

fn parse_u32_list(value: &str, key: &str) -> Result<Vec<u32>, String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| parse_u32(s, key))
        .collect()
}

fn parse_u8_list(value: &str, key: &str) -> Result<Vec<u8>, String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            s.parse::<u8>()
                .map_err(|e| format!("{key}: cannot parse `{s}` as u8 ({e})"))
        })
        .collect()
}
