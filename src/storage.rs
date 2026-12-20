use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};

use crate::protocol::{HistoryPoint, TempUnit};

pub const APP_DIR_NAME: &str = "h5075-monitor";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeMode {
    pub fn as_index(self) -> u32 {
        match self {
            ThemeMode::System => 0,
            ThemeMode::Light => 1,
            ThemeMode::Dark => 2,
        }
    }

    pub fn from_index(idx: u32) -> Self {
        match idx {
            1 => ThemeMode::Light,
            2 => ThemeMode::Dark,
            _ => ThemeMode::System,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum TrayMode {
    #[default]
    Auto,
    LabelAndIcon,
    CompactBadge,
}

impl TrayMode {
    pub fn as_index(self) -> u32 {
        match self {
            TrayMode::Auto => 0,
            TrayMode::LabelAndIcon => 1,
            TrayMode::CompactBadge => 2,
        }
    }

    pub fn from_index(idx: u32) -> Self {
        match idx {
            1 => TrayMode::LabelAndIcon,
            2 => TrayMode::CompactBadge,
            _ => TrayMode::Auto,
        }
    }

    pub fn should_draw_badge(self) -> bool {
        match self {
            TrayMode::CompactBadge => true,
            TrayMode::LabelAndIcon => false,
            TrayMode::Auto => !desktop_prefers_ayatana_label(),
        }
    }
}

pub fn desktop_prefers_ayatana_label() -> bool {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .to_lowercase();
    let session = std::env::var("DESKTOP_SESSION")
        .unwrap_or_default()
        .to_lowercase();
    let combined = format!("{desktop} {session}");
    // Ubuntu GNOME (ubuntu-appindicators), XFCE, MATE, Unity, Budgie, Cinnamon
    // render XAyatanaLabel natively next to the tray icon.
    // KDE Plasma, LXQt, Hyprland/Sway generally ignore XAyatanaLabel, so a badge icon shines there.
    !(combined.contains("kde")
        || combined.contains("plasma")
        || combined.contains("lxqt")
        || combined.contains("sway")
        || combined.contains("hyprland"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SecondaryMetric {
    #[default]
    Humidity,
    DewPoint,
    AbsoluteHumidity,
    Vpd,
}

impl SecondaryMetric {
    pub fn as_index(self) -> u32 {
        match self {
            SecondaryMetric::Humidity => 0,
            SecondaryMetric::DewPoint => 1,
            SecondaryMetric::AbsoluteHumidity => 2,
            SecondaryMetric::Vpd => 3,
        }
    }

    pub fn from_index(idx: u32) -> Self {
        match idx {
            1 => SecondaryMetric::DewPoint,
            2 => SecondaryMetric::AbsoluteHumidity,
            3 => SecondaryMetric::Vpd,
            _ => SecondaryMetric::Humidity,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            SecondaryMetric::Humidity => "Relative humidity",
            SecondaryMetric::DewPoint => "Dew point",
            SecondaryMetric::AbsoluteHumidity => "Absolute humidity",
            SecondaryMetric::Vpd => "Vapor pressure deficit",
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeviceMetadata {
    pub name: Option<String>,
    pub hardware_version: Option<String>,
    pub firmware_version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    #[serde(default)]
    pub temp_unit: TempUnit,
    #[serde(default)]
    pub theme_mode: ThemeMode,
    #[serde(default)]
    pub tray_mode: TrayMode,
    #[serde(default = "default_true")]
    pub close_to_tray: bool,
    #[serde(default)]
    pub preferred_address: Option<String>,
    #[serde(default)]
    pub chart_range_hours: Option<u32>,
    #[serde(default)]
    pub secondary_metric: SecondaryMetric,
    #[serde(default = "default_sync_minutes")]
    pub sync_minutes: u16,
    #[serde(default)]
    pub known_devices: HashMap<String, DeviceMetadata>,
}

fn default_true() -> bool {
    true
}

fn default_sync_minutes() -> u16 {
    crate::protocol::MAX_HISTORY_MINUTES
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            temp_unit: TempUnit::Celsius,
            theme_mode: ThemeMode::System,
            tray_mode: TrayMode::Auto,
            close_to_tray: true,
            preferred_address: None,
            chart_range_hours: None,
            secondary_metric: SecondaryMetric::Humidity,
            sync_minutes: crate::protocol::MAX_HISTORY_MINUTES,
            known_devices: HashMap::new(),
        }
    }
}

pub fn config_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME") {
        PathBuf::from(dir).join(APP_DIR_NAME)
    } else if let Some(home) = std::env::var_os("HOME") {
        PathBuf::from(home).join(".config").join(APP_DIR_NAME)
    } else {
        PathBuf::from("/tmp").join(APP_DIR_NAME)
    }
}

pub fn data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_DATA_HOME") {
        PathBuf::from(dir).join(APP_DIR_NAME)
    } else if let Some(home) = std::env::var_os("HOME") {
        PathBuf::from(home)
            .join(".local")
            .join("share")
            .join(APP_DIR_NAME)
    } else {
        PathBuf::from("/tmp").join(APP_DIR_NAME)
    }
}

pub fn settings_path() -> PathBuf {
    config_dir().join("settings.json")
}

pub fn autostart_desktop_path() -> PathBuf {
    let base = if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME") {
        PathBuf::from(dir)
    } else if let Some(home) = std::env::var_os("HOME") {
        PathBuf::from(home).join(".config")
    } else {
        PathBuf::from("/tmp")
    };
    base.join("autostart")
        .join("io.github.h5075.Monitor.desktop")
}

pub fn is_autostart_enabled() -> bool {
    autostart_desktop_path().exists()
}

pub fn set_autostart_enabled(enabled: bool) -> Result<()> {
    let path = autostart_desktop_path();
    if enabled {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| {
                format!("Failed to create autostart dir {}", parent.display())
            })?;
        }
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("h5075-monitor"));
        let entry = format!(
            "[Desktop Entry]\n\
             Type=Application\n\
             Name=H5075 Monitor\n\
             GenericName=BLE Thermometer & Hygrometer\n\
             Comment=Monitor Govee H5075 sensors in the system tray and plot timestamped history\n\
             Exec={} --minimized\n\
             Icon=io.github.h5075.Monitor\n\
             Terminal=false\n\
             Categories=Utility;Monitor;GTK;\n\
             StartupNotify=false\n\
             X-GNOME-Autostart-enabled=true\n",
            exe.display()
        );
        fs::write(&path, entry)
            .with_context(|| format!("Failed to write autostart entry {}", path.display()))?;
    } else if path.exists() {
        fs::remove_file(&path)
            .with_context(|| format!("Failed to remove autostart entry {}", path.display()))?;
    }
    Ok(())
}

pub fn history_path_for(address: &str) -> PathBuf {
    let sanitized: String = address
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_uppercase();
    let suffix = if sanitized.is_empty() {
        "default".to_string()
    } else {
        sanitized
    };
    data_dir().join(format!("history_{suffix}.csv"))
}

pub fn load_settings() -> AppSettings {
    let path = settings_path();
    match fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
        Err(_) => AppSettings::default(),
    }
}

pub fn save_settings(settings: &AppSettings) -> Result<()> {
    let dir = config_dir();
    fs::create_dir_all(&dir)
        .with_context(|| format!("Failed to create config dir {}", dir.display()))?;
    let json = serde_json::to_string_pretty(settings)?;
    fs::write(settings_path(), json)?;
    Ok(())
}

pub fn parse_timestamp_str(raw: &str) -> Option<DateTime<Utc>> {
    let s = raw.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.with_timezone(&Utc));
    }
    // Python h5075_history.py emits ISO timestamps without seconds: 2026-12-18T22:40+02:00
    if let Ok(dt) = DateTime::parse_from_str(s, "%Y-%m-%dT%H:%M%:z") {
        return Some(dt.with_timezone(&Utc));
    }
    if let Ok(dt) = DateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%:z") {
        return Some(dt.with_timezone(&Utc));
    }
    if let Ok(dt) = DateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%:z") {
        return Some(dt.with_timezone(&Utc));
    }
    None
}

pub fn load_csv(path: &Path) -> Result<Vec<HistoryPoint>> {
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(true)
        .flexible(true)
        .from_path(path)
        .with_context(|| format!("Could not open CSV file {}", path.display()))?;

    let mut points = Vec::new();
    for result in reader.records() {
        let record = result?;
        if record.len() < 4 {
            continue;
        }
        let Some(dt) = parse_timestamp_str(&record[0]) else {
            continue;
        };
        let Ok(temp_c) = record[2].trim().parse::<f64>() else {
            continue;
        };
        let Ok(humidity_pct) = record[3].trim().parse::<f64>() else {
            continue;
        };
        if !(-40.0..=100.0).contains(&temp_c) || !(0.0..=100.0).contains(&humidity_pct) {
            continue;
        }
        points.push(HistoryPoint {
            timestamp_unix: dt.timestamp(),
            temp_c,
            humidity_pct,
        });
    }

    points.sort_by_key(|p| p.timestamp_unix);
    Ok(points)
}

pub fn export_csv(path: &Path, points: &[HistoryPoint], anchor: Option<DateTime<Utc>>) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let ref_unix = anchor
        .unwrap_or_else(|| {
            points
                .last()
                .map(|p| p.utc_datetime())
                .unwrap_or_else(Utc::now)
        })
        .timestamp();

    let mut writer = csv::WriterBuilder::new()
        .has_headers(true)
        .from_path(path)
        .with_context(|| format!("Could not write CSV file {}", path.display()))?;

    writer.write_record([
        "estimated_local_time",
        "minutes_ago",
        "temperature_c",
        "relative_humidity_pct",
    ])?;

    for pt in points {
        let local_dt: DateTime<Local> = pt.local_datetime();
        let minutes_ago = ((ref_unix - pt.timestamp_unix) / 60).max(0);
        writer.write_record([
            local_dt.format("%Y-%m-%dT%H:%M%:z").to_string(),
            minutes_ago.to_string(),
            format!("{:.1}", pt.temp_c),
            format!("{:.1}", pt.humidity_pct),
        ])?;
    }
    writer.flush()?;
    Ok(())
}

/// Deduplicates by whole-minute bucket, preferring `incoming` values on collisions.
pub fn merge_history(existing: &[HistoryPoint], incoming: &[HistoryPoint]) -> Vec<HistoryPoint> {
    let mut map: BTreeMap<i64, HistoryPoint> = BTreeMap::new();
    for pt in existing {
        map.insert(pt.timestamp_unix.div_euclid(60), pt.clone());
    }
    for pt in incoming {
        map.insert(pt.timestamp_unix.div_euclid(60), pt.clone());
    }
    map.into_values().collect()
}

pub fn load_most_recent_saved_history(preferred: Option<&str>) -> Option<(String, Vec<HistoryPoint>)> {
    if let Some(addr) = preferred {
        let path = history_path_for(addr);
        if path.exists() {
            if let Ok(pts) = load_csv(&path) {
                if !pts.is_empty() {
                    return Some((addr.to_string(), pts));
                }
            }
        }
    }

    let dir = data_dir();
    let entries = fs::read_dir(&dir).ok()?;
    let mut newest: Option<(std::time::SystemTime, String, Vec<HistoryPoint>)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("csv") {
            continue;
        }
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        let Some(raw_mac) = stem.strip_prefix("history_") else {
            continue;
        };
        let address = if raw_mac.len() == 12 && raw_mac.chars().all(|c| c.is_ascii_hexdigit()) {
            raw_mac
                .as_bytes()
                .chunks(2)
                .map(|c| std::str::from_utf8(c).unwrap_or("00"))
                .collect::<Vec<_>>()
                .join(":")
        } else {
            raw_mac.to_string()
        };
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        if let Ok(pts) = load_csv(&path) {
            if pts.is_empty() {
                continue;
            }
            if newest
                .as_ref()
                .map(|(best_t, _, _)| mtime > *best_t)
                .unwrap_or(true)
            {
                newest = Some((mtime, address, pts));
            }
        }
    }
    newest.map(|(_, addr, pts)| (addr, pts))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_real_1531_row_csv() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample_1531pt.csv");
        let pts = load_csv(&path).unwrap();
        assert_eq!(pts.len(), 1531);
        let t_min = pts.iter().map(|p| p.temp_c).fold(f64::INFINITY, f64::min);
        let t_max = pts
            .iter()
            .map(|p| p.temp_c)
            .fold(f64::NEG_INFINITY, f64::max);
        let t_mean = pts.iter().map(|p| p.temp_c).sum::<f64>() / pts.len() as f64;
        assert!((t_min - 14.2).abs() < 1e-6);
        assert!((t_max - 31.6).abs() < 1e-6);
        assert!((t_mean - 19.4).abs() < 0.1);
    }

    #[test]
    fn merge_deduplicates_by_minute_preferring_incoming() {
        let a = vec![HistoryPoint {
            timestamp_unix: 1_700_000_040,
            temp_c: 20.0,
            humidity_pct: 50.0,
        }];
        let b = vec![HistoryPoint {
            timestamp_unix: 1_700_000_045,
            temp_c: 21.5,
            humidity_pct: 52.0,
        }];
        let merged = merge_history(&a, &b);
        assert_eq!(merged.len(), 1);
        assert!((merged[0].temp_c - 21.5).abs() < 1e-9);
    }
}
