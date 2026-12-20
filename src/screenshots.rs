use std::f64::consts::PI;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use cairo::{Context as CairoCtx, Format, ImageSurface};
use chrono::Utc;
use gtk4::glib;
use gtk4::prelude::*;

use crate::ble::{BackendEvent, LiveReading};
use crate::chart::export_chart_png;
use crate::icon_render::{render_badge_single, render_thermometer_single, SniPixmap};
use crate::storage::{SecondaryMetric, ThemeMode};
use crate::ui::GuiController;

const SAMPLE_ADDRESS: &str = "A4:C1:38:1A:2B:3C";
const SAMPLE_NAME: &str = "GVH5075_2B3C";

pub fn run_screenshot_sequence(ctrl: GuiController, out_dir: PathBuf) {
    if let Err(err) = fs::create_dir_all(&out_dir) {
        eprintln!("Failed to create screenshot dir {}: {err}", out_dir.display());
        ctrl.quit_preview();
        return;
    }

    // Inject realistic live sensor telemetry + device info
    ctrl.inject_event_for_preview(BackendEvent::TrayAvailable(true));
    ctrl.inject_event_for_preview(BackendEvent::AdapterState {
        powered: true,
        adapter_path: Some("/org/bluez/hci0".to_string()),
        message: None,
    });
    ctrl.inject_event_for_preview(BackendEvent::LiveBeacon(LiveReading {
        address: SAMPLE_ADDRESS.to_string(),
        name: SAMPLE_NAME.to_string(),
        temp_c: 23.8,
        humidity_pct: 48.4,
        battery_pct: 96,
        rssi: Some(-61),
        raw_hex: "00 03 a3 94 60 00".to_string(),
        received_at_utc: Utc::now(),
    }));
    ctrl.inject_event_for_preview(BackendEvent::DeviceInfoUpdated {
        address: SAMPLE_ADDRESS.to_string(),
        name: Some(SAMPLE_NAME.to_string()),
        hardware_version: Some("1.03.02".to_string()),
        firmware_version: Some("1.04.07".to_string()),
    });
    ctrl.set_preview_state(ThemeMode::Light, None, SecondaryMetric::Humidity, Some(142));

    // Render tray showcase card immediately via Cairo
    let tray_path = out_dir.join("tray-ubuntu-panel.png");
    if let Err(err) = render_tray_showcase_png(&tray_path) {
        eprintln!("Failed to render {}: {err:#}", tray_path.display());
    } else {
        println!("Saved {}", tray_path.display());
    }

    // Step 1: Light dashboard (wait until GTK4/Broadway finishes initial render node)
    ctrl.set_preview_state(ThemeMode::Light, None, SecondaryMetric::Humidity, Some(142));
    let out1 = out_dir.clone();
    let ctrl1 = ctrl.clone();
    let light_win = ctrl.main_window();
    let light_path = out1.join("dashboard-light.png");
    capture_when_ready(light_win.upcast(), light_path, 40, move |res| {
        if let Err(err) = res {
            eprintln!("Failed to capture dashboard-light.png: {err:#}");
        }

        // Export High-DPI chart PNG
        let chart_path = out1.join("chart-export-hd.png");
        let snap = ctrl1.chart_state_snapshot();
        if let Err(err) = export_chart_png(&chart_path, &snap) {
            eprintln!("Failed to export {}: {err:#}", chart_path.display());
        } else {
            println!("Saved {}", chart_path.display());
        }

        // Step 2: Switch to Dark dashboard with 24h Dew Point view
        ctrl1.set_preview_state(
            ThemeMode::Dark,
            Some(24),
            SecondaryMetric::DewPoint,
            Some(142),
        );
        let out2 = out1.clone();
        let ctrl2 = ctrl1.clone();
        glib::timeout_add_local_once(Duration::from_millis(450), move || {
            let dark_win = ctrl2.main_window();
            let dark_path = out2.join("dashboard-dark.png");
            capture_when_ready(dark_win.upcast(), dark_path, 25, move |res2| {
                if let Err(err) = res2 {
                    eprintln!("Failed to capture dashboard-dark.png: {err:#}");
                }

                // Step 3: Preferences & Diagnostics window in Light mode
                ctrl2.set_preview_state(
                    ThemeMode::Light,
                    None,
                    SecondaryMetric::Humidity,
                    Some(142),
                );
                let prefs_win = ctrl2.build_preferences_window();
                prefs_win.present();
                let prefs_win_close = prefs_win.clone();
                let out3 = out2.clone();
                let ctrl3 = ctrl2.clone();
                glib::timeout_add_local_once(Duration::from_millis(400), move || {
                    let prefs_path = out3.join("preferences-diagnostics.png");
                    capture_when_ready(prefs_win.upcast(), prefs_path, 25, move |res3| {
                        if let Err(err) = res3 {
                            eprintln!("Failed to capture preferences-diagnostics.png: {err:#}");
                        }
                        prefs_win_close.close();
                        ctrl3.quit_preview();
                    });
                });
            });
        });
    });
}

fn capture_when_ready(
    widget: gtk4::Widget,
    path: PathBuf,
    attempts_left: u32,
    on_done: impl FnOnce(Result<()>) + 'static,
) {
    let paintable = gtk4::WidgetPaintable::new(Some(&widget));
    let on_done = std::rc::Rc::new(std::cell::RefCell::new(Some(on_done)));
    let remaining = std::rc::Rc::new(std::cell::Cell::new(attempts_left));

    glib::timeout_add_local(Duration::from_millis(150), move || {
        widget.queue_draw();
        let w = widget.width();
        let h = widget.height();
        if w > 0 && h > 0 {
            let snapshot = gtk4::Snapshot::new();
            paintable.snapshot(&snapshot, w as f64, h as f64);
            if let Some(node) = snapshot.to_node() {
                let res = (|| -> Result<()> {
                    let renderer = widget
                        .native()
                        .and_then(|n| n.renderer())
                        .context("No GSK renderer attached to window")?;
                    let bounds = gtk4::graphene::Rect::new(0.0, 0.0, w as f32, h as f32);
                    let texture = renderer.render_texture(&node, Some(&bounds));
                    texture
                        .save_to_png(&path)
                        .with_context(|| format!("save_to_png failed for {}", path.display()))?;
                    println!("Saved {}", path.display());
                    Ok(())
                })();
                if let Some(cb) = on_done.borrow_mut().take() {
                    cb(res);
                }
                return glib::ControlFlow::Break;
            }
        }
        let left = remaining.get().saturating_sub(1);
        remaining.set(left);
        if left == 0 {
            if let Some(cb) = on_done.borrow_mut().take() {
                cb(Err(anyhow::anyhow!(
                    "Timed out waiting for render node ({w}x{h})"
                )));
            }
            glib::ControlFlow::Break
        } else {
            glib::ControlFlow::Continue
        }
    });
}

fn sni_pixmap_to_surface(pixmap: &SniPixmap) -> Result<ImageSurface> {
    let (w, h, ref src) = *pixmap;
    let mut surface = ImageSurface::create(Format::ARgb32, w, h)?;
    let stride = surface.stride() as usize;
    {
        let mut data = surface.data()?;
        for y in 0..h as usize {
            let row = &mut data[y * stride..y * stride + (w as usize) * 4];
            let srow = &src[y * (w as usize) * 4..(y + 1) * (w as usize) * 4];
            for (dst_px, src_px) in row.chunks_exact_mut(4).zip(srow.chunks_exact(4)) {
                let (a, r, g, b) = (src_px[0], src_px[1], src_px[2], src_px[3]);
                let af = a as f64 / 255.0;
                let pr = (r as f64 * af).round().clamp(0.0, 255.0) as u8;
                let pg = (g as f64 * af).round().clamp(0.0, 255.0) as u8;
                let pb = (b as f64 * af).round().clamp(0.0, 255.0) as u8;
                #[cfg(target_endian = "little")]
                {
                    dst_px[0] = pb;
                    dst_px[1] = pg;
                    dst_px[2] = pr;
                    dst_px[3] = a;
                }
                #[cfg(target_endian = "big")]
                {
                    dst_px[0] = a;
                    dst_px[1] = pr;
                    dst_px[2] = pg;
                    dst_px[3] = pb;
                }
            }
        }
    }
    Ok(surface)
}

#[allow(clippy::too_many_arguments)]
fn draw_text(
    cr: &CairoCtx,
    text: &str,
    x: f64,
    y: f64,
    size_px: f64,
    weight: pango::Weight,
    rgba: (f64, f64, f64, f64),
    align_x: f64,
    align_y: f64,
) {
    let layout = pangocairo::functions::create_layout(cr);
    let mut font = pango::FontDescription::new();
    font.set_family("Sans");
    font.set_weight(weight);
    font.set_absolute_size(size_px * pango::SCALE as f64);
    layout.set_font_description(Some(&font));
    layout.set_text(text);
    let (tw, th) = layout.pixel_size();
    cr.move_to(x - tw as f64 * align_x, y - th as f64 * align_y);
    cr.set_source_rgba(rgba.0, rgba.1, rgba.2, rgba.3);
    pangocairo::functions::show_layout(cr, &layout);
}

fn rounded_rect(cr: &CairoCtx, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w / 2.0).min(h / 2.0);
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -PI / 2.0, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, PI / 2.0);
    cr.arc(x + r, y + h - r, r, PI / 2.0, PI);
    cr.arc(x + r, y + r, r, PI, 3.0 * PI / 2.0);
    cr.close_path();
}

fn draw_card(cr: &CairoCtx, x: f64, y: f64, w: f64, h: f64, r: f64) {
    rounded_rect(cr, x, y + 3.0, w, h, r);
    cr.set_source_rgba(0.05, 0.08, 0.14, 0.07);
    let _ = cr.fill();

    rounded_rect(cr, x, y, w, h, r);
    cr.set_source_rgb(1.0, 1.0, 1.0);
    let _ = cr.fill_preserve();
    cr.set_source_rgba(0.08, 0.12, 0.18, 0.10);
    cr.set_line_width(1.0);
    let _ = cr.stroke();
}

fn paint_pixmap(cr: &CairoCtx, pixmap: &SniPixmap, x: f64, y: f64, draw_size: f64) -> Result<()> {
    let surf = sni_pixmap_to_surface(pixmap)?;
    let scale = draw_size / pixmap.0 as f64;
    cr.save()?;
    cr.translate(x, y);
    cr.scale(scale, scale);
    cr.set_source_surface(&surf, 0.0, 0.0)?;
    cr.paint()?;
    cr.restore()?;
    Ok(())
}

fn render_tray_showcase_png(path: &Path) -> Result<()> {
    let logical_w = 820.0;
    let logical_h = 338.0;
    let scale = 2.0;

    let surface = ImageSurface::create(
        Format::ARgb32,
        (logical_w * scale) as i32,
        (logical_h * scale) as i32,
    )?;
    let cr = CairoCtx::new(&surface)?;
    cr.scale(scale, scale);

    // Subtle light backdrop
    cr.set_source_rgb(0.953, 0.961, 0.973);
    cr.paint()?;

    // ---- Left Showcase Card: Ubuntu GNOME Top Bar + Open Menu ----
    draw_card(&cr, 20.0, 20.0, 412.0, 298.0, 16.0);
    draw_text(
        &cr,
        "UBUNTU GNOME TOP BAR (XAYATANALABEL)",
        38.0,
        42.0,
        10.5,
        pango::Weight::Bold,
        (0.32, 0.38, 0.46, 1.0),
        0.0,
        0.5,
    );

    // Simulated GNOME dark top bar
    rounded_rect(&cr, 38.0, 58.0, 376.0, 36.0, 9.0);
    cr.set_source_rgb(0.11, 0.12, 0.14);
    let _ = cr.fill();
    draw_text(
        &cr,
        "Dec 20  22:45",
        130.0,
        76.0,
        12.0,
        pango::Weight::Semibold,
        (0.92, 0.94, 0.96, 0.92),
        0.5,
        0.5,
    );

    // Active highlight pill behind tray icon + live text
    rounded_rect(&cr, 266.0, 62.0, 82.0, 28.0, 14.0);
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.14);
    let _ = cr.fill();
    let live_icon = render_thermometer_single(44, Some(23.8), false);
    paint_pixmap(&cr, &live_icon, 273.0, 66.0, 20.0)?;
    draw_text(
        &cr,
        "23.8°C",
        297.0,
        76.0,
        12.0,
        pango::Weight::Bold,
        (0.98, 0.99, 1.0, 1.0),
        0.0,
        0.5,
    );

    // Small trailing GNOME status dot cluster
    for (i, alpha) in [0.75, 0.55, 0.85].iter().enumerate() {
        cr.set_source_rgba(0.92, 0.94, 0.96, *alpha);
        cr.arc(366.0 + i as f64 * 14.0, 76.0, 3.0, 0.0, 2.0 * PI);
        let _ = cr.fill();
    }

    // Open DBusMenu popup card underneath
    rounded_rect(&cr, 98.0, 102.0, 290.0, 198.0, 12.0);
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.18);
    let _ = cr.fill();
    rounded_rect(&cr, 98.0, 100.0, 290.0, 198.0, 12.0);
    cr.set_source_rgb(0.16, 0.17, 0.19);
    let _ = cr.fill_preserve();
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.12);
    cr.set_line_width(1.0);
    let _ = cr.stroke();

    type MenuRow<'a> = (&'a str, f64, pango::Weight, (f64, f64, f64, f64));
    let rows: [MenuRow<'_>; 8] = [
        ("Open H5075 Monitor", 118.0, pango::Weight::Semibold, (0.98, 0.99, 1.0, 1.0)),
        ("GVH5075_2B3C · Live BLE", 143.0, pango::Weight::Medium, (0.35, 0.86, 0.72, 1.0)),
        ("Temperature: 23.8 °C  (74.8 °F)", 164.0, pango::Weight::Normal, (0.86, 0.89, 0.92, 0.90)),
        ("Humidity: 48.4% RH · Dew Pt: 12.2 °C", 183.0, pango::Weight::Normal, (0.86, 0.89, 0.92, 0.82)),
        ("Battery: 96% · Signal: -61 dBm", 202.0, pango::Weight::Normal, (0.86, 0.89, 0.92, 0.82)),
        ("Retrieve All History", 229.0, pango::Weight::Medium, (0.98, 0.99, 1.0, 0.96)),
        ("Display in Fahrenheit (°F)", 251.0, pango::Weight::Normal, (0.92, 0.94, 0.96, 0.90)),
        ("Quit", 278.0, pango::Weight::Normal, (0.92, 0.94, 0.96, 0.88)),
    ];
    for (text, y, weight, col) in rows {
        draw_text(&cr, text, 114.0, y, 11.2, weight, col, 0.0, 0.5);
    }
    // Menu separators
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.10);
    cr.set_line_width(1.0);
    for sy in [131.0, 216.0, 265.0] {
        cr.move_to(110.0, sy);
        cr.line_to(376.0, sy);
        let _ = cr.stroke();
    }

    // ---- Right Top Card: Stale / Offline Safeguard ----
    draw_card(&cr, 452.0, 20.0, 348.0, 140.0, 16.0);
    draw_text(
        &cr,
        "STALE / OFFLINE SAFEGUARD",
        470.0,
        42.0,
        10.5,
        pango::Weight::Bold,
        (0.32, 0.38, 0.46, 1.0),
        0.0,
        0.5,
    );
    rounded_rect(&cr, 470.0, 58.0, 312.0, 36.0, 9.0);
    cr.set_source_rgb(0.11, 0.12, 0.14);
    let _ = cr.fill();
    let stale_icon = render_thermometer_single(44, None, false);
    paint_pixmap(&cr, &stale_icon, 484.0, 66.0, 20.0)?;
    draw_text(
        &cr,
        "(panel text cleared)",
        514.0,
        76.0,
        11.2,
        pango::Weight::Medium,
        (0.66, 0.71, 0.78, 0.85),
        0.0,
        0.5,
    );
    draw_text(
        &cr,
        "When Bluetooth is turned off or no fresh BLE beacon arrives\nwithin 60 seconds, the panel label clears automatically so\nstale readings are never misrepresented as live.",
        470.0,
        125.0,
        10.8,
        pango::Weight::Normal,
        (0.34, 0.40, 0.48, 1.0),
        0.0,
        0.5,
    );

    // ---- Right Bottom Card: Compact Badge Mode ----
    draw_card(&cr, 452.0, 178.0, 348.0, 140.0, 16.0);
    draw_text(
        &cr,
        "COMPACT BADGE MODE (KDE / LXQT / SWAY)",
        470.0,
        200.0,
        10.5,
        pango::Weight::Bold,
        (0.32, 0.38, 0.46, 1.0),
        0.0,
        0.5,
    );
    rounded_rect(&cr, 470.0, 216.0, 312.0, 42.0, 9.0);
    cr.set_source_rgb(0.11, 0.12, 0.14);
    let _ = cr.fill();
    let badges: [(&str, f64, &str, f64); 3] = [
        ("14°", 14.2, "Cool", 500.0),
        ("24°", 23.8, "Optimal", 596.0),
        ("29°", 29.1, "Warm", 692.0),
    ];
    for (lbl, temp, caption, bx) in badges {
        let pm = render_badge_single(64, lbl, temp, false);
        paint_pixmap(&cr, &pm, bx, 223.0, 28.0)?;
        draw_text(
            &cr,
            caption,
            bx + 36.0,
            237.0,
            10.8,
            pango::Weight::Medium,
            (0.86, 0.90, 0.95, 0.90),
            0.0,
            0.5,
        );
    }
    draw_text(
        &cr,
        "Color-coded badges automatically engage on desktops that\ndo not render XAyatanaLabel text (selectable in Preferences).",
        470.0,
        287.0,
        10.4,
        pango::Weight::Normal,
        (0.34, 0.40, 0.48, 1.0),
        0.0,
        0.5,
    );

    let mut file = fs::File::create(path)?;
    surface.write_to_png(&mut file)?;
    Ok(())
}
