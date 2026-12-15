//! fastpets configuration: load/save `config.toml` (plan 01).
//!
//! Rules (plan 01, "Config file"):
//! - Missing file → create with defaults (token generated; window position
//!   unset → default placement happens later, in the render crate).
//! - Unknown keys → warn (collected in [`LoadedConfig::warnings`]) and
//!   ignore, for forward compatibility.
//! - Malformed TOML → fail with a message naming the file and the parse
//!   error (see [`ConfigError`], which always carries the file path).
//! - Saves are atomic: write `<file>.tmp`, then rename over the target.
//!
//! `fastpets-state` / `fastpets-pet` never read config; the bin translates
//! a [`Config`] into constructor arguments.

use std::ffi::OsString;
use std::fmt;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Default TCP port. One above the openpets remote listener (18420) so a
/// fastpets instance runs alongside a live openpets app without a bind
/// conflict (decided 2026-11-02 — the 18420 match assumed replacement, not
/// coexistence, and broke first boot on machines with openpets running).
pub const DEFAULT_PORT: u16 = 18421;

/// Header written above saved configs.
const FILE_HEADER: &str = "# Written by fastpets on first run; safe to hand-edit.\n";

/// Known top-level config keys (forward-compat: everything else warns).
const KNOWN_TOP_LEVEL: &[&str] = &[
    "bind",
    "port",
    "token",
    "pet",
    "window",
    "log",
    "caffeinate",
    "service_logs",
];
/// Known keys under `[pet]`.
const KNOWN_PET: &[&str] = &["id", "scale", "flip_x", "reduced_motion"];
/// Known keys under `[window]`.
const KNOWN_WINDOW: &[&str] = &["x", "y", "click_through"];
/// Known keys under `[log]`.
const KNOWN_LOG: &[&str] = &["level"];
/// Known keys under `[caffeinate]` (plan 10).
const KNOWN_CAFFEINATE: &[&str] = &["enabled"];
/// Known keys under `[service_logs]` (plan 12).
const KNOWN_SERVICE_LOGS: &[&str] = &["dir"];

/// A config error. Every error names the config file it came from so the
/// user knows which file to fix.
#[derive(Debug)]
pub struct ConfigError {
    path: PathBuf,
    message: String,
}

impl ConfigError {
    fn new(path: &Path, message: impl fmt::Display) -> Self {
        Self {
            path: path.to_path_buf(),
            message: message.to_string(),
        }
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path.display(), self.message)
    }
}

impl std::error::Error for ConfigError {}

/// The result of [`load`]: the parsed config plus load metadata.
#[derive(Debug)]
pub struct LoadedConfig {
    pub config: Config,
    /// True when no file existed and defaults (with a fresh token) were
    /// written to `path`.
    pub created: bool,
    /// Non-fatal warnings (e.g. unknown keys) for the caller to log.
    pub warnings: Vec<String>,
}

/// Top-level config file contents. Missing fields fall back to defaults so
/// hand-edited partial files still load; unknown keys only warn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub bind: IpAddr,
    pub port: u16,
    /// API auth token; absent until generated (43..=256 chars of
    /// `[A-Za-z0-9_-]` once present). See plan 04.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    pub pet: PetConfig,
    pub window: WindowConfig,
    pub log: LogConfig,
    /// The whole section is omitted while at the default (off) — no
    /// empty `[caffeinate]` header in a default save.
    #[serde(default, skip_serializing_if = "CaffeinateConfig::is_default")]
    pub caffeinate: CaffeinateConfig,
    /// The section is omitted from a saved config while `dir` is not set
    /// (plan 12) — the default directory is computed, not stored.
    #[serde(default, skip_serializing_if = "ServiceLogsConfig::is_default")]
    pub service_logs: ServiceLogsConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            bind: IpAddr::from([127, 0, 0, 1]),
            port: DEFAULT_PORT,
            token: None,
            pet: PetConfig::default(),
            window: WindowConfig::default(),
            log: LogConfig::default(),
            caffeinate: CaffeinateConfig::default(),
            service_logs: ServiceLogsConfig::default(),
        }
    }
}

impl Config {
    /// Post-parse validation for the rules serde can't express inline.
    fn validate(&self, path: &Path) -> Result<(), ConfigError> {
        if self.port == 0 {
            return Err(ConfigError::new(
                path,
                format!("invalid port {}: must be 1..=65535", self.port),
            ));
        }
        if let Some(token) = &self.token {
            let len = token.chars().count();
            let charset_ok = token
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
            if !(43..=256).contains(&len) || !charset_ok {
                return Err(ConfigError::new(
                    path,
                    "invalid token: must be 43..=256 chars of A-Za-z0-9_-",
                ));
            }
        }
        Ok(())
    }
}

/// `[pet]` section.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PetConfig {
    /// Pet id, or `"builtin"` for the bundled Hoodie Cat.
    pub id: String,
    pub scale: Scale,
    pub flip_x: bool,
    /// Freeze each sprite state on its first frame (accessibility).
    /// Absent in old configs → `false` (serde default; plan 06).
    pub reduced_motion: bool,
}

impl Default for PetConfig {
    fn default() -> Self {
        Self {
            id: "builtin".to_string(),
            scale: Scale::default(),
            flip_x: false,
            reduced_motion: false,
        }
    }
}

/// Sprite scale; one of the allowed multipliers `0.35 | 0.5 | 0.75 | 1.0 | 1.25`.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(try_from = "f32")]
pub struct Scale(f32);

impl Default for Scale {
    fn default() -> Self {
        Self(0.75)
    }
}

impl Scale {
    /// `(literal, value)` pairs; the literals are also what gets written to
    /// the file, so a saved scale reads back exactly.
    const ALLOWED: [(&str, f32); 5] = [
        ("0.35", 0.35),
        ("0.5", 0.5),
        ("0.75", 0.75),
        ("1.0", 1.0),
        ("1.25", 1.25),
    ];

    /// The scale multiplier; accessor for the pet loader (plan 03 onward).
    #[allow(dead_code)] // not consumed anywhere until plan 03
    pub fn get(self) -> f32 {
        self.0
    }
}

impl TryFrom<f32> for Scale {
    type Error = String;

    fn try_from(value: f32) -> Result<Self, Self::Error> {
        if Self::ALLOWED.iter().any(|(_, v)| *v == value) {
            Ok(Self(value))
        } else {
            Err(format!(
                "invalid scale {value}: pet.scale must be one of 0.35 | 0.5 | 0.75 | 1.0 | 1.25"
            ))
        }
    }
}

impl Serialize for Scale {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        // Serialize the canonical decimal literal (as f64) instead of
        // widening the f32 — avoids writing `0.3499999940395355` for 0.35.
        let (literal, _) = Self::ALLOWED
            .iter()
            .find(|(_, v)| *v == self.0)
            .expect("Scale only holds allowed values");
        let canonical: f64 = literal.parse().expect("scale literal parses as f64");
        serializer.serialize_f64(canonical)
    }
}

/// `[window]` section: bottom-center anchor of the sprite in logical
/// points, written by the app on move/quit. `None` = unset → default
/// placement later (clamped to a connected display on startup).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f32>,
    /// Click-through dragging (plan 08): only opaque sprite pixels
    /// (plus the pill/bubble rects) grab the mouse; transparent regions
    /// pass clicks to the windows below. Absent in old configs → `true`
    /// (serde default below, NOT the derived `bool` default).
    #[serde(
        default = "window_click_through_default",
        skip_serializing_if = "is_true"
    )]
    pub click_through: bool,
}

/// Serde default for [`WindowConfig::click_through`] (see field docs).
fn window_click_through_default() -> bool {
    true
}

/// `skip_serializing_if` helper: omit the key while at its default.
fn is_true(value: &bool) -> bool {
    *value
}

/// `skip_serializing_if` helper: omit the key while at its default
/// (plan 10's caffeinate toggle defaults false).
fn is_false(value: &bool) -> bool {
    !*value
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            x: None,
            y: None,
            click_through: true,
        }
    }
}

/// `[caffeinate]` section (plan 10): sleep prevention while work is in
/// progress — one `caffeinate -ids` child while at least one session
/// runs (or, before any session report, a work-like persistent
/// reaction), 60 s grace, toggleable from the status menu. The section
/// is omitted entirely while at the default (`false`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CaffeinateConfig {
    /// Absent in old configs → `false` (serde default; the feature is
    /// opt-in). The menu checkbox persists every flip here.
    #[serde(skip_serializing_if = "is_false")]
    pub enabled: bool,
}

impl CaffeinateConfig {
    /// `skip_serializing_if` helper for the whole section: omitted while
    /// at the default (off).
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// `[service_logs]` section (plan 12): where the `logs.append` method
/// stores one file per service. Absent in old configs → the platform
/// default ([`default_service_logs_dir`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServiceLogsConfig {
    /// The directory of the `<service>.log` files. `None` (and omitted
    /// from the file) = the platform data directory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dir: Option<PathBuf>,
}

impl ServiceLogsConfig {
    /// `skip_serializing_if` helper for the whole section: omitted while
    /// `dir` is not set.
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Default directory of the service log files (plan 12):
/// `<data dir>/fastpets/service-logs` (`~/.local/share/fastpets/
/// service-logs` on Linux, `~/Library/Application Support/fastpets/
/// service-logs` on macOS). `None` when the platform has no data
/// directory — the config key `service_logs.dir` is then required.
pub fn default_service_logs_dir() -> Option<PathBuf> {
    dirs::data_local_dir().map(|dir| dir.join("fastpets").join("service-logs"))
}

/// `[log]` section.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LogConfig {
    pub level: LogLevel,
}

/// Log level: `error | warn | info | debug` (TOML: lowercase).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Error,
    Warn,
    #[default]
    Info,
    Debug,
}

impl fmt::Display for LogLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            LogLevel::Error => "error",
            LogLevel::Warn => "warn",
            LogLevel::Info => "info",
            LogLevel::Debug => "debug",
        };
        f.write_str(name)
    }
}

/// Default config path: `<config dir>/fastpets/config.toml`
/// (`~/.config/fastpets/config.toml` on Linux,
/// `~/Library/Application Support/fastpets/config.toml` on macOS).
pub fn default_path() -> Option<PathBuf> {
    dirs::config_dir().map(|dir| dir.join("fastpets").join("config.toml"))
}

/// Load the config at `path`. Missing file → create defaults (with a
/// freshly generated token) and save atomically; malformed file → error
/// naming `path` and the parse error; unknown keys → warnings.
pub fn load(path: &Path) -> Result<LoadedConfig, ConfigError> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let config = Config {
                token: Some(generate_token(path)?),
                ..Config::default()
            };
            save(path, &config)?;
            return Ok(LoadedConfig {
                config,
                created: true,
                warnings: Vec::new(),
            });
        }
        Err(err) => return Err(ConfigError::new(path, format!("cannot read config: {err}"))),
    };

    let warnings = check_unknown_keys(&text, path)?;
    let config: Config = toml::from_str(&text)
        .map_err(|err| ConfigError::new(path, format!("invalid config: {err}")))?;
    config.validate(path)?;
    Ok(LoadedConfig {
        config,
        created: false,
        warnings,
    })
}

/// Save the config atomically: write `<file>.tmp`, then rename over
/// `path`. Parent directories are created if missing.
pub fn save(path: &Path, config: &Config) -> Result<(), ConfigError> {
    let body = toml::to_string_pretty(config)
        .map_err(|err| ConfigError::new(path, format!("cannot serialize config: {err}")))?;
    if let Some(dir) = path.parent()
        && !dir.as_os_str().is_empty()
    {
        std::fs::create_dir_all(dir)
            .map_err(|err| ConfigError::new(path, format!("cannot create config dir: {err}")))?;
    }
    let tmp = tmp_sibling(path);
    std::fs::write(&tmp, format!("{FILE_HEADER}{body}"))
        .map_err(|err| ConfigError::new(path, format!("cannot write {}: {err}", tmp.display())))?;
    std::fs::rename(&tmp, path).map_err(|err| {
        ConfigError::new(
            path,
            format!("cannot rename {} into place: {err}", tmp.display()),
        )
    })?;
    Ok(())
}

/// `config.toml` → `config.toml.tmp`.
fn tmp_sibling(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map_or_else(|| OsString::from("config.toml"), OsString::from);
    name.push(".tmp");
    path.with_file_name(name)
}

/// Generate a fresh 43-char base64url token from 32 random bytes.
pub fn generate_token(path: &Path) -> Result<String, ConfigError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|err| {
        ConfigError::new(
            path,
            format!("cannot generate token (system randomness unavailable): {err}"),
        )
    })?;
    Ok(base64url_nopad(&bytes))
}

/// Standard base64url alphabet (`A-Za-z0-9-_`), no padding. Implemented
/// here to keep dependencies lean.
const B64URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn base64url_nopad(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(chunk.get(1).copied().unwrap_or(0)) << 8)
            | u32::from(chunk.get(2).copied().unwrap_or(0));
        out.push(B64URL_ALPHABET[(n >> 18) as usize & 0x3f] as char);
        out.push(B64URL_ALPHABET[(n >> 12) as usize & 0x3f] as char);
        if chunk.len() > 1 {
            out.push(B64URL_ALPHABET[(n >> 6) as usize & 0x3f] as char);
        }
        if chunk.len() > 2 {
            out.push(B64URL_ALPHABET[n as usize & 0x3f] as char);
        }
    }
    out
}

/// Walk a parsed TOML document against the known-key schema and collect a
/// warning per unknown key. Keys that are known are left for serde to
/// deserialize (and complain about, if their values are wrong).
fn check_unknown_keys(text: &str, path: &Path) -> Result<Vec<String>, ConfigError> {
    let root: toml::Value = toml::from_str(text)
        .map_err(|err| ConfigError::new(path, format!("invalid config: {err}")))?;
    let mut warnings = Vec::new();
    let Some(table) = root.as_table() else {
        return Err(ConfigError::new(
            path,
            "invalid config: top level must be a table of settings",
        ));
    };
    for (key, value) in table {
        match key.as_str() {
            "pet" => check_section(path, "pet", value, KNOWN_PET, &mut warnings),
            "window" => check_section(path, "window", value, KNOWN_WINDOW, &mut warnings),
            "log" => check_section(path, "log", value, KNOWN_LOG, &mut warnings),
            "caffeinate" => {
                check_section(path, "caffeinate", value, KNOWN_CAFFEINATE, &mut warnings)
            }
            "service_logs" => check_section(
                path,
                "service_logs",
                value,
                KNOWN_SERVICE_LOGS,
                &mut warnings,
            ),
            known if KNOWN_TOP_LEVEL.contains(&known) => {}
            unknown => warnings.push(format!(
                "{}: unknown key `{unknown}` ignored",
                path.display()
            )),
        }
    }
    Ok(warnings)
}

fn check_section(
    path: &Path,
    section: &str,
    value: &toml::Value,
    known: &[&str],
    warnings: &mut Vec<String>,
) {
    if let Some(table) = value.as_table() {
        for key in table.keys() {
            if !known.contains(&key.as_str()) {
                warnings.push(format!(
                    "{}: unknown key `{section}.{key}` ignored",
                    path.display()
                ));
            }
        }
    }
    // Non-table values fail deserialization with a proper error instead.
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr};
    use tempfile::TempDir;

    fn config_path(dir: &TempDir) -> PathBuf {
        let path = dir.path().join("fastpets").join("config.toml");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        path
    }

    #[test]
    fn defaults_match_the_plan_example() {
        let config = Config::default();
        assert_eq!(config.bind, IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)));
        assert_eq!(config.port, 18421);
        assert_eq!(config.token, None);
        assert_eq!(config.pet.id, "builtin");
        assert_eq!(config.pet.scale.get(), 0.75);
        assert!(!config.pet.flip_x);
        assert!(!config.pet.reduced_motion);
        assert_eq!(
            config.window,
            WindowConfig {
                x: None,
                y: None,
                click_through: true,
            }
        );
        assert_eq!(config.log.level, LogLevel::Info);
        assert_eq!(config.caffeinate, CaffeinateConfig { enabled: false });
        assert_eq!(config.service_logs, ServiceLogsConfig { dir: None });
    }

    #[test]
    fn missing_file_is_created_with_defaults_and_token() {
        let dir = TempDir::new().unwrap();
        let path = config_path(&dir);

        let loaded = load(&path).unwrap();
        assert!(loaded.created);
        assert!(loaded.warnings.is_empty());
        assert!(path.is_file());
        let token = loaded
            .config
            .token
            .clone()
            .expect("token generated on creation");
        assert_eq!(token.chars().count(), 43);
        assert!(
            token
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        );
        assert_eq!(
            loaded.config,
            Config {
                token: Some(token),
                ..Config::default()
            }
        );

        // Second load: no longer created, same content.
        let again = load(&path).unwrap();
        assert!(!again.created);
        assert_eq!(again.config, loaded.config);
    }

    #[test]
    fn round_trip_save_then_load_is_equal() {
        let dir = TempDir::new().unwrap();
        let path = config_path(&dir);
        let config = Config {
            bind: "::1".parse().unwrap(),
            port: 12345,
            token: Some("A".repeat(43)),
            pet: PetConfig {
                id: "hoodie-cat".to_string(),
                scale: Scale::try_from(1.25f32).unwrap(),
                flip_x: true,
                reduced_motion: true,
            },
            window: WindowConfig {
                x: Some(1500.0),
                y: Some(1400.0),
                click_through: false, // non-default: must round-trip
            },
            log: LogConfig {
                level: LogLevel::Debug,
            },
            caffeinate: CaffeinateConfig {
                enabled: true, // non-default: must round-trip
            },
            service_logs: ServiceLogsConfig {
                dir: Some("/tmp/fastpets-logs".into()), // non-default: must round-trip
            },
        };
        save(&path, &config).unwrap();

        let loaded = load(&path).unwrap();
        assert!(!loaded.created);
        assert!(loaded.warnings.is_empty());
        assert_eq!(loaded.config, config);
    }

    #[test]
    fn service_logs_default_dir_is_omitted_and_old_configs_do_not_warn() {
        // A pre-plan-12 config (no [service_logs] section) must load with
        // the default directory and must not warn.
        let dir = TempDir::new().unwrap();
        let path = config_path(&dir);
        std::fs::write(&path, "[window]\nx = 100.0\ny = 200.0\n").unwrap();
        let loaded = load(&path).unwrap();
        assert!(loaded.warnings.is_empty(), "known section must not warn");
        assert_eq!(loaded.config.service_logs, ServiceLogsConfig { dir: None });

        // The default is not written at all — no empty [service_logs]
        // section in a default save.
        save(&path, &Config::default()).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            !text.contains("service_logs"),
            "default should not be written: {text}"
        );

        // A configured directory round-trips and does not warn.
        let dir = TempDir::new().unwrap();
        let path = config_path(&dir);
        std::fs::write(&path, "[service_logs]\ndir = \"/var/log/fastpets\"\n").unwrap();
        let loaded = load(&path).unwrap();
        assert!(loaded.warnings.is_empty(), "known key must not warn");
        assert_eq!(
            loaded.config.service_logs.dir.as_deref(),
            Some(Path::new("/var/log/fastpets"))
        );

        // Unknown keys under [service_logs] warn (the known-key lists).
        std::fs::write(
            &path,
            "[service_logs]\ndir = \"/var/log/fastpets\"\nretention_days = 7\n",
        )
        .unwrap();
        let loaded = load(&path).unwrap();
        assert!(
            loaded
                .warnings
                .iter()
                .any(|w| w.contains("`service_logs.retention_days`")),
            "warnings: {:?}",
            loaded.warnings
        );
        assert!(
            loaded.config.service_logs.dir.is_some(),
            "known key still loads"
        );
    }

    #[test]
    fn default_service_logs_dir_lives_under_the_data_dir() {
        // `<data dir>/fastpets/service-logs`, the config directory's
        // sibling on macOS (`~/Library/Application Support/`).
        match (dirs::data_local_dir(), default_service_logs_dir()) {
            (Some(data), Some(path)) => {
                assert!(path.starts_with(data), "unexpected path: {path:?}");
                assert!(
                    path.ends_with("fastpets/service-logs"),
                    "unexpected path: {path:?}"
                );
            }
            (None, None) => {}
            _ => panic!("the default must exist exactly when the platform has a data dir"),
        }
    }

    #[test]
    fn saved_scale_uses_canonical_literals() {
        // f32 0.35 naively widened to f64 would write 0.3499999940395355.
        let dir = TempDir::new().unwrap();
        let path = config_path(&dir);
        save(
            &path,
            &Config {
                pet: PetConfig {
                    scale: Scale::try_from(0.35f32).unwrap(),
                    ..PetConfig::default()
                },
                ..Config::default()
            },
        )
        .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("scale = 0.35"),
            "scale literal not canonical: {text}"
        );
        assert!(
            !text.contains("0.34999"),
            "scale written as widened f32: {text}"
        );
    }

    #[test]
    fn unknown_keys_warn_but_still_load() {
        let dir = TempDir::new().unwrap();
        let path = config_path(&dir);
        std::fs::write(
            &path,
            "port = 9999\nfuture_key = true\n[pet]\nid = \"cat\"\nextra = 1\n[window]\nz = 3.0\n[log]\nlevel = \"debug\"\n",
        )
        .unwrap();

        let loaded = load(&path).unwrap();
        assert!(!loaded.created);
        assert_eq!(loaded.config.port, 9999);
        assert_eq!(loaded.config.pet.id, "cat");
        assert_eq!(loaded.config.log.level, LogLevel::Debug);
        assert_eq!(loaded.warnings.len(), 3, "warnings: {:?}", loaded.warnings);
        assert!(loaded.warnings.iter().any(|w| w.contains("`future_key`")));
        assert!(loaded.warnings.iter().any(|w| w.contains("`pet.extra`")));
        assert!(loaded.warnings.iter().any(|w| w.contains("`window.z`")));
    }

    #[test]
    fn reduced_motion_defaults_false_in_old_configs() {
        // A plan-01-era config (no reduced_motion key) must load unchanged.
        let dir = TempDir::new().unwrap();
        let path = config_path(&dir);
        std::fs::write(
            &path,
            "[pet]\nid = \"builtin\"\nscale = 0.75\nflip_x = false\n",
        )
        .unwrap();
        let loaded = load(&path).unwrap();
        assert!(loaded.warnings.is_empty(), "known key must not warn");
        assert!(!loaded.config.pet.reduced_motion);

        // Round-trips as a known key.
        save(
            &path,
            &Config {
                pet: PetConfig {
                    reduced_motion: true,
                    ..PetConfig::default()
                },
                ..Config::default()
            },
        )
        .unwrap();
        let loaded = load(&path).unwrap();
        assert!(loaded.warnings.is_empty());
        assert!(loaded.config.pet.reduced_motion);
    }

    #[test]
    fn click_through_defaults_true_in_old_configs() {
        // A pre-plan-08 config (no click_through key) must load as ON —
        // the new behavior is the fix, the kill-switch is opt-out.
        let dir = TempDir::new().unwrap();
        let path = config_path(&dir);
        std::fs::write(&path, "[window]\nx = 100.0\ny = 200.0\n").unwrap();
        let loaded = load(&path).unwrap();
        assert!(loaded.warnings.is_empty(), "known key must not warn");
        assert!(loaded.config.window.click_through);

        // Opt-out round-trips: `false` is written and read back; `true`
        // (the default) is omitted from the file.
        save(
            &path,
            &Config {
                window: WindowConfig {
                    click_through: false,
                    ..WindowConfig::default()
                },
                ..Config::default()
            },
        )
        .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("click_through = false"),
            "opt-out missing: {text}"
        );
        let loaded = load(&path).unwrap();
        assert!(!loaded.config.window.click_through);

        save(&path, &Config::default()).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            !text.contains("click_through"),
            "default true should not be written: {text}"
        );
        let loaded = load(&path).unwrap();
        assert!(loaded.config.window.click_through);
    }

    #[test]
    fn caffeinate_defaults_false_in_old_configs() {
        // A pre-plan-10 config (no [caffeinate] section) must load with
        // the toggle off and must not warn.
        let dir = TempDir::new().unwrap();
        let path = config_path(&dir);
        std::fs::write(&path, "[window]\nx = 100.0\ny = 200.0\n").unwrap();
        let loaded = load(&path).unwrap();
        assert!(loaded.warnings.is_empty(), "known section must not warn");
        assert!(!loaded.config.caffeinate.enabled);

        // Opt-in round-trips: `true` is written and read back.
        save(
            &path,
            &Config {
                caffeinate: CaffeinateConfig { enabled: true },
                ..Config::default()
            },
        )
        .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("[caffeinate]\nenabled = true"),
            "opt-in missing: {text}"
        );
        let loaded = load(&path).unwrap();
        assert!(loaded.config.caffeinate.enabled);

        // The default is not written at all — no empty [caffeinate]
        // section in a default save.
        save(&path, &Config::default()).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            !text.contains("caffeinate"),
            "default false should not be written: {text}"
        );
        let loaded = load(&path).unwrap();
        assert!(!loaded.config.caffeinate.enabled);

        // Unknown keys under [caffeinate] warn (the known-key lists).
        std::fs::write(&path, "[caffeinate]\nenabled = true\ngrace_s = 30\n").unwrap();
        let loaded = load(&path).unwrap();
        assert!(
            loaded
                .warnings
                .iter()
                .any(|w| w.contains("`caffeinate.grace_s`")),
            "warnings: {:?}",
            loaded.warnings
        );
        assert!(loaded.config.caffeinate.enabled, "known key still loads");
    }

    #[test]
    fn malformed_toml_error_names_file_and_parse_error() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("bad.toml");
        std::fs::write(&path, "this is not toml [").unwrap();

        let err = load(&path).unwrap_err();
        let message = err.to_string();
        assert!(
            message.contains("bad.toml"),
            "error must name the file: {message}"
        );
        assert!(
            message.contains("invalid config"),
            "error must say it is invalid: {message}"
        );
        assert!(message.len() > "bad.toml: invalid config: ".len());
    }

    #[test]
    fn save_is_atomic_no_tmp_left_behind() {
        let dir = TempDir::new().unwrap();
        let path = config_path(&dir);
        save(&path, &Config::default()).unwrap();
        save(
            &path,
            &Config {
                port: 777,
                ..Config::default()
            },
        )
        .unwrap();

        let entries: Vec<_> = std::fs::read_dir(dir.path().join("fastpets"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            entries,
            vec!["config.toml".to_string()],
            "leftover tmp files"
        );

        let loaded = load(&path).unwrap();
        assert_eq!(loaded.config.port, 777);
    }

    #[test]
    fn bad_scale_is_rejected_with_file_name() {
        let dir = TempDir::new().unwrap();
        let path = config_path(&dir);
        std::fs::write(&path, "[pet]\nscale = 0.6\n").unwrap();

        let err = load(&path).unwrap_err();
        let message = err.to_string();
        assert!(
            message.contains("config.toml"),
            "error must name the file: {message}"
        );
        assert!(
            message.contains("scale"),
            "error must mention scale: {message}"
        );
    }

    #[test]
    fn port_zero_is_rejected() {
        let dir = TempDir::new().unwrap();
        let path = config_path(&dir);
        std::fs::write(&path, "port = 0\n").unwrap();
        let err = load(&path).unwrap_err();
        assert!(
            err.to_string().contains("port"),
            "error must mention port: {err}"
        );
    }

    #[test]
    fn short_token_is_rejected() {
        let dir = TempDir::new().unwrap();
        let path = config_path(&dir);
        std::fs::write(&path, "token = \"short\"\n").unwrap();
        let err = load(&path).unwrap_err();
        assert!(
            err.to_string().contains("token"),
            "error must mention token: {err}"
        );
    }

    #[test]
    fn valid_token_of_43_chars_is_accepted() {
        let dir = TempDir::new().unwrap();
        let path = config_path(&dir);
        let token = format!("{}{}", "abcDEF012-_".repeat(3), "abcDEF012-");
        assert_eq!(token.chars().count(), 43);
        std::fs::write(&path, format!("token = \"{token}\"\n")).unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!(loaded.config.token.as_deref(), Some(token.as_str()));
    }

    #[test]
    fn base64url_known_vectors() {
        assert_eq!(base64url_nopad(b"f"), "Zg");
        assert_eq!(base64url_nopad(b"fo"), "Zm8");
        assert_eq!(base64url_nopad(b"foo"), "Zm9v");
        assert_eq!(base64url_nopad(b"foob"), "Zm9vYg");
        assert_eq!(base64url_nopad(b"fooba"), "Zm9vYmE");
        assert_eq!(base64url_nopad(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64url_nopad(&[0xff, 0xff, 0xff]), "____"); // alphabet tail: -_
        assert_eq!(base64url_nopad(&[0xff, 0xef, 0xbf]), "_--_");
        // 32 bytes -> 43 chars, no padding.
        assert_eq!(base64url_nopad(&[0u8; 32]), "A".repeat(43));
    }

    #[test]
    fn generated_tokens_are_43_chars_and_unique() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("x.toml");
        let a = generate_token(&path).unwrap();
        let b = generate_token(&path).unwrap();
        assert_eq!(a.chars().count(), 43);
        assert_eq!(b.chars().count(), 43);
        assert_ne!(a, b);
        for token in [a, b] {
            assert!(
                token
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            );
        }
    }

    #[test]
    fn default_path_lives_under_config_dir() {
        let path = default_path().expect("config_dir is available on this platform");
        assert!(
            path.ends_with("fastpets/config.toml"),
            "unexpected path: {path:?}"
        );
        assert!(path.starts_with(dirs::config_dir().unwrap()));
    }
}
