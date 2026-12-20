use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use adw::{
    AboutWindow, ActionRow, Application, ApplicationWindow, ColorScheme, HeaderBar,
    PreferencesGroup, PreferencesPage, StyleManager, Toast, ToastOverlay, Window as AdwWindow,
};
use async_channel::{Receiver, Sender};
use chrono::{DateTime, Local};
use gtk4::{
    gio, glib, Align, Box as GtkBox, Button, CssProvider, DrawingArea, DropDown,
    FileChooserAction, FileChooserNative, FileFilter, Grid, Label, LevelBar, MenuButton,
    Orientation, Overlay, ProgressBar, ResponseType, Revealer, RevealerTransitionType,
    ScrolledWindow, StringList, Switch, ToggleButton,
};

use crate::ble::{BackendCommand, BackendEvent, LiveReading, STALE_AFTER};
use crate::chart::{draw_sparkline, export_chart_png, HistoryChart};
use crate::protocol::{
    rssi_quality, HistoryPoint, Psychrometrics, TempUnit, MAX_HISTORY_MINUTES,
};
use crate::storage::{
    export_csv, history_path_for, is_autostart_enabled, load_csv, load_most_recent_saved_history,
    save_settings, set_autostart_enabled, AppSettings, DeviceMetadata, SecondaryMetric, ThemeMode,
    TrayMode,
};
use crate::tray::TrayState;

const SPARKLINE_MAX: usize = 60;

#[derive(Debug, Clone)]
struct DeviceState {
    address: String,
    name: String,
    hardware_version: Option<String>,
    firmware_version: Option<String>,
    last_reading: Option<LiveReading>,
    last_beacon_instant: Option<Instant>,
    beacon_count: u64,
    first_beacon_instant: Option<Instant>,
    spark_temps: VecDeque<f64>,
    spark_hums: VecDeque<f64>,
}

impl DeviceState {
    fn is_live(&self) -> bool {
        self.last_beacon_instant
            .map(|inst| inst.elapsed() <= STALE_AFTER)
            .unwrap_or(false)
    }

    fn avg_interval_secs(&self) -> Option<f64> {
        let first = self.first_beacon_instant?;
        if self.beacon_count < 2 {
            return None;
        }
        Some(first.elapsed().as_secs_f64() / ((self.beacon_count - 1) as f64))
    }
}

struct AppModel {
    settings: AppSettings,
    bluetooth_powered: bool,
    bluetooth_message: Option<String>,
    tray_available: bool,
    syncing: bool,
    sync_stage: String,
    sync_packets: usize,
    devices: HashMap<String, DeviceState>,
    device_order: Vec<String>,
    selected_address: Option<String>,
    history_points: Vec<HistoryPoint>,
    history_source_address: Option<String>,
    active_range_hours: Option<u32>,
    is_quitting: bool,
    hold_guard: Option<gio::ApplicationHoldGuard>,
}

impl AppModel {
    fn active_device(&self) -> Option<&DeviceState> {
        let addr = self
            .selected_address
            .as_ref()
            .or_else(|| self.device_order.first())?;
        self.devices.get(addr)
    }

    fn ensure_device(&mut self, address: &str, name: Option<&str>) -> &mut DeviceState {
        let upper = address.to_uppercase();
        if !self.devices.contains_key(&upper) {
            let meta = self.settings.known_devices.get(&upper).cloned().unwrap_or_default();
            let resolved_name = name
                .map(|s| s.to_string())
                .or(meta.name)
                .unwrap_or_else(|| format!("H5075_{}", &upper[upper.len().saturating_sub(4)..]));
            self.devices.insert(
                upper.clone(),
                DeviceState {
                    address: upper.clone(),
                    name: resolved_name,
                    hardware_version: meta.hardware_version,
                    firmware_version: meta.firmware_version,
                    last_reading: None,
                    last_beacon_instant: None,
                    beacon_count: 0,
                    first_beacon_instant: None,
                    spark_temps: VecDeque::with_capacity(SPARKLINE_MAX),
                    spark_hums: VecDeque::with_capacity(SPARKLINE_MAX),
                },
            );
            self.device_order.push(upper.clone());
            if self.selected_address.is_none() {
                self.selected_address = Some(upper.clone());
            }
        }
        let dev = self.devices.get_mut(&upper).unwrap();
        if let Some(n) = name {
            if !n.is_empty() {
                dev.name = n.to_string();
            }
        }
        dev
    }

    fn persist_device_meta(&mut self, address: &str) {
        if let Some(dev) = self.devices.get(address) {
            self.settings.known_devices.insert(
                address.to_string(),
                DeviceMetadata {
                    name: Some(dev.name.clone()),
                    hardware_version: dev.hardware_version.clone(),
                    firmware_version: dev.firmware_version.clone(),
                },
            );
            let _ = save_settings(&self.settings);
        }
    }

    fn to_tray_state(&self) -> TrayState {
        let dev = self.active_device();
        let is_live = self.bluetooth_powered && dev.map(|d| d.is_live()).unwrap_or(false);
        TrayState {
            is_live,
            syncing: self.syncing,
            bluetooth_powered: self.bluetooth_powered,
            sensor_name: dev
                .map(|d| d.name.clone())
                .unwrap_or_else(|| "H5075".to_string()),
            temp_c: dev
                .and_then(|d| d.last_reading.as_ref())
                .map(|r| r.temp_c),
            humidity_pct: dev
                .and_then(|d| d.last_reading.as_ref())
                .map(|r| r.humidity_pct),
            battery_pct: dev
                .and_then(|d| d.last_reading.as_ref())
                .map(|r| r.battery_pct),
            rssi: dev.and_then(|d| d.last_reading.as_ref()).and_then(|r| r.rssi),
            temp_unit: self.settings.temp_unit,
            tray_mode: self.settings.tray_mode,
            revision: 1,
        }
    }
}

struct Widgets {
    window: ApplicationWindow,
    toast_overlay: ToastOverlay,
    banner_revealer: Revealer,
    banner_lbl: Label,
    status_pill: Label,
    sensor_dropdown: DropDown,
    unit_c_btn: ToggleButton,
    unit_f_btn: ToggleButton,

    temp_value_lbl: Label,
    temp_unit_lbl: Label,
    temp_alt_lbl: Label,
    temp_stats_lbl: Label,
    temp_spark: DrawingArea,

    hum_value_lbl: Label,
    hum_comfort_lbl: Label,
    hum_trend_lbl: Label,
    hum_stats_lbl: Label,
    hum_spark: DrawingArea,

    dew_lbl: Label,
    feels_lbl: Label,
    wetbulb_lbl: Label,
    abs_hum_lbl: Label,
    vpd_lbl: Label,
    mold_badge_lbl: Label,

    battery_lbl: Label,
    battery_bar: LevelBar,
    rssi_lbl: Label,
    signal_bars: [GtkBox; 4],
    device_name_lbl: Label,
    device_mac_lbl: Label,
    fw_hw_lbl: Label,
    last_seen_lbl: Label,

    chart_subtitle_lbl: Label,
    range_buttons: Vec<(Option<u32>, ToggleButton)>,
    reset_zoom_btn: Button,
    metric_dropdown: DropDown,
    lookback_dropdown: DropDown,
    sync_btn: Button,

    progress_revealer: Revealer,
    progress_lbl: Label,
    progress_bar: ProgressBar,
    empty_overlay: GtkBox,
    chart: HistoryChart,
}

#[derive(Clone)]
pub struct GuiController {
    model: Rc<RefCell<AppModel>>,
    widgets: Rc<Widgets>,
    ble_cmd_tx: Sender<BackendCommand>,
    tray_update_tx: Sender<TrayState>,
    app: Application,
}

pub fn install_css() {
    let provider = CssProvider::new();
    provider.load_from_data(include_str!("style.css"));
    if let Some(display) = gtk4::gdk::Display::default() {
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

pub fn apply_theme_mode(mode: ThemeMode) {
    let scheme = match mode {
        ThemeMode::System => ColorScheme::Default,
        ThemeMode::Light => ColorScheme::ForceLight,
        ThemeMode::Dark => ColorScheme::ForceDark,
    };
    StyleManager::default().set_color_scheme(scheme);
}

pub fn build_gui(
    app: &Application,
    mut settings: AppSettings,
    import_path: Option<PathBuf>,
    start_minimized: bool,
    ble_cmd_tx: Sender<BackendCommand>,
    backend_event_rx: Receiver<BackendEvent>,
    tray_update_tx: Sender<TrayState>,
) -> GuiController {
    install_css();
    apply_theme_mode(settings.theme_mode);

    // Load previously saved history (or explicit --import CSV)
    let (loaded_addr, loaded_pts) = if let Some(path) = import_path {
        match load_csv(&path) {
            Ok(pts) => (settings.preferred_address.clone(), pts),
            Err(e) => {
                eprintln!("Failed to import {}: {e:#}", path.display());
                (None, Vec::new())
            }
        }
    } else if let Some((addr, pts)) =
        load_most_recent_saved_history(settings.preferred_address.as_deref())
    {
        (Some(addr), pts)
    } else {
        (None, Vec::new())
    };

    let active_range_hours = settings.chart_range_hours;
    let hold_guard = Some(app.hold());
    let mut initial_model = AppModel {
        settings: AppSettings::default(),
        bluetooth_powered: true,
        bluetooth_message: None,
        tray_available: true,
        syncing: false,
        sync_stage: String::new(),
        sync_packets: 0,
        devices: HashMap::new(),
        device_order: Vec::new(),
        selected_address: None,
        history_points: loaded_pts,
        history_source_address: loaded_addr.clone(),
        active_range_hours,
        is_quitting: false,
        hold_guard,
    };

    // Seed metadata for known devices so FW/HW shows immediately on reopen
    let known_keys: Vec<String> = settings.known_devices.keys().cloned().collect();
    std::mem::swap(&mut initial_model.settings, &mut settings);
    for addr in known_keys {
        initial_model.ensure_device(&addr, None);
    }
    if let Some(ref addr) = loaded_addr {
        initial_model.ensure_device(addr, None);
        initial_model.selected_address = Some(addr.to_uppercase());
    }

    let model = Rc::new(RefCell::new(initial_model));

    // ---- Build Window & Header ----
    let window = ApplicationWindow::builder()
        .application(app)
        .title("H5075 Monitor")
        .default_width(1060)
        .default_height(780)
        .build();
    window.set_icon_name(Some("io.github.h5075.Monitor"));

    let header = HeaderBar::new();

    let status_pill = Label::new(Some("○ Waiting for beacon…"));
    status_pill.add_css_class("status-pill");
    status_pill.add_css_class("status-waiting");
    header.pack_start(&status_pill);

    let sensor_list = StringList::new(&[]);
    let sensor_dropdown = DropDown::new(Some(sensor_list), gtk4::Expression::NONE);
    sensor_dropdown.set_visible(false);
    sensor_dropdown.set_tooltip_text(Some("Select H5075 sensor"));
    header.pack_start(&sensor_dropdown);

    // Primary Menu
    let menu = gio::Menu::new();
    let file_section = gio::Menu::new();
    file_section.append(Some("Import History CSV…"), Some("win.import-csv"));
    file_section.append(Some("Export History CSV…"), Some("win.export-csv"));
    file_section.append(Some("Save Chart as PNG…"), Some("win.export-png"));
    menu.append_section(None, &file_section);

    let app_section = gio::Menu::new();
    app_section.append(Some("Sensor Details & Preferences…"), Some("win.preferences"));
    app_section.append(Some("About H5075 Monitor"), Some("win.about"));
    app_section.append(Some("Quit"), Some("win.quit"));
    menu.append_section(None, &app_section);

    let menu_btn = MenuButton::builder()
        .icon_name("open-menu-symbolic")
        .tooltip_text("Menu")
        .menu_model(&menu)
        .build();
    header.pack_end(&menu_btn);

    let prefs_btn = Button::builder()
        .icon_name("emblem-system-symbolic")
        .tooltip_text("Sensor details & preferences")
        .build();
    header.pack_end(&prefs_btn);

    // °C / °F linked toggle
    let unit_box = GtkBox::new(Orientation::Horizontal, 0);
    unit_box.add_css_class("linked");
    let unit_c_btn = ToggleButton::with_label("°C");
    let unit_f_btn = ToggleButton::with_label("°F");
    unit_f_btn.set_group(Some(&unit_c_btn));
    {
        let cur_unit = model.borrow().settings.temp_unit;
        unit_c_btn.set_active(cur_unit == TempUnit::Celsius);
        unit_f_btn.set_active(cur_unit == TempUnit::Fahrenheit);
    }
    unit_c_btn.add_css_class("range-btn");
    unit_f_btn.add_css_class("range-btn");
    unit_box.append(&unit_c_btn);
    unit_box.append(&unit_f_btn);
    header.pack_end(&unit_box);

    let banner_revealer = Revealer::new();
    banner_revealer.set_transition_type(RevealerTransitionType::SlideDown);
    banner_revealer.set_reveal_child(false);
    let banner_box = GtkBox::new(Orientation::Horizontal, 8);
    banner_box.add_css_class("app-banner");
    let banner_icon = gtk4::Image::from_icon_name("dialog-information-symbolic");
    let banner_lbl = Label::new(Some(""));
    banner_lbl.set_hexpand(true);
    banner_lbl.set_halign(Align::Center);
    banner_lbl.set_wrap(true);
    banner_box.append(&banner_icon);
    banner_box.append(&banner_lbl);
    banner_revealer.set_child(Some(&banner_box));

    // ---- Hero Telemetry Grid ----
    let hero_grid = Grid::new();
    hero_grid.set_column_spacing(14);
    hero_grid.set_row_spacing(14);
    hero_grid.set_column_homogeneous(true);

    // Card 1: Temperature
    let temp_card = make_card();
    let temp_hdr = GtkBox::new(Orientation::Horizontal, 8);
    let temp_title = Label::new(Some("TEMPERATURE"));
    temp_title.add_css_class("hero-label");
    temp_title.set_halign(Align::Start);
    temp_title.set_hexpand(true);
    let temp_alt_lbl = Label::new(Some("—"));
    temp_alt_lbl.add_css_class("sub-stat");
    temp_hdr.append(&temp_title);
    temp_hdr.append(&temp_alt_lbl);

    let temp_val_row = GtkBox::new(Orientation::Horizontal, 6);
    let temp_value_lbl = Label::new(Some("—"));
    temp_value_lbl.add_css_class("hero-value");
    temp_value_lbl.add_css_class("temp-accent");
    let temp_unit_lbl = Label::new(Some("°C"));
    temp_unit_lbl.add_css_class("hero-unit");
    temp_unit_lbl.set_valign(Align::End);
    temp_unit_lbl.set_margin_bottom(8);
    temp_val_row.append(&temp_value_lbl);
    temp_val_row.append(&temp_unit_lbl);

    let temp_stats_lbl = Label::new(Some("Waiting for sensor…"));
    temp_stats_lbl.add_css_class("sub-stat");
    temp_stats_lbl.set_halign(Align::Start);

    let temp_spark = DrawingArea::new();
    temp_spark.set_content_height(38);
    temp_spark.set_hexpand(true);

    temp_card.append(&temp_hdr);
    temp_card.append(&temp_val_row);
    temp_card.append(&temp_stats_lbl);
    temp_card.append(&temp_spark);

    // Card 2: Relative Humidity
    let hum_card = make_card();
    let hum_hdr = GtkBox::new(Orientation::Horizontal, 8);
    let hum_title = Label::new(Some("HUMIDITY"));
    hum_title.add_css_class("hero-label");
    hum_title.set_halign(Align::Start);
    hum_title.set_hexpand(true);
    let hum_comfort_lbl = Label::new(Some("—"));
    hum_comfort_lbl.add_css_class("badge-pill");
    hum_comfort_lbl.add_css_class("badge-optimal");
    hum_comfort_lbl.set_visible(false);
    hum_hdr.append(&hum_title);
    hum_hdr.append(&hum_comfort_lbl);

    let hum_val_row = GtkBox::new(Orientation::Horizontal, 6);
    let hum_value_lbl = Label::new(Some("—"));
    hum_value_lbl.add_css_class("hero-value");
    hum_value_lbl.add_css_class("humidity-accent");
    let hum_unit_lbl = Label::new(Some("% RH"));
    hum_unit_lbl.add_css_class("hero-unit");
    hum_unit_lbl.set_valign(Align::End);
    hum_unit_lbl.set_margin_bottom(8);
    hum_val_row.append(&hum_value_lbl);
    hum_val_row.append(&hum_unit_lbl);

    let hum_trend_row = GtkBox::new(Orientation::Horizontal, 8);
    let hum_stats_lbl = Label::new(Some("Waiting for sensor…"));
    hum_stats_lbl.add_css_class("sub-stat");
    hum_stats_lbl.set_halign(Align::Start);
    hum_stats_lbl.set_hexpand(true);
    let hum_trend_lbl = Label::new(Some(""));
    hum_trend_lbl.add_css_class("sub-stat");
    hum_trend_row.append(&hum_stats_lbl);
    hum_trend_row.append(&hum_trend_lbl);

    let hum_spark = DrawingArea::new();
    hum_spark.set_content_height(38);
    hum_spark.set_hexpand(true);

    hum_card.append(&hum_hdr);
    hum_card.append(&hum_val_row);
    hum_card.append(&hum_trend_row);
    hum_card.append(&hum_spark);

    // Card 3: Air Physics (Psychrometrics)
    let psy_card = make_card();
    let psy_title = Label::new(Some("AIR PHYSICS & COMFORT"));
    psy_title.add_css_class("hero-label");
    psy_title.set_halign(Align::Start);
    psy_card.append(&psy_title);

    let psy_grid = Grid::new();
    psy_grid.set_column_spacing(12);
    psy_grid.set_row_spacing(10);
    psy_grid.set_column_homogeneous(true);
    psy_grid.set_margin_top(6);

    let (dew_box, dew_lbl) = make_mini_metric("Dew Point", "—", false);
    let (feels_box, feels_lbl) = make_mini_metric("Feels Like", "—", false);
    let (wb_box, wetbulb_lbl) = make_mini_metric("Wet-Bulb", "—", false);
    let (abs_box, abs_hum_lbl) = make_mini_metric("Abs. Humidity", "—", false);
    let (vpd_box, vpd_lbl) = make_mini_metric("VPD", "—", false);

    let mold_box = GtkBox::new(Orientation::Vertical, 3);
    let mold_title = Label::new(Some("Mold Risk"));
    mold_title.add_css_class("metric-title");
    mold_title.set_halign(Align::Start);
    let mold_badge_lbl = Label::new(Some("—"));
    mold_badge_lbl.add_css_class("badge-pill");
    mold_badge_lbl.add_css_class("badge-optimal");
    mold_badge_lbl.set_halign(Align::Start);
    mold_box.append(&mold_title);
    mold_box.append(&mold_badge_lbl);

    psy_grid.attach(&dew_box, 0, 0, 1, 1);
    psy_grid.attach(&feels_box, 1, 0, 1, 1);
    psy_grid.attach(&wb_box, 0, 1, 1, 1);
    psy_grid.attach(&abs_box, 1, 1, 1, 1);
    psy_grid.attach(&vpd_box, 0, 2, 1, 1);
    psy_grid.attach(&mold_box, 1, 2, 1, 1);
    psy_card.append(&psy_grid);

    // Card 4: Sensor & BLE Radio
    let radio_card = make_card();
    let radio_title = Label::new(Some("SENSOR & BLUETOOTH"));
    radio_title.add_css_class("hero-label");
    radio_title.set_halign(Align::Start);
    radio_card.append(&radio_title);

    let bat_row = GtkBox::new(Orientation::Horizontal, 8);
    bat_row.set_margin_top(6);
    let bat_k = Label::new(Some("Battery"));
    bat_k.add_css_class("metric-title");
    bat_k.set_halign(Align::Start);
    bat_k.set_hexpand(true);
    let battery_lbl = Label::new(Some("—"));
    battery_lbl.add_css_class("metric-value");
    bat_row.append(&bat_k);
    bat_row.append(&battery_lbl);

    let battery_bar = LevelBar::for_interval(0.0, 100.0);
    battery_bar.set_value(0.0);
    battery_bar.add_offset_value(gtk4::LEVEL_BAR_OFFSET_LOW, 20.0);
    battery_bar.add_offset_value(gtk4::LEVEL_BAR_OFFSET_HIGH, 50.0);
    battery_bar.set_margin_bottom(4);

    let rssi_row = GtkBox::new(Orientation::Horizontal, 8);
    let rssi_k = Label::new(Some("Signal"));
    rssi_k.add_css_class("metric-title");
    rssi_k.set_halign(Align::Start);
    rssi_k.set_hexpand(true);
    let bars_box = GtkBox::new(Orientation::Horizontal, 2);
    bars_box.set_valign(Align::Center);
    let signal_bars: [GtkBox; 4] = [4, 7, 10, 13].map(|h| {
        let b = GtkBox::new(Orientation::Vertical, 0);
        b.set_size_request(4, h);
        b.set_valign(Align::End);
        b.add_css_class("signal-bar-inactive");
        bars_box.append(&b);
        b
    });
    let rssi_lbl = Label::new(Some("—"));
    rssi_lbl.add_css_class("sub-stat");
    rssi_row.append(&rssi_k);
    rssi_row.append(&bars_box);
    rssi_row.append(&rssi_lbl);

    let info_grid = Grid::new();
    info_grid.set_column_spacing(8);
    info_grid.set_row_spacing(6);
    info_grid.set_margin_top(6);
    let (dn_box, device_name_lbl) = make_mini_metric("Device", "GVH5075", false);
    let (dm_box, device_mac_lbl) = make_mini_metric("Address", "—", true);
    let (fw_box, fw_hw_lbl) = make_mini_metric("FW / HW", "Sync to read", false);
    let (ls_box, last_seen_lbl) = make_mini_metric("Last Beacon", "—", false);
    info_grid.attach(&dn_box, 0, 0, 1, 1);
    info_grid.attach(&dm_box, 1, 0, 1, 1);
    info_grid.attach(&fw_box, 0, 1, 1, 1);
    info_grid.attach(&ls_box, 1, 1, 1, 1);

    radio_card.append(&bat_row);
    radio_card.append(&battery_bar);
    radio_card.append(&rssi_row);
    radio_card.append(&info_grid);

    hero_grid.attach(&temp_card, 0, 0, 1, 1);
    hero_grid.attach(&hum_card, 1, 0, 1, 1);
    hero_grid.attach(&psy_card, 2, 0, 1, 1);
    hero_grid.attach(&radio_card, 3, 0, 1, 1);

    // ---- History & Chart Card ----
    let chart_card = GtkBox::new(Orientation::Vertical, 10);
    chart_card.add_css_class("chart-card");
    chart_card.set_vexpand(true);

    let chart_toolbar = GtkBox::new(Orientation::Horizontal, 10);
    let chart_title_col = GtkBox::new(Orientation::Vertical, 2);
    chart_title_col.set_hexpand(true);
    let chart_title = Label::new(Some("Sensor History"));
    chart_title.add_css_class("chart-title");
    chart_title.set_halign(Align::Start);
    let chart_subtitle_lbl = Label::new(Some("No history loaded yet"));
    chart_subtitle_lbl.add_css_class("chart-subtitle");
    chart_subtitle_lbl.set_halign(Align::Start);
    chart_title_col.append(&chart_title);
    chart_title_col.append(&chart_subtitle_lbl);
    chart_toolbar.append(&chart_title_col);

    // Metric selector dropdown
    let metric_items = StringList::new(&[
        "Humidity (%)",
        "Dew Point",
        "Abs. Humidity (g/m³)",
        "VPD (kPa)",
    ]);
    let metric_dropdown = DropDown::new(Some(metric_items), gtk4::Expression::NONE);
    metric_dropdown.set_selected(model.borrow().settings.secondary_metric.as_index());
    metric_dropdown.set_tooltip_text(Some("Bottom chart series"));
    chart_toolbar.append(&metric_dropdown);

    // Range linked buttons
    let range_box = GtkBox::new(Orientation::Horizontal, 0);
    range_box.add_css_class("linked");
    let ranges: [(Option<u32>, &str); 5] = [
        (Some(6), "6h"),
        (Some(24), "24h"),
        (Some(72), "3d"),
        (Some(168), "7d"),
        (None, "All"),
    ];
    let mut range_buttons: Vec<(Option<u32>, ToggleButton)> = Vec::new();
    let mut first_btn: Option<ToggleButton> = None;
    for (hrs, lbl) in ranges {
        let btn = ToggleButton::with_label(lbl);
        btn.add_css_class("range-btn");
        if let Some(ref group_head) = first_btn {
            btn.set_group(Some(group_head));
        } else {
            first_btn = Some(btn.clone());
        }
        btn.set_active(model.borrow().active_range_hours == hrs);
        range_box.append(&btn);
        range_buttons.push((hrs, btn));
    }
    chart_toolbar.append(&range_box);

    let reset_zoom_btn = Button::builder()
        .icon_name("zoom-fit-best-symbolic")
        .tooltip_text("Reset zoom")
        .visible(false)
        .build();
    chart_toolbar.append(&reset_zoom_btn);

    // Sync lookback dropdown + primary Retrieve History button
    let lookback_items = StringList::new(&["24h", "3d", "7d", "20d (All)"]);
    let lookback_dropdown = DropDown::new(Some(lookback_items), gtk4::Expression::NONE);
    lookback_dropdown.set_selected(match model.borrow().settings.sync_minutes {
        m if m <= 1440 => 0,
        m if m <= 4320 => 1,
        m if m <= 10080 => 2,
        _ => 3,
    });
    lookback_dropdown.set_tooltip_text(Some("How far back to request from the sensor"));
    chart_toolbar.append(&lookback_dropdown);

    let sync_btn = Button::builder()
        .label("Retrieve All History")
        .tooltip_text("Connect over BLE and download stored minute-by-minute history")
        .build();
    sync_btn.add_css_class("suggested-action");
    chart_toolbar.append(&sync_btn);

    chart_card.append(&chart_toolbar);

    // Sync progress revealer strip
    let progress_revealer = Revealer::new();
    progress_revealer.set_transition_type(RevealerTransitionType::SlideDown);
    progress_revealer.set_reveal_child(false);
    let progress_strip = GtkBox::new(Orientation::Vertical, 6);
    progress_strip.add_css_class("progress-strip");
    let prog_top = GtkBox::new(Orientation::Horizontal, 10);
    let progress_lbl = Label::new(Some("Connecting to H5075…"));
    progress_lbl.set_halign(Align::Start);
    progress_lbl.set_hexpand(true);
    let cancel_sync_btn = Button::with_label("Cancel");
    cancel_sync_btn.add_css_class("flat");
    prog_top.append(&progress_lbl);
    prog_top.append(&cancel_sync_btn);
    let progress_bar = ProgressBar::new();
    progress_strip.append(&prog_top);
    progress_strip.append(&progress_bar);
    progress_revealer.set_child(Some(&progress_strip));
    chart_card.append(&progress_revealer);

    // Chart + Empty state overlay
    let chart = HistoryChart::new();
    let chart_overlay = Overlay::new();
    chart_overlay.set_vexpand(true);
    chart_overlay.set_hexpand(true);
    chart_overlay.set_child(Some(&chart.widget));

    let empty_overlay = GtkBox::new(Orientation::Vertical, 12);
    empty_overlay.add_css_class("empty-overlay-card");
    empty_overlay.set_halign(Align::Center);
    empty_overlay.set_valign(Align::Center);
    let empty_title = Label::new(Some("No Sensor History Loaded"));
    empty_title.add_css_class("title-3");
    let empty_desc = Label::new(Some(
        "Retrieve up to 20 days of minute-by-minute readings directly from your Govee H5075,\nor import an existing CSV log.",
    ));
    empty_desc.set_justify(gtk4::Justification::Center);
    empty_desc.add_css_class("dim-label");
    let empty_btns = GtkBox::new(Orientation::Horizontal, 10);
    empty_btns.set_halign(Align::Center);
    let empty_sync_btn = Button::with_label("Retrieve All History");
    empty_sync_btn.add_css_class("suggested-action");
    let empty_import_btn = Button::with_label("Import CSV…");
    empty_btns.append(&empty_sync_btn);
    empty_btns.append(&empty_import_btn);
    empty_overlay.append(&empty_title);
    empty_overlay.append(&empty_desc);
    empty_overlay.append(&empty_btns);
    chart_overlay.add_overlay(&empty_overlay);

    chart_card.append(&chart_overlay);

    // Main content container inside scrolled window
    let content = GtkBox::new(Orientation::Vertical, 14);
    content.set_margin_top(14);
    content.set_margin_bottom(14);
    content.set_margin_start(16);
    content.set_margin_end(16);
    content.set_vexpand(true);
    content.append(&hero_grid);
    content.append(&chart_card);

    let scroller = ScrolledWindow::new();
    scroller.set_vexpand(true);
    scroller.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
    scroller.set_child(Some(&content));

    let toast_overlay = ToastOverlay::new();
    toast_overlay.set_child(Some(&scroller));

    let root = GtkBox::new(Orientation::Vertical, 0);
    root.append(&header);
    root.append(&banner_revealer);
    root.append(&toast_overlay);
    window.set_content(Some(&root));

    let widgets = Rc::new(Widgets {
        window: window.clone(),
        toast_overlay,
        banner_revealer,
        banner_lbl,
        status_pill,
        sensor_dropdown,
        unit_c_btn,
        unit_f_btn,
        temp_value_lbl,
        temp_unit_lbl,
        temp_alt_lbl,
        temp_stats_lbl,
        temp_spark,
        hum_value_lbl,
        hum_comfort_lbl,
        hum_trend_lbl,
        hum_stats_lbl,
        hum_spark,
        dew_lbl,
        feels_lbl,
        wetbulb_lbl,
        abs_hum_lbl,
        vpd_lbl,
        mold_badge_lbl,
        battery_lbl,
        battery_bar,
        rssi_lbl,
        signal_bars,
        device_name_lbl,
        device_mac_lbl,
        fw_hw_lbl,
        last_seen_lbl,
        chart_subtitle_lbl,
        range_buttons,
        reset_zoom_btn,
        metric_dropdown,
        lookback_dropdown,
        sync_btn,
        progress_revealer,
        progress_lbl,
        progress_bar,
        empty_overlay,
        chart,
    });

    let controller = GuiController {
        model,
        widgets,
        ble_cmd_tx,
        tray_update_tx,
        app: app.clone(),
    };

    // Wire sparklines
    {
        let c = controller.clone();
        controller.widgets.temp_spark.set_draw_func(move |_a, cr, w, h| {
            let m = c.model.borrow();
            let is_dark = StyleManager::default().is_dark();
            let color = if is_dark {
                (1.0, 0.50, 0.31)
            } else {
                (0.78, 0.30, 0.07)
            };
            let vals: Vec<f64> = m
                .active_device()
                .map(|d| d.spark_temps.iter().copied().collect())
                .filter(|v: &Vec<f64>| v.len() >= 2)
                .unwrap_or_else(|| {
                    sample_tail_values(&m.history_points, 90, |p| p.temp_c)
                });
            draw_sparkline(cr, w as f64, h as f64, &vals, color);
        });
    }
    {
        let c = controller.clone();
        controller.widgets.hum_spark.set_draw_func(move |_a, cr, w, h| {
            let m = c.model.borrow();
            let is_dark = StyleManager::default().is_dark();
            let color = if is_dark {
                (0.20, 0.82, 0.75)
            } else {
                (0.05, 0.49, 0.43)
            };
            let vals: Vec<f64> = m
                .active_device()
                .map(|d| d.spark_hums.iter().copied().collect())
                .filter(|v: &Vec<f64>| v.len() >= 2)
                .unwrap_or_else(|| {
                    sample_tail_values(&m.history_points, 90, |p| p.humidity_pct)
                });
            draw_sparkline(cr, w as f64, h as f64, &vals, color);
        });
    }

    // Track GNOME / Ubuntu Dark Mode changes live
    {
        let c = controller.clone();
        StyleManager::default().connect_dark_notify(move |sm| {
            let is_dark = sm.is_dark();
            c.widgets.chart.update_state(|st| st.is_dark = is_dark);
            c.widgets.temp_spark.queue_draw();
            c.widgets.hum_spark.queue_draw();
        });
    }

    // Wire actions & signals
    controller.wire_signals(cancel_sync_btn, empty_sync_btn, empty_import_btn, prefs_btn);
    controller.sync_chart_from_model();
    controller.refresh_ui();

    // Close-to-tray behavior
    {
        let c = controller.clone();
        window.connect_close_request(move |win| {
            let (quitting, close_to_tray, tray_ok) = {
                let m = c.model.borrow();
                (m.is_quitting, m.settings.close_to_tray, m.tray_available)
            };
            if quitting || !close_to_tray || !tray_ok {
                c.model.borrow_mut().hold_guard.take();
                c.app.quit();
                return glib::Propagation::Proceed;
            }
            win.set_visible(false);
            glib::Propagation::Stop
        });
    }

    // Listen to backend BLE & Tray events
    {
        let c = controller.clone();
        glib::spawn_future_local(async move {
            while let Ok(ev) = backend_event_rx.recv().await {
                c.handle_backend_event(ev);
            }
        });
    }

    // 1-second UI freshness & staleness tick
    {
        let c = controller.clone();
        let mut last_tray_live = false;
        glib::timeout_add_local(Duration::from_secs(1), move || {
            let now_live = {
                let m = c.model.borrow();
                m.bluetooth_powered && m.active_device().map(|d| d.is_live()).unwrap_or(false)
            };
            if now_live != last_tray_live {
                last_tray_live = now_live;
                c.push_tray_update();
            }
            c.refresh_status_and_age();
            glib::ControlFlow::Continue
        });
    }

    if !start_minimized {
        window.present();
    }

    controller
}

fn sample_tail_values(points: &[HistoryPoint], max_n: usize, f: impl Fn(&HistoryPoint) -> f64) -> Vec<f64> {
    if points.is_empty() {
        return Vec::new();
    }
    let start = points.len().saturating_sub(max_n);
    points[start..].iter().map(f).collect()
}

fn make_card() -> GtkBox {
    let b = GtkBox::new(Orientation::Vertical, 6);
    b.add_css_class("telemetry-card");
    b
}

fn make_mini_metric(title: &str, value: &str, mono: bool) -> (GtkBox, Label) {
    let b = GtkBox::new(Orientation::Vertical, 2);
    let t = Label::new(Some(title));
    t.add_css_class("metric-title");
    t.set_halign(Align::Start);
    let v = Label::new(Some(value));
    v.add_css_class(if mono {
        "metric-value-mono"
    } else {
        "metric-value"
    });
    v.set_halign(Align::Start);
    v.set_ellipsize(pango::EllipsizeMode::End);
    b.append(&t);
    b.append(&v);
    (b, v)
}

impl GuiController {
    fn wire_signals(
        &self,
        cancel_sync_btn: Button,
        empty_sync_btn: Button,
        empty_import_btn: Button,
        prefs_btn: Button,
    ) {
        // Unit toggles
        {
            let c = self.clone();
            self.widgets.unit_c_btn.connect_toggled(move |btn| {
                if btn.is_active() {
                    c.set_temp_unit(TempUnit::Celsius);
                }
            });
        }
        {
            let c = self.clone();
            self.widgets.unit_f_btn.connect_toggled(move |btn| {
                if btn.is_active() {
                    c.set_temp_unit(TempUnit::Fahrenheit);
                }
            });
        }

        // Sensor dropdown
        {
            let c = self.clone();
            self.widgets.sensor_dropdown.connect_selected_notify(move |dd| {
                let idx = dd.selected() as usize;
                let changed = {
                    let mut m = c.model.borrow_mut();
                    if let Some(addr) = m.device_order.get(idx).cloned() {
                        if m.selected_address.as_deref() != Some(addr.as_str()) {
                            m.selected_address = Some(addr.clone());
                            m.settings.preferred_address = Some(addr);
                            let _ = save_settings(&m.settings);
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                };
                if changed {
                    c.refresh_ui();
                    c.push_tray_update();
                }
            });
        }

        // Chart secondary metric dropdown
        {
            let c = self.clone();
            self.widgets.metric_dropdown.connect_selected_notify(move |dd| {
                let metric = SecondaryMetric::from_index(dd.selected());
                c.model.borrow_mut().settings.secondary_metric = metric;
                let _ = save_settings(&c.model.borrow().settings);
                c.widgets
                    .chart
                    .update_state(|st| st.secondary_metric = metric);
            });
        }

        // Sync lookback dropdown
        {
            let c = self.clone();
            self.widgets.lookback_dropdown.connect_selected_notify(move |dd| {
                let minutes = match dd.selected() {
                    0 => 24 * 60,
                    1 => 3 * 24 * 60,
                    2 => 7 * 24 * 60,
                    _ => MAX_HISTORY_MINUTES,
                };
                let mut m = c.model.borrow_mut();
                m.settings.sync_minutes = minutes;
                let _ = save_settings(&m.settings);
            });
        }

        // Range buttons
        for (hrs, btn) in &self.widgets.range_buttons {
            let c = self.clone();
            let hrs = *hrs;
            btn.connect_toggled(move |b| {
                if b.is_active() {
                    {
                        let mut m = c.model.borrow_mut();
                        m.active_range_hours = hrs;
                        m.settings.chart_range_hours = hrs;
                        let _ = save_settings(&m.settings);
                    }
                    c.widgets.chart.update_state(|st| st.apply_range_hours(hrs));
                    c.widgets.reset_zoom_btn.set_visible(false);
                }
            });
        }

        // Reset zoom button + chart zoom callback
        {
            let c = self.clone();
            self.widgets.reset_zoom_btn.connect_clicked(move |_| {
                c.widgets.chart.update_state(|st| st.reset_zoom());
                c.widgets.reset_zoom_btn.set_visible(false);
            });
        }
        {
            let btn_weak = self.widgets.reset_zoom_btn.downgrade();
            let chart_ref = self.widgets.chart.clone();
            self.widgets.chart.set_on_zoom_changed(move || {
                if let Some(btn) = btn_weak.upgrade() {
                    let st = chart_ref.state_snapshot();
                    btn.set_visible(st.view_start.is_some() || st.view_end.is_some());
                }
            });
        }

        // Retrieve history buttons
        {
            let c = self.clone();
            self.widgets.sync_btn.connect_clicked(move |_| c.start_sync());
        }
        {
            let c = self.clone();
            empty_sync_btn.connect_clicked(move |_| c.start_sync());
        }
        {
            let c = self.clone();
            cancel_sync_btn.connect_clicked(move |_| {
                let _ = c.ble_cmd_tx.try_send(BackendCommand::CancelHistorySync);
            });
        }

        // Import CSV button in empty overlay
        {
            let c = self.clone();
            empty_import_btn.connect_clicked(move |_| c.show_import_csv_dialog());
        }

        // Preferences button
        {
            let c = self.clone();
            prefs_btn.connect_clicked(move |_| c.show_preferences_window());
        }

        // Window actions
        let win = &self.widgets.window;
        {
            let c = self.clone();
            let act = gio::SimpleAction::new("import-csv", None);
            act.connect_activate(move |_, _| c.show_import_csv_dialog());
            win.add_action(&act);
        }
        {
            let c = self.clone();
            let act = gio::SimpleAction::new("export-csv", None);
            act.connect_activate(move |_, _| c.show_export_csv_dialog());
            win.add_action(&act);
        }
        {
            let c = self.clone();
            let act = gio::SimpleAction::new("export-png", None);
            act.connect_activate(move |_, _| c.show_export_png_dialog());
            win.add_action(&act);
        }
        {
            let c = self.clone();
            let act = gio::SimpleAction::new("preferences", None);
            act.connect_activate(move |_, _| c.show_preferences_window());
            win.add_action(&act);
        }
        {
            let c = self.clone();
            let act = gio::SimpleAction::new("about", None);
            act.connect_activate(move |_, _| c.show_about_window());
            win.add_action(&act);
        }
        {
            let c = self.clone();
            let act = gio::SimpleAction::new("quit", None);
            act.connect_activate(move |_, _| c.quit_app());
            win.add_action(&act);
        }
        self.app.set_accels_for_action("win.quit", &["<Primary>q"]);
        self.app
            .set_accels_for_action("win.preferences", &["<Primary>comma"]);
    }

    fn set_temp_unit(&self, unit: TempUnit) {
        let changed = {
            let mut m = self.model.borrow_mut();
            if m.settings.temp_unit != unit {
                m.settings.temp_unit = unit;
                let _ = save_settings(&m.settings);
                true
            } else {
                false
            }
        };
        if changed {
            self.widgets
                .unit_c_btn
                .set_active(unit == TempUnit::Celsius);
            self.widgets
                .unit_f_btn
                .set_active(unit == TempUnit::Fahrenheit);
            self.widgets.chart.update_state(|st| st.temp_unit = unit);
            self.refresh_ui();
            self.push_tray_update();
        }
    }

    pub fn start_sync(&self) {
        let (addr, minutes, already_syncing) = {
            let m = self.model.borrow();
            let target = m
                .selected_address
                .clone()
                .or_else(|| m.settings.preferred_address.clone());
            (target, m.settings.sync_minutes, m.syncing)
        };
        if already_syncing {
            return;
        }
        let _ = self
            .ble_cmd_tx
            .try_send(BackendCommand::StartHistorySync {
                address: addr,
                minutes,
            });
    }

    fn quit_app(&self) {
        let mut m = self.model.borrow_mut();
        m.is_quitting = true;
        m.hold_guard.take();
        drop(m);
        self.widgets.window.close();
        self.app.quit();
    }

    fn push_tray_update(&self) {
        let state = self.model.borrow().to_tray_state();
        let _ = self.tray_update_tx.try_send(state);
    }

    fn toast(&self, msg: &str) {
        let t = Toast::new(msg);
        t.set_timeout(4);
        self.widgets.toast_overlay.add_toast(t);
    }

    pub(crate) fn present_main_window(&self) {
        self.present_window(None);
    }

    fn present_window(&self, token: Option<String>) {
        if let Some(tok) = token {
            self.widgets.window.set_startup_id(&tok);
        }
        self.widgets.window.set_visible(true);
        self.widgets.window.present();
    }

    fn handle_backend_event(&self, ev: BackendEvent) {
        match ev {
            BackendEvent::AdapterState {
                powered, message, ..
            } => {
                {
                    let mut m = self.model.borrow_mut();
                    m.bluetooth_powered = powered;
                    m.bluetooth_message = message;
                }
                self.refresh_ui();
                self.push_tray_update();
            }
            BackendEvent::LiveBeacon(reading) => {
                let new_device_added;
                {
                    let mut m = self.model.borrow_mut();
                    let prev_len = m.device_order.len();
                    let dev = m.ensure_device(&reading.address, Some(&reading.name));
                    if dev.first_beacon_instant.is_none() {
                        dev.first_beacon_instant = Some(Instant::now());
                    }
                    dev.beacon_count += 1;
                    dev.last_beacon_instant = Some(Instant::now());
                    // Append to sparkline only when reading changes or sparkline is empty
                    if dev
                        .spark_temps
                        .back()
                        .map(|&t| (t - reading.temp_c).abs() > 0.01)
                        .unwrap_or(true)
                        || dev.spark_temps.len() < 2
                    {
                        if dev.spark_temps.len() >= SPARKLINE_MAX {
                            dev.spark_temps.pop_front();
                        }
                        dev.spark_temps.push_back(reading.temp_c);
                    }
                    if dev
                        .spark_hums
                        .back()
                        .map(|&h| (h - reading.humidity_pct).abs() > 0.01)
                        .unwrap_or(true)
                        || dev.spark_hums.len() < 2
                    {
                        if dev.spark_hums.len() >= SPARKLINE_MAX {
                            dev.spark_hums.pop_front();
                        }
                        dev.spark_hums.push_back(reading.humidity_pct);
                    }
                    dev.last_reading = Some(reading.clone());
                    new_device_added = m.device_order.len() > prev_len;
                    m.persist_device_meta(&reading.address);
                }
                if new_device_added {
                    self.rebuild_sensor_dropdown();
                }
                self.refresh_ui();
                self.push_tray_update();
            }
            BackendEvent::DeviceInfoUpdated {
                address,
                name,
                hardware_version,
                firmware_version,
            } => {
                {
                    let mut m = self.model.borrow_mut();
                    let dev = m.ensure_device(&address, name.as_deref());
                    if hardware_version.is_some() {
                        dev.hardware_version = hardware_version;
                    }
                    if firmware_version.is_some() {
                        dev.firmware_version = firmware_version;
                    }
                    m.persist_device_meta(&address);
                }
                self.refresh_ui();
            }
            BackendEvent::SyncStarted { .. } => {
                {
                    let mut m = self.model.borrow_mut();
                    m.syncing = true;
                    m.sync_packets = 0;
                    m.sync_stage = "Starting BLE history transfer…".to_string();
                }
                self.widgets.progress_bar.pulse();
                self.refresh_ui();
                self.push_tray_update();
            }
            BackendEvent::SyncProgress {
                packets_received,
                stage,
            } => {
                {
                    let mut m = self.model.borrow_mut();
                    m.sync_packets = packets_received;
                    m.sync_stage = stage;
                }
                self.widgets.progress_lbl.set_text(&self.model.borrow().sync_stage);
                let expected_max = (self.model.borrow().settings.sync_minutes as f64 / 6.0).max(1.0);
                if packets_received > 0 && expected_max > 0.0 {
                    let frac = (packets_received as f64 / expected_max).clamp(0.02, 0.99);
                    self.widgets.progress_bar.set_fraction(frac);
                } else {
                    self.widgets.progress_bar.pulse();
                }
            }
            BackendEvent::SyncCompleted {
                address,
                name,
                history,
                hardware_version,
                firmware_version,
            } => {
                let count = history.points.len();
                let verified = history.packets_verified;
                let missing = history.missing_readings;
                let saved_path = history_path_for(&address);
                {
                    let mut m = self.model.borrow_mut();
                    m.syncing = false;
                    m.sync_stage.clear();
                    let dev = m.ensure_device(&address, Some(&name));
                    if hardware_version.is_some() {
                        dev.hardware_version = hardware_version;
                    }
                    if firmware_version.is_some() {
                        dev.firmware_version = firmware_version;
                    }
                    m.selected_address = Some(address.to_uppercase());
                    m.settings.preferred_address = Some(address.to_uppercase());
                    m.persist_device_meta(&address);

                    let existing = if m.history_source_address.as_deref() == Some(&address) {
                        m.history_points.clone()
                    } else {
                        load_csv(&saved_path).unwrap_or_default()
                    };
                    let merged = crate::storage::merge_history(&existing, &history.points);
                    let _ = export_csv(&saved_path, &merged, Some(history.requested_at));
                    m.history_points = merged;
                    m.history_source_address = Some(address.to_uppercase());
                }
                self.rebuild_sensor_dropdown();
                self.sync_chart_from_model();
                self.refresh_ui();
                self.push_tray_update();
                let msg = if missing > 0 {
                    format!(
                        "Synced {count} readings ({verified} packets verified, {missing} gaps)."
                    )
                } else {
                    format!("Synced {count} readings ({verified} packets verified).")
                };
                self.toast(&msg);
            }
            BackendEvent::SyncFailed { error } => {
                {
                    let mut m = self.model.borrow_mut();
                    m.syncing = false;
                    m.sync_stage.clear();
                }
                self.refresh_ui();
                self.push_tray_update();
                self.toast(&format!("Sync failed: {error}"));
            }
            BackendEvent::TrayAvailable(available) => {
                self.model.borrow_mut().tray_available = available;
                self.refresh_banner();
            }
            BackendEvent::PresentWindow { activation_token } => {
                self.present_window(activation_token);
            }
            BackendEvent::TraySyncRequested => {
                self.present_window(None);
                self.start_sync();
            }
            BackendEvent::TrayToggleUnit => {
                let next = self.model.borrow().settings.temp_unit.other();
                self.set_temp_unit(next);
            }
            BackendEvent::TrayQuitRequested => {
                self.quit_app();
            }
        }
    }

    fn rebuild_sensor_dropdown(&self) {
        let (labels, sel_idx) = {
            let m = self.model.borrow();
            let labels: Vec<String> = m
                .device_order
                .iter()
                .filter_map(|addr| m.devices.get(addr).map(|d| d.name.clone()))
                .collect();
            let sel = m
                .selected_address
                .as_ref()
                .and_then(|s| m.device_order.iter().position(|a| a == s))
                .unwrap_or(0);
            (labels, sel)
        };
        let refs: Vec<&str> = labels.iter().map(|s| s.as_str()).collect();
        let list = StringList::new(&refs);
        self.widgets.sensor_dropdown.set_model(Some(&list));
        if !labels.is_empty() {
            self.widgets.sensor_dropdown.set_selected(sel_idx as u32);
        }
        self.widgets.sensor_dropdown.set_visible(labels.len() > 1);
    }

    fn sync_chart_from_model(&self) {
        let m = self.model.borrow();
        let is_dark = StyleManager::default().is_dark();
        let points = m.history_points.clone();
        let temp_unit = m.settings.temp_unit;
        let metric = m.settings.secondary_metric;
        let range = m.active_range_hours;
        let device_label = m
            .active_device()
            .map(|d| d.name.clone())
            .unwrap_or_else(|| "Govee H5075".to_string());
        drop(m);

        let has_points = !points.is_empty();
        self.widgets.empty_overlay.set_visible(!has_points);
        self.widgets.chart.update_state(|st| {
            st.points = points;
            st.temp_unit = temp_unit;
            st.secondary_metric = metric;
            st.is_dark = is_dark;
            st.device_label = device_label;
            st.apply_range_hours(range);
        });
    }

    fn refresh_banner(&self) {
        let m = self.model.borrow();
        if !m.bluetooth_powered {
            self.widgets.banner_lbl.set_text(
                m.bluetooth_message
                    .as_deref()
                    .unwrap_or("Bluetooth is turned off. Turn on Bluetooth to read live H5075 beacons."),
            );
            self.widgets.banner_revealer.set_reveal_child(true);
        } else if !m.tray_available {
            self.widgets.banner_lbl.set_text(
                "No system tray host detected. On vanilla Debian GNOME, install gnome-shell-extension-appindicator.",
            );
            self.widgets.banner_revealer.set_reveal_child(true);
        } else {
            self.widgets.banner_revealer.set_reveal_child(false);
        }
    }

    fn refresh_status_and_age(&self) {
        let m = self.model.borrow();
        let dev = m.active_device();
        let is_live = m.bluetooth_powered && dev.map(|d| d.is_live()).unwrap_or(false);

        let pill = &self.widgets.status_pill;
        pill.remove_css_class("status-live");
        pill.remove_css_class("status-syncing");
        pill.remove_css_class("status-waiting");
        pill.remove_css_class("status-error");

        if m.syncing {
            pill.set_text("● Syncing GATT…");
            pill.add_css_class("status-syncing");
        } else if !m.bluetooth_powered {
            pill.set_text("○ Bluetooth Off");
            pill.add_css_class("status-error");
        } else if is_live {
            let secs = dev
                .and_then(|d| d.last_beacon_instant)
                .map(|i| i.elapsed().as_secs())
                .unwrap_or(0);
            pill.set_text(&format!("● Live · {secs}s ago"));
            pill.add_css_class("status-live");
        } else {
            pill.set_text("○ Waiting for beacon…");
            pill.add_css_class("status-waiting");
        }

        if let Some(d) = dev {
            if let Some(ref r) = d.last_reading {
                let local_dt: DateTime<Local> = r.received_at_utc.with_timezone(&Local);
                let age = d
                    .last_beacon_instant
                    .map(|i| format_age_short(i.elapsed()))
                    .unwrap_or_default();
                self.widgets
                    .last_seen_lbl
                    .set_text(&format!("{} · {age}", local_dt.format("%H:%M:%S")));
            }
        }
    }

    fn refresh_ui(&self) {
        self.refresh_banner();
        self.refresh_status_and_age();

        let m = self.model.borrow();
        let unit = m.settings.temp_unit;
        let dev = m.active_device();

        // Progress strip & sync button sensitivity
        self.widgets.progress_revealer.set_reveal_child(m.syncing);
        if m.syncing {
            self.widgets.progress_lbl.set_text(&m.sync_stage);
        }
        self.widgets
            .sync_btn
            .set_sensitive(!m.syncing && m.bluetooth_powered);
        self.widgets.sync_btn.set_label(if m.syncing {
            "Syncing…"
        } else {
            "Retrieve All History"
        });

        // Compute fallback reading from latest history point when no live beacon has arrived yet
        let live_reading = dev.and_then(|d| d.last_reading.as_ref());
        let fallback_hist = m.history_points.last();
        let current_th = live_reading
            .map(|r| (r.temp_c, r.humidity_pct))
            .or_else(|| fallback_hist.map(|p| (p.temp_c, p.humidity_pct)));

        // Hero Temperature & Humidity cards
        self.widgets.temp_unit_lbl.set_text(unit.symbol());
        if let Some((temp_c, hum_pct)) = current_th {
            let psy = Psychrometrics::from_reading(temp_c, hum_pct);

            self.widgets
                .temp_value_lbl
                .set_text(&format!("{:.1}", unit.convert(temp_c)));
            self.widgets
                .temp_alt_lbl
                .set_text(&unit.other().format_temp(temp_c));

            self.widgets
                .hum_value_lbl
                .set_text(&format!("{hum_pct:.1}"));
            set_badge(
                &self.widgets.hum_comfort_lbl,
                psy.comfort.label(),
                psy.comfort.css_class(),
            );
            self.widgets.hum_comfort_lbl.set_visible(true);

            self.widgets
                .dew_lbl
                .set_text(&unit.format_temp(psy.dew_point_c));
            self.widgets
                .feels_lbl
                .set_text(&unit.format_temp(psy.apparent_temp_c));
            self.widgets
                .wetbulb_lbl
                .set_text(&unit.format_temp(psy.wet_bulb_c));
            self.widgets
                .abs_hum_lbl
                .set_text(&format!("{:.1} g/m³", psy.absolute_humidity_g_m3));
            self.widgets
                .vpd_lbl
                .set_text(&format!("{:.2} kPa", psy.vpd_kpa));
            set_badge(
                &self.widgets.mold_badge_lbl,
                psy.mold_risk.label(),
                psy.mold_risk.css_class(),
            );
        } else {
            self.widgets.temp_value_lbl.set_text("—");
            self.widgets.temp_alt_lbl.set_text("—");
            self.widgets.hum_value_lbl.set_text("—");
            self.widgets.hum_comfort_lbl.set_visible(false);
            self.widgets.dew_lbl.set_text("—");
            self.widgets.feels_lbl.set_text("—");
            self.widgets.wetbulb_lbl.set_text("—");
            self.widgets.abs_hum_lbl.set_text("—");
            self.widgets.vpd_lbl.set_text("—");
            self.widgets.mold_badge_lbl.set_text("—");
        }

        // Low / Mean / High stats & 1h trend from history
        if let Some(summary) = summarize_last_24h(&m.history_points) {
            self.widgets.temp_stats_lbl.set_text(&format!(
                "24h  Low {} · Avg {} · High {}",
                unit.format_temp(summary.t_min),
                unit.format_temp(summary.t_mean),
                unit.format_temp(summary.t_max)
            ));
            self.widgets.hum_stats_lbl.set_text(&format!(
                "24h  {:.0}%–{:.0}% (avg {:.0}%)",
                summary.h_min, summary.h_max, summary.h_mean
            ));
            if let Some(rate) = summary.h_trend {
                let sign = if rate >= 0.0 { "+" } else { "" };
                self.widgets
                    .hum_trend_lbl
                    .set_text(&format!("{sign}{rate:.1}%/h"));
            } else {
                self.widgets.hum_trend_lbl.set_text("");
            }
        } else {
            let note = if live_reading.is_some() {
                "Sync history for 24h range"
            } else {
                "Waiting for sensor…"
            };
            self.widgets.temp_stats_lbl.set_text(note);
            self.widgets.hum_stats_lbl.set_text(note);
            self.widgets.hum_trend_lbl.set_text("");
        }

        // Radio / Device Card
        if let Some(d) = dev {
            self.widgets.device_name_lbl.set_text(&d.name);
            self.widgets.device_mac_lbl.set_text(&d.address);
            let fw_hw = match (&d.firmware_version, &d.hardware_version) {
                (Some(fw), Some(hw)) => format!("{fw} / {hw}"),
                (Some(fw), None) => format!("FW {fw}"),
                (None, Some(hw)) => format!("HW {hw}"),
                (None, None) => "Sync to read".to_string(),
            };
            self.widgets.fw_hw_lbl.set_text(&fw_hw);
        } else {
            self.widgets.device_name_lbl.set_text("No sensor yet");
            self.widgets.device_mac_lbl.set_text("—");
            self.widgets.fw_hw_lbl.set_text("Sync to read");
        }

        if let Some(r) = live_reading {
            self.widgets
                .battery_lbl
                .set_text(&format!("{}%", r.battery_pct));
            self.widgets.battery_bar.set_value(r.battery_pct as f64);
            if let Some(rssi) = r.rssi {
                let (qual, bars) = rssi_quality(rssi);
                self.widgets
                    .rssi_lbl
                    .set_text(&format!("{rssi} dBm · {qual}"));
                for (i, bar) in self.widgets.signal_bars.iter().enumerate() {
                    bar.remove_css_class("signal-bar-active");
                    bar.remove_css_class("signal-bar-inactive");
                    bar.add_css_class(if (i as u8) < bars {
                        "signal-bar-active"
                    } else {
                        "signal-bar-inactive"
                    });
                }
            } else {
                self.widgets.rssi_lbl.set_text("—");
            }
        } else {
            self.widgets.battery_lbl.set_text("—");
            self.widgets.battery_bar.set_value(0.0);
            self.widgets.rssi_lbl.set_text("—");
            for bar in &self.widgets.signal_bars {
                bar.remove_css_class("signal-bar-active");
                bar.add_css_class("signal-bar-inactive");
            }
        }

        // Chart subtitle
        if let (Some(first), Some(last)) = (m.history_points.first(), m.history_points.last()) {
            self.widgets.chart_subtitle_lbl.set_text(&format!(
                "{} – {}  ·  {} readings",
                first.local_datetime().format("%d %b %Y, %H:%M"),
                last.local_datetime().format("%d %b %Y, %H:%M"),
                m.history_points.len()
            ));
        } else {
            self.widgets
                .chart_subtitle_lbl
                .set_text("No history loaded yet");
        }

        self.widgets.temp_spark.queue_draw();
        self.widgets.hum_spark.queue_draw();
    }

    fn show_import_csv_dialog(&self) {
        let dialog = FileChooserNative::new(
            Some("Import H5075 History CSV"),
            Some(&self.widgets.window),
            FileChooserAction::Open,
            Some("Import"),
            Some("Cancel"),
        );
        let filter = FileFilter::new();
        filter.set_name(Some("CSV files (*.csv)"));
        filter.add_pattern("*.csv");
        dialog.add_filter(&filter);

        let c = self.clone();
        dialog.connect_response(move |dlg, resp| {
            if resp == ResponseType::Accept {
                if let Some(file) = dlg.file() {
                    if let Some(path) = file.path() {
                        match load_csv(&path) {
                            Ok(pts) if !pts.is_empty() => {
                                let count = pts.len();
                                c.model.borrow_mut().history_points = pts;
                                c.sync_chart_from_model();
                                c.refresh_ui();
                                c.toast(&format!("Imported {count} readings from CSV."));
                            }
                            Ok(_) => c.toast("No valid H5075 readings found in that CSV."),
                            Err(e) => c.toast(&format!("Import failed: {e}")),
                        }
                    }
                }
            }
            dlg.destroy();
        });
        dialog.show();
    }

    fn show_export_csv_dialog(&self) {
        if self.model.borrow().history_points.is_empty() {
            self.toast("No history readings to export yet.");
            return;
        }
        let dialog = FileChooserNative::new(
            Some("Export H5075 History CSV"),
            Some(&self.widgets.window),
            FileChooserAction::Save,
            Some("Save"),
            Some("Cancel"),
        );
        dialog.set_current_name(&format!("h5075_{}.csv", Local::now().format("%Y%m%d_%H%M%S")));

        let c = self.clone();
        dialog.connect_response(move |dlg, resp| {
            if resp == ResponseType::Accept {
                if let Some(path) = dlg.file().and_then(|f| f.path()) {
                    let pts = c.model.borrow().history_points.clone();
                    match export_csv(&path, &pts, None) {
                        Ok(()) => c.toast(&format!("Exported {} readings to CSV.", pts.len())),
                        Err(e) => c.toast(&format!("Export failed: {e}")),
                    }
                }
            }
            dlg.destroy();
        });
        dialog.show();
    }

    fn show_export_png_dialog(&self) {
        if self.model.borrow().history_points.is_empty() {
            self.toast("No history readings to render yet.");
            return;
        }
        let dialog = FileChooserNative::new(
            Some("Save Chart as High-DPI PNG"),
            Some(&self.widgets.window),
            FileChooserAction::Save,
            Some("Save"),
            Some("Cancel"),
        );
        dialog.set_current_name(&format!(
            "h5075_chart_{}.png",
            Local::now().format("%Y%m%d_%H%M%S")
        ));

        let c = self.clone();
        dialog.connect_response(move |dlg, resp| {
            if resp == ResponseType::Accept {
                if let Some(path) = dlg.file().and_then(|f| f.path()) {
                    let snap = c.widgets.chart.state_snapshot();
                    match export_chart_png(&path, &snap) {
                        Ok(()) => c.toast("Saved high-DPI chart PNG."),
                        Err(e) => c.toast(&format!("PNG export failed: {e}")),
                    }
                }
            }
            dlg.destroy();
        });
        dialog.show();
    }

    pub(crate) fn main_window(&self) -> ApplicationWindow {
        self.widgets.window.clone()
    }

    pub(crate) fn inject_event_for_preview(&self, ev: BackendEvent) {
        self.handle_backend_event(ev);
    }

    pub(crate) fn set_preview_state(
        &self,
        theme: ThemeMode,
        range_hours: Option<u32>,
        secondary_metric: SecondaryMetric,
        beacon_count: Option<u64>,
    ) {
        apply_theme_mode(theme);
        {
            let mut m = self.model.borrow_mut();
            m.settings.theme_mode = theme;
            m.settings.chart_range_hours = range_hours;
            m.active_range_hours = range_hours;
            m.settings.secondary_metric = secondary_metric;
            if let Some(cnt) = beacon_count {
                if let Some(addr) = m.selected_address.clone() {
                    if let Some(dev) = m.devices.get_mut(&addr) {
                        dev.beacon_count = cnt;
                        dev.first_beacon_instant =
                            Some(Instant::now() - Duration::from_secs(cnt * 2));
                        dev.last_beacon_instant = Some(Instant::now());
                        let temps = [
                            23.1, 23.1, 23.2, 23.2, 23.3, 23.3, 23.4, 23.4, 23.5, 23.4, 23.5,
                            23.6, 23.6, 23.7, 23.7, 23.8, 23.7, 23.7, 23.8, 23.8, 23.9, 23.8,
                            23.8, 23.8,
                        ];
                        let hums = [
                            50.1, 50.0, 49.8, 49.7, 49.5, 49.6, 49.3, 49.1, 49.0, 49.2, 48.9,
                            48.8, 48.7, 48.8, 48.6, 48.5, 48.7, 48.6, 48.5, 48.4, 48.3, 48.4,
                            48.4, 48.4,
                        ];
                        dev.spark_temps = temps.into_iter().collect();
                        dev.spark_hums = hums.into_iter().collect();
                    }
                }
            }
        }
        self.widgets
            .metric_dropdown
            .set_selected(secondary_metric.as_index());
        for (hrs, btn) in &self.widgets.range_buttons {
            btn.set_active(*hrs == range_hours);
        }
        self.sync_chart_from_model();
        self.refresh_ui();
    }

    pub(crate) fn chart_state_snapshot(&self) -> crate::chart::ChartState {
        self.widgets.chart.state_snapshot()
    }

    pub(crate) fn quit_preview(&self) {
        self.quit_app();
    }

    pub(crate) fn build_preferences_window(&self) -> AdwWindow {
        let win = AdwWindow::builder()
            .title("Sensor Details & Preferences")
            .transient_for(&self.widgets.window)
            .modal(true)
            .default_width(520)
            .default_height(820)
            .build();

        let header = HeaderBar::new();
        let page = PreferencesPage::new();

        // Group 1: Preferences
        let pref_group = PreferencesGroup::builder()
            .title("Appearance, Tray &amp; Behavior")
            .build();

        let theme_row = ActionRow::builder()
            .title("Appearance")
            .subtitle("Follow Ubuntu theme or choose Light / Dark")
            .build();
        let theme_items = StringList::new(&["Follow System", "Light", "Dark"]);
        let theme_dd = DropDown::new(Some(theme_items), gtk4::Expression::NONE);
        theme_dd.set_valign(Align::Center);
        theme_dd.set_selected(self.model.borrow().settings.theme_mode.as_index());
        {
            let c = self.clone();
            theme_dd.connect_selected_notify(move |dd| {
                let mode = ThemeMode::from_index(dd.selected());
                {
                    let mut m = c.model.borrow_mut();
                    m.settings.theme_mode = mode;
                    let _ = save_settings(&m.settings);
                }
                apply_theme_mode(mode);
            });
        }
        theme_row.add_suffix(&theme_dd);
        pref_group.add(&theme_row);

        let tray_row = ActionRow::builder()
            .title("Tray Display Style")
            .subtitle("Auto uses panel text on Ubuntu GNOME &amp; badge on KDE")
            .build();
        let tray_items = StringList::new(&["Auto", "Icon + Text Label", "Compact Badge Icon"]);
        let tray_dd = DropDown::new(Some(tray_items), gtk4::Expression::NONE);
        tray_dd.set_valign(Align::Center);
        tray_dd.set_selected(self.model.borrow().settings.tray_mode.as_index());
        {
            let c = self.clone();
            tray_dd.connect_selected_notify(move |dd| {
                let mode = TrayMode::from_index(dd.selected());
                {
                    let mut m = c.model.borrow_mut();
                    m.settings.tray_mode = mode;
                    let _ = save_settings(&m.settings);
                }
                c.push_tray_update();
            });
        }
        tray_row.add_suffix(&tray_dd);
        pref_group.add(&tray_row);

        let close_row = ActionRow::builder()
            .title("Keep Running in Tray")
            .subtitle("Closing the window hides it while BLE scanning continues")
            .build();
        let close_switch = Switch::new();
        close_switch.set_valign(Align::Center);
        close_switch.set_active(self.model.borrow().settings.close_to_tray);
        {
            let c = self.clone();
            close_switch.connect_active_notify(move |sw| {
                let mut m = c.model.borrow_mut();
                m.settings.close_to_tray = sw.is_active();
                let _ = save_settings(&m.settings);
            });
        }
        close_row.add_suffix(&close_switch);
        pref_group.add(&close_row);

        let autostart_row = ActionRow::builder()
            .title("Launch at Login")
            .subtitle("Start minimized in the system tray when signing in")
            .build();
        let autostart_switch = Switch::new();
        autostart_switch.set_valign(Align::Center);
        autostart_switch.set_active(is_autostart_enabled());
        {
            let c = self.clone();
            autostart_switch.connect_active_notify(move |sw| {
                if let Err(err) = set_autostart_enabled(sw.is_active()) {
                    c.toast(&format!("Could not update login autostart: {err}"));
                }
            });
        }
        autostart_row.add_suffix(&autostart_switch);
        pref_group.add(&autostart_row);
        page.add(&pref_group);

        // Group 2: Live Sensor Diagnostics
        let diag_group = PreferencesGroup::builder().title("Sensor Diagnostics").build();
        let m = self.model.borrow();
        let dev = m.active_device();
        let add_kv = |k: &str, v: String| {
            let row = ActionRow::builder().title(k).subtitle(&v).build();
            diag_group.add(&row);
        };
        add_kv(
            "Device Name",
            dev.map(|d| d.name.clone()).unwrap_or_else(|| "—".into()),
        );
        add_kv(
            "Bluetooth MAC",
            dev.map(|d| d.address.clone()).unwrap_or_else(|| "—".into()),
        );
        add_kv(
            "Hardware Version",
            dev.and_then(|d| d.hardware_version.clone())
                .unwrap_or_else(|| "Unknown (sync history to read)".into()),
        );
        add_kv(
            "Firmware Version",
            dev.and_then(|d| d.firmware_version.clone())
                .unwrap_or_else(|| "Unknown (sync history to read)".into()),
        );
        add_kv(
            "Raw 0xEC88 Payload",
            dev.and_then(|d| d.last_reading.as_ref().map(|r| r.raw_hex.clone()))
                .unwrap_or_else(|| "—".into()),
        );
        add_kv(
            "Beacons Received (Session)",
            dev.map(|d| {
                let avg = d
                    .avg_interval_secs()
                    .map(|s| format!(" · avg every {s:.1}s"))
                    .unwrap_or_default();
                format!("{}{avg}", d.beacon_count)
            })
            .unwrap_or_else(|| "0".into()),
        );
        add_kv(
            "Local History Storage",
            m.history_source_address
                .as_deref()
                .map(|a| history_path_for(a).display().to_string())
                .unwrap_or_else(|| crate::storage::data_dir().display().to_string()),
        );
        drop(m);
        page.add(&diag_group);

        let outer = GtkBox::new(Orientation::Vertical, 0);
        outer.append(&header);
        outer.append(&page);
        win.set_content(Some(&outer));
        win
    }

    fn show_preferences_window(&self) {
        self.build_preferences_window().present();
    }

    fn show_about_window(&self) {
        let about = AboutWindow::builder()
            .transient_for(&self.widgets.window)
            .modal(true)
            .application_name("H5075 Monitor")
            .application_icon("io.github.h5075.Monitor")
            .developer_name("Denys Fedoryshchenko")
            .version(env!("CARGO_PKG_VERSION"))
            .website("https://github.com/nuclearcat/h5075")
            .issue_url("https://github.com/nuclearcat/h5075/issues")
            .license_type(gtk4::License::MitX11)
            .comments(
                "Native Ubuntu & Debian Bluetooth Low Energy tray monitor, psychrometric \
                 dashboard, and verified 20-day history plotter for Govee H5075 thermo-hygrometers.",
            )
            .build();
        about.present();
    }
}

fn set_badge(lbl: &Label, text: &str, css_class: &str) {
    for cls in [
        "badge-optimal",
        "badge-warn",
        "badge-humid",
        "badge-cool",
        "badge-warm",
        "badge-danger",
    ] {
        lbl.remove_css_class(cls);
    }
    lbl.set_text(text);
    lbl.add_css_class(css_class);
}

fn format_age_short(d: Duration) -> String {
    let s = d.as_secs();
    if s < 60 {
        format!("{s}s ago")
    } else if s < 3600 {
        format!("{}m ago", s / 60)
    } else {
        format!("{}h ago", s / 3600)
    }
}

struct Summary24h {
    t_min: f64,
    t_mean: f64,
    t_max: f64,
    h_min: f64,
    h_mean: f64,
    h_max: f64,
    h_trend: Option<f64>,
}

fn summarize_last_24h(points: &[HistoryPoint]) -> Option<Summary24h> {
    let last = points.last()?;
    let cutoff = last.timestamp_unix - 24 * 3600;
    let start_idx = points.partition_point(|p| p.timestamp_unix < cutoff);
    let slice = &points[start_idx..];
    if slice.is_empty() {
        return None;
    }
    let mut t_min = slice[0].temp_c;
    let mut t_max = t_min;
    let mut t_sum = 0.0;
    let mut h_min = slice[0].humidity_pct;
    let mut h_max = h_min;
    let mut h_sum = 0.0;
    for p in slice {
        t_min = t_min.min(p.temp_c);
        t_max = t_max.max(p.temp_c);
        t_sum += p.temp_c;
        h_min = h_min.min(p.humidity_pct);
        h_max = h_max.max(p.humidity_pct);
        h_sum += p.humidity_pct;
    }
    let n = slice.len() as f64;

    // 1-hour humidity trend rate
    let h_trend = {
        let hour_cutoff = last.timestamp_unix - 3600;
        let idx = slice.partition_point(|p| p.timestamp_unix < hour_cutoff);
        let earlier = &slice[idx];
        let dt_hours = (last.timestamp_unix - earlier.timestamp_unix) as f64 / 3600.0;
        if dt_hours >= 0.25 {
            Some((last.humidity_pct - earlier.humidity_pct) / dt_hours)
        } else {
            None
        }
    };

    Some(Summary24h {
        t_min,
        t_mean: t_sum / n,
        t_max,
        h_min,
        h_mean: h_sum / n,
        h_max,
        h_trend,
    })
}
