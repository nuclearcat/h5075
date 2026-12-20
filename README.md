<div align="center">
  <img src="assets/io.github.h5075.Monitor.svg" alt="H5075 Monitor Icon" width="88" height="88" />
  <h1>H5075 Monitor</h1>
  <p><strong>Native Ubuntu &amp; Debian Bluetooth Low Energy tray monitor, psychrometric dashboard, and verified 20-day history plotter for Govee H5075 thermo-hygrometers.</strong></p>

  <p>
    <img src="https://img.shields.io/badge/Platform-Ubuntu%20%7C%20Debian-E95420?logo=ubuntu&logoColor=white" alt="Platform: Ubuntu | Debian" />
    <img src="https://img.shields.io/badge/Rust-2021%20Edition-000000?logo=rust&logoColor=white" alt="Rust 2021 Edition" />
    <img src="https://img.shields.io/badge/UI-GTK4%20%2B%20Libadwaita-4A86CF?logo=gtk&logoColor=white" alt="GTK4 + Libadwaita" />
    <img src="https://img.shields.io/badge/BLE-BlueZ%20D--Bus-0082FC?logo=bluetooth&logoColor=white" alt="BlueZ D-Bus BLE" />
    <img src="https://img.shields.io/badge/License-MIT-2DA44E" alt="License: MIT" />
  </p>
</div>

---

## Visual Overview

Built with **GTK4**, **Libadwaita**, **Cairo / Pango**, **BlueZ D-Bus**, and **StatusNotifierItem**, H5075 Monitor feels right at home on Ubuntu GNOME, KDE Plasma, XFCE, MATE, Cinnamon, LXQt, and Sway.

**Light Mode — Live Telemetry &amp; Full History**

![H5075 Monitor Dashboard in Light Mode](docs/images/dashboard-light.png)

**Dark Mode — 24h Window &amp; Dew Point Analysis**

![H5075 Monitor Dashboard in Dark Mode](docs/images/dashboard-dark.png)

---

## Key Features

### System Tray &amp; Stale-Reading Protection

H5075 Monitor lives quietly in your top bar or system tray via `org.kde.StatusNotifierItem` and `com.canonical.dbusmenu`. It only displays a live temperature reading while actively receiving fresh BLE beacons—if Bluetooth is turned off or no beacon arrives within **60 seconds**, the panel label clears automatically so stale data is never misrepresented as live.

- **Ubuntu GNOME / XFCE / MATE / Cinnamon:** Renders crisp native panel text right beside a color-coded vector thermometer icon via `XAyatanaLabel`.
- **KDE Plasma / LXQt / Sway / Hyprland:** Automatically switches to a compact rounded temperature badge icon (cool blue, emerald, or warm terracotta), also selectable manually in Preferences.
- **Quick Tray Menu:** Inspect temperature, humidity, dew point, comfort zone, battery, and signal strength (`RSSI`), trigger a full history sync, toggle `°C` / `°F`, or reopen the dashboard.

![H5075 Monitor System Tray Modes on Ubuntu GNOME and KDE](docs/images/tray-ubuntu-panel.png)

### Live Telemetry &amp; Psychrometric Air Physics

Every incoming `0xEC88` advertisement updates live cards with temperature (`°C` / `°F`), relative humidity (`% RH`), 24-hour range, 1-hour humidity trend, live sparklines, battery level, RSSI signal bars, and derived psychrometric metrics:

| Metric | Calculation | Purpose |
| --- | --- | --- |
| **Dew Point** | Magnus–Tetens (Alduchov &amp; Eskridge) | Condensation threshold temperature |
| **Feels Like** | Rothfusz Heat Index (warm/humid) or Steadman indoor apparent | Perceived indoor comfort temperature |
| **Wet-Bulb** | Stull (2011) empirical equation | Evaporative cooling reference |
| **Absolute Humidity** | `216.7 · e / (T + 273.15)` (`g/m³`) | True moisture mass independent of temperature |
| **VPD** | `(e_s − e) / 10` (`kPa`) | Vapor Pressure Deficit for air dryness / plant health |
| **Comfort Zone** | Thresholds over RH &amp; temperature | `Optimal`, `Dry Air`, `Humid`, `Cool`, or `Warm` |
| **Mold Risk** | Relative humidity risk tiers | `Low Risk` (`< 60%`), `Moderate` (`60–67%`), `Elevated` (`≥ 68%`) |

### Verified 20-Day BLE GATT History Sync

Click **Retrieve All History** to download up to **20 days (28,800 minute-by-minute samples)** directly over Bluetooth Low Energy **without pairing**:

- **Strictly read-only:** Only sends history query (`0x33 0x01`) and device version queries (`0xAA 0x0D` / `0xAA 0x0E`). Never writes the sensor clock, alarms, or calibration offsets.
- **End-to-end verification:** Validates start/completion control frames (`0x33 0x01` / `0xEE 0x01`), XOR checksums, packet count, and monotonic 6-sample minute offsets.
- **Resilient transfers:** Automatically retries once if a BLE notification packet is dropped, then merges new readings into per-sensor local CSV storage deduplicated by minute.

### Interactive Two-Panel Cairo Chart &amp; High-DPI Export

- **Synchronized panels:** Temperature on top with a switchable bottom series (**Relative Humidity**, **Dew Point**, **Absolute Humidity**, or **VPD**).
- **Smooth at 28,800+ points:** Min/max horizontal pixel decimation preserves peaks and troughs across multi-week views while keeping lines gap-aware (`> 5 min` breaks).
- **Direct manipulation:** Scroll wheel zooms anchored around the cursor, click-and-drag pans horizontally, double-click resets zoom, and hover displays a live crosshair tooltip with local time and psychrometrics.
- **Quick range presets &amp; export:** `6h`, `24h`, `3d`, `7d`, `All`, CSV import/export, and **2000×1280 High-DPI PNG** chart export.

![Exported High-DPI Chart PNG](docs/images/chart-export-hd.png)

### Sensor Diagnostics &amp; Desktop Preferences

Manage **Appearance** (`Follow System`, `Light`, `Dark`), **Tray Display Style**, **Keep Running in Tray**, and one-click **Launch at Login** (XDG autostart). Inspect device name, Bluetooth MAC, read-only hardware/firmware versions, raw `0xEC88` payload bytes, session beacon interval, and local CSV path.

![Sensor Details and Preferences Window](docs/images/preferences-diagnostics.png)

---

## Architecture &amp; BLE Protocol

```mermaid
flowchart LR
    Sensor["Govee H5075<br/>(BLE Sensor)"] -->|"0xEC88 Beacons &amp;<br/>GATT History"| BlueZ["BlueZ D-Bus<br/>(org.bluez)"]
    BlueZ --> BLE["Tokio BLE Worker<br/>(src/ble.rs)"]
    BLE -->|"LiveBeacon /<br/>SyncCompleted"| UI["GTK4 + Libadwaita UI<br/>(src/ui.rs &amp; src/chart.rs)"]
    UI -->|"TrayState"| Tray["StatusNotifierItem +<br/>DBusMenu (src/tray.rs)"]
    Tray --> Panel["Ubuntu / Debian<br/>Top Bar &amp; System Tray"]
    UI <--> Storage["XDG Settings &amp;<br/>CSV History (src/storage.rs)"]
```

### Govee H5075 BLE Summary

| Channel | Identifier | Notes |
| --- | --- | --- |
| Manufacturer Data | `0xEC88` | 6 bytes: flags, packed 3-byte temp/humidity sample, battery `%` (high bit flags error frame), reserved |
| Info Characteristic | `494e5445-4c4c-495f-524f-434b535f2011` | Read-only hardware (`0xAA 0x0D`) and firmware (`0xAA 0x0E`) version queries |
| Control Characteristic | `494e5445-4c4c-495f-524f-434b535f2012` | History query request (`0x33 0x01`) and completion frame (`0xEE 0x01`) with XOR checksum |
| Data Characteristic | `494e5445-4c4c-495f-524f-434b535f2013` | 20-byte packets: 2-byte minute offset + six 3-byte temperature/humidity samples |

Protocol documentation credit: [Heckie75/govee-h5075-thermo-hygrometer](https://github.com/Heckie75/govee-h5075-thermo-hygrometer).

---

## Installation on Ubuntu &amp; Debian

### 1. Install Build Dependencies

```bash
sudo apt install build-essential pkg-config libgtk-4-dev libadwaita-1-dev libcairo2-dev libpango1.0-dev libglib2.0-dev libdbus-1-dev bluez
```

> **Note for vanilla Debian GNOME:** Ubuntu includes `ubuntu-appindicators` enabled out of the box. On vanilla Debian GNOME, install and enable the AppIndicator extension so top-bar tray icons are displayed:
> ```bash
> sudo apt install gnome-shell-extension-appindicator
> ```

### 2. Build &amp; Install

#### Option A: `.deb` Package (Recommended)

```bash
git clone https://github.com/nuclearcat/h5075.git
cd h5075
bash scripts/build-deb.sh
sudo apt install ./target/debian/h5075-monitor_*.deb
```

Runtime dependencies installed automatically by `apt`: `libgtk-4-1`, `libadwaita-1-0`, and `bluez`.

#### Option B: Local User Install (with Optional Autostart)

```bash
bash scripts/install-local.sh --autostart
```

Installs the binary to `~/.local/bin/h5075-monitor`, the desktop entry to `~/.local/share/applications/`, the scalable icon to `~/.local/share/icons/hicolor/scalable/apps/`, and optionally enables minimized startup in `~/.config/autostart/`.

#### Option C: Run Directly with Cargo

```bash
cargo run --release
```

---

## CLI Reference

| Option | Description |
| --- | --- |
| `--minimized`, `--tray` | Start hidden in the system tray |
| `--address <MAC>` | Preferred Govee H5075 Bluetooth MAC address |
| `--import <PATH.CSV>` | Pre-load an existing H5075 history CSV |
| `-V`, `--version` | Print version information |
| `-h`, `--help` | Print help message |

### Local Data &amp; Configuration Paths

- **Settings:** `~/.config/h5075-monitor/settings.json` (respects `XDG_CONFIG_HOME`)
- **History CSVs:** `~/.local/share/h5075-monitor/history_<MAC>.csv` (respects `XDG_DATA_HOME`)
- **Autostart Entry:** `~/.config/autostart/io.github.h5075.Monitor.desktop`

---

## Development

```bash
# Run unit tests (protocol decoding, CSV parity, psychrometrics, chart & tray rendering)
cargo test

# Run lints
cargo clippy --all-targets -- -D warnings
```

---

## Troubleshooting

- **No live readings in the tray:** Make sure Bluetooth is powered on and your H5075 is within BLE range. Remember that the tray intentionally clears the temperature after 60 seconds without a fresh beacon.
- **History sync fails or times out:** The H5075 only accepts one active BLE GATT connection at a time. Close the **Govee Home** app on your phone (or disable Bluetooth temporarily on the phone) and retry.
- **No tray icon on GNOME:** Ensure `ubuntu-appindicators` (Ubuntu) or `gnome-shell-extension-appindicator` (Debian GNOME) is enabled in Extensions.

---

## License

Released under the [MIT License](LICENSE). Copyright &copy; 2026 Denys Fedoryshchenko.
