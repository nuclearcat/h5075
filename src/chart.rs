use std::cell::RefCell;
use std::f64::consts::PI;
use std::path::Path;
use std::rc::Rc;

use anyhow::Result;
use cairo::{Context, Format, ImageSurface};
use chrono::{DateTime, Datelike, Duration, Local, TimeZone, Timelike};
use gtk4::gdk;
use gtk4::prelude::*;
use gtk4::{
    DrawingArea, EventControllerMotion, EventControllerScroll, EventControllerScrollFlags,
    GestureClick, GestureDrag,
};

use crate::protocol::{HistoryPoint, Psychrometrics, TempUnit};
use crate::storage::SecondaryMetric;

const GAP_THRESHOLD_SECS: i64 = 300; // Break line across gaps > 5 minutes.

#[derive(Debug, Clone, Copy)]
pub struct ChartTheme {
    pub bg: (f64, f64, f64),
    pub text: (f64, f64, f64),
    pub text_muted: (f64, f64, f64),
    pub grid: (f64, f64, f64, f64),
    pub axis: (f64, f64, f64, f64),
    pub temp_line: (f64, f64, f64),
    pub temp_fill_top: (f64, f64, f64, f64),
    pub temp_fill_bot: (f64, f64, f64, f64),
    pub sec_line: (f64, f64, f64),
    pub sec_fill_top: (f64, f64, f64, f64),
    pub sec_fill_bot: (f64, f64, f64, f64),
    pub crosshair: (f64, f64, f64, f64),
    pub tooltip_bg: (f64, f64, f64, f64),
    pub tooltip_border: (f64, f64, f64, f64),
}

impl ChartTheme {
    pub fn light() -> Self {
        Self {
            bg: (1.0, 1.0, 1.0),
            text: (0.10, 0.14, 0.20),
            text_muted: (0.40, 0.45, 0.52),
            grid: (0.08, 0.12, 0.18, 0.08),
            axis: (0.08, 0.12, 0.18, 0.16),
            temp_line: (0.78, 0.30, 0.07),       // editorial terracotta
            temp_fill_top: (0.78, 0.30, 0.07, 0.16),
            temp_fill_bot: (0.78, 0.30, 0.07, 0.01),
            sec_line: (0.05, 0.49, 0.43),        // deep emerald-teal
            sec_fill_top: (0.05, 0.49, 0.43, 0.15),
            sec_fill_bot: (0.05, 0.49, 0.43, 0.01),
            crosshair: (0.16, 0.22, 0.30, 0.35),
            tooltip_bg: (1.0, 1.0, 1.0, 0.96),
            tooltip_border: (0.08, 0.12, 0.18, 0.15),
        }
    }

    pub fn dark() -> Self {
        Self {
            bg: (0.133, 0.145, 0.165),
            text: (0.93, 0.95, 0.97),
            text_muted: (0.60, 0.65, 0.72),
            grid: (1.0, 1.0, 1.0, 0.07),
            axis: (1.0, 1.0, 1.0, 0.14),
            temp_line: (1.00, 0.50, 0.31),       // luminous coral
            temp_fill_top: (1.00, 0.50, 0.31, 0.20),
            temp_fill_bot: (1.00, 0.50, 0.31, 0.02),
            sec_line: (0.20, 0.82, 0.75),        // luminous seafoam teal
            sec_fill_top: (0.20, 0.82, 0.75, 0.18),
            sec_fill_bot: (0.20, 0.82, 0.75, 0.02),
            crosshair: (1.0, 1.0, 1.0, 0.32),
            tooltip_bg: (0.11, 0.12, 0.14, 0.96),
            tooltip_border: (1.0, 1.0, 1.0, 0.16),
        }
    }

    pub fn for_dark(is_dark: bool) -> Self {
        if is_dark {
            Self::dark()
        } else {
            Self::light()
        }
    }
}

#[derive(Debug, Clone)]
pub struct ChartState {
    pub points: Vec<HistoryPoint>,
    pub temp_unit: TempUnit,
    pub secondary_metric: SecondaryMetric,
    pub is_dark: bool,
    pub view_start: Option<f64>,
    pub view_end: Option<f64>,
    pub hover_x: Option<f64>,
    pub hover_y: Option<f64>,
    pub hover_idx: Option<usize>,
    pub drag_origin_start: f64,
    pub drag_origin_end: f64,
    pub device_label: String,
}

impl Default for ChartState {
    fn default() -> Self {
        Self {
            points: Vec::new(),
            temp_unit: TempUnit::Celsius,
            secondary_metric: SecondaryMetric::Humidity,
            is_dark: false,
            view_start: None,
            view_end: None,
            hover_x: None,
            hover_y: None,
            hover_idx: None,
            drag_origin_start: 0.0,
            drag_origin_end: 0.0,
            device_label: String::new(),
        }
    }
}

impl ChartState {
    pub fn full_bounds(&self) -> Option<(f64, f64)> {
        let first = self.points.first()?.timestamp_unix as f64;
        let last = self.points.last()?.timestamp_unix as f64;
        if (last - first) < 60.0 {
            Some((first - 60.0, last + 60.0))
        } else {
            Some((first, last))
        }
    }

    pub fn active_bounds(&self) -> Option<(f64, f64)> {
        match (self.view_start, self.view_end) {
            (Some(s), Some(e)) if e > s => Some((s, e)),
            _ => self.full_bounds(),
        }
    }

    pub fn apply_range_hours(&mut self, hours: Option<u32>) {
        if let Some((min_t, max_t)) = self.full_bounds() {
            match hours {
                Some(h) => {
                    let span = (h as f64) * 3600.0;
                    let start = (max_t - span).max(min_t);
                    self.view_start = Some(start);
                    self.view_end = Some(max_t);
                }
                None => {
                    self.view_start = None;
                    self.view_end = None;
                }
            }
        }
    }

    pub fn reset_zoom(&mut self) {
        self.view_start = None;
        self.view_end = None;
    }

    pub fn visible_slice(&self) -> (&[HistoryPoint], f64, f64) {
        let Some((mut vs, mut ve)) = self.active_bounds() else {
            return (&[], 0.0, 1.0);
        };
        if ve <= vs {
            ve = vs + 60.0;
        }
        let i0 = self
            .points
            .partition_point(|p| (p.timestamp_unix as f64) < vs)
            .saturating_sub(1);
        let i1 = (self
            .points
            .partition_point(|p| (p.timestamp_unix as f64) <= ve)
            + 1)
        .min(self.points.len());
        if i0 >= i1 {
            vs = vs.min(ve - 60.0);
            (&[], vs, ve)
        } else {
            (&self.points[i0..i1], vs, ve)
        }
    }
}

type ZoomCallback = Rc<RefCell<Option<Box<dyn Fn()>>>>;

#[derive(Clone)]
pub struct HistoryChart {
    pub widget: DrawingArea,
    state: Rc<RefCell<ChartState>>,
    on_zoom_changed: ZoomCallback,
}

impl HistoryChart {
    pub fn new() -> Self {
        let state = Rc::new(RefCell::new(ChartState::default()));
        let on_zoom_changed: ZoomCallback = Rc::new(RefCell::new(None));
        let area = DrawingArea::new();
        area.set_hexpand(true);
        area.set_vexpand(true);
        area.set_content_height(360);
        area.set_focusable(true);

        {
            let st = state.clone();
            area.set_draw_func(move |_area, cr, width, height| {
                let s = st.borrow();
                draw_chart(cr, width as f64, height as f64, &s, false);
            });
        }

        // Hover crosshair & tooltip
        let motion = EventControllerMotion::new();
        {
            let st = state.clone();
            let area_weak = area.downgrade();
            motion.connect_motion(move |_ctrl, x, y| {
                let Some(area) = area_weak.upgrade() else { return; };
                let width = area.width() as f64;
                let pad_left = 68.0;
                let pad_right = 24.0;
                let plot_w = (width - pad_left - pad_right).max(1.0);
                let mut s = st.borrow_mut();
                if x < pad_left || x > pad_left + plot_w || s.points.is_empty() {
                    s.hover_x = None;
                    s.hover_y = None;
                    s.hover_idx = None;
                } else {
                    let (_, vs, ve) = s.visible_slice();
                    let target_ts = vs + ((x - pad_left) / plot_w) * (ve - vs);
                    let idx = find_nearest_index(&s.points, target_ts);
                    s.hover_x = Some(x);
                    s.hover_y = Some(y);
                    s.hover_idx = idx;
                }
                area.queue_draw();
            });
        }
        {
            let st = state.clone();
            let area_weak = area.downgrade();
            motion.connect_leave(move |_ctrl| {
                let mut s = st.borrow_mut();
                s.hover_x = None;
                s.hover_y = None;
                s.hover_idx = None;
                if let Some(area) = area_weak.upgrade() {
                    area.queue_draw();
                }
            });
        }
        area.add_controller(motion);

        // Scroll to zoom anchored around cursor
        let scroll = EventControllerScroll::new(EventControllerScrollFlags::VERTICAL);
        {
            let st = state.clone();
            let area_weak = area.downgrade();
            let cb = on_zoom_changed.clone();
            scroll.connect_scroll(move |_ctrl, _dx, dy| {
                let Some(area) = area_weak.upgrade() else {
                    return gdk::glib::Propagation::Proceed;
                };
                let width = area.width() as f64;
                let pad_left = 68.0;
                let pad_right = 24.0;
                let plot_w = (width - pad_left - pad_right).max(1.0);

                let mut s = st.borrow_mut();
                let (Some((min_t, max_t)), Some((vs, ve))) = (s.full_bounds(), s.active_bounds()) else {
                    return gdk::glib::Propagation::Proceed;
                };
                let factor = if dy < 0.0 { 0.80 } else { 1.25 };
                let cur_span = ve - vs;
                let full_span = max_t - min_t;
                let new_span = (cur_span * factor).clamp(600.0_f64.min(full_span), full_span);

                let anchor_frac = s
                    .hover_x
                    .map(|hx| ((hx - pad_left) / plot_w).clamp(0.0, 1.0))
                    .unwrap_or(0.5);
                let anchor_t = vs + anchor_frac * cur_span;
                let mut ns = anchor_t - anchor_frac * new_span;
                let mut ne = ns + new_span;
                if ns < min_t {
                    ne += min_t - ns;
                    ns = min_t;
                }
                if ne > max_t {
                    ns -= ne - max_t;
                    ne = max_t;
                }
                ns = ns.max(min_t);
                ne = ne.min(max_t);
                if (ne - ns) >= full_span - 1.0 {
                    s.view_start = None;
                    s.view_end = None;
                } else {
                    s.view_start = Some(ns);
                    s.view_end = Some(ne);
                }
                drop(s);
                if let Some(f) = cb.borrow().as_ref() {
                    f();
                }
                area.queue_draw();
                gdk::glib::Propagation::Stop
            });
        }
        area.add_controller(scroll);

        // Drag to pan horizontally
        let drag = GestureDrag::new();
        {
            let st = state.clone();
            drag.connect_drag_begin(move |_g, _x, _y| {
                let mut s = st.borrow_mut();
                if let Some((vs, ve)) = s.active_bounds() {
                    s.drag_origin_start = vs;
                    s.drag_origin_end = ve;
                }
            });
        }
        {
            let st = state.clone();
            let area_weak = area.downgrade();
            let cb = on_zoom_changed.clone();
            drag.connect_drag_update(move |_g, offset_x, _offset_y| {
                let Some(area) = area_weak.upgrade() else { return; };
                let width = area.width() as f64;
                let plot_w = (width - 68.0 - 24.0).max(1.0);
                let mut s = st.borrow_mut();
                let Some((min_t, max_t)) = s.full_bounds() else { return; };
                let span = s.drag_origin_end - s.drag_origin_start;
                if span <= 0.0 || span >= (max_t - min_t) - 1.0 {
                    return;
                }
                let dt = -(offset_x / plot_w) * span;
                let mut ns = s.drag_origin_start + dt;
                let mut ne = s.drag_origin_end + dt;
                if ns < min_t {
                    ne += min_t - ns;
                    ns = min_t;
                }
                if ne > max_t {
                    ns -= ne - max_t;
                    ne = max_t;
                }
                s.view_start = Some(ns.max(min_t));
                s.view_end = Some(ne.min(max_t));
                drop(s);
                if let Some(f) = cb.borrow().as_ref() {
                    f();
                }
                area.queue_draw();
            });
        }
        area.add_controller(drag);

        // Double-click to reset zoom
        let click = GestureClick::new();
        {
            let st = state.clone();
            let area_weak = area.downgrade();
            let cb = on_zoom_changed.clone();
            click.connect_released(move |_g, n_press, _x, _y| {
                if n_press == 2 {
                    st.borrow_mut().reset_zoom();
                    if let Some(f) = cb.borrow().as_ref() {
                        f();
                    }
                    if let Some(area) = area_weak.upgrade() {
                        area.queue_draw();
                    }
                }
            });
        }
        area.add_controller(click);

        Self {
            widget: area,
            state,
            on_zoom_changed,
        }
    }

    pub fn set_on_zoom_changed(&self, f: impl Fn() + 'static) {
        *self.on_zoom_changed.borrow_mut() = Some(Box::new(f));
    }

    pub fn update_state(&self, f: impl FnOnce(&mut ChartState)) {
        f(&mut self.state.borrow_mut());
        self.widget.queue_draw();
    }

    pub fn state_snapshot(&self) -> ChartState {
        self.state.borrow().clone()
    }
}

fn find_nearest_index(points: &[HistoryPoint], target_ts: f64) -> Option<usize> {
    if points.is_empty() {
        return None;
    }
    let pos = points.partition_point(|p| (p.timestamp_unix as f64) < target_ts);
    if pos == 0 {
        return Some(0);
    }
    if pos >= points.len() {
        return Some(points.len() - 1);
    }
    let d_left = (target_ts - points[pos - 1].timestamp_unix as f64).abs();
    let d_right = (points[pos].timestamp_unix as f64 - target_ts).abs();
    if d_left <= d_right {
        Some(pos - 1)
    } else {
        Some(pos)
    }
}

pub fn secondary_value(pt: &HistoryPoint, metric: SecondaryMetric, temp_unit: TempUnit) -> f64 {
    match metric {
        SecondaryMetric::Humidity => pt.humidity_pct,
        SecondaryMetric::DewPoint => {
            temp_unit.convert(Psychrometrics::from_reading(pt.temp_c, pt.humidity_pct).dew_point_c)
        }
        SecondaryMetric::AbsoluteHumidity => {
            Psychrometrics::from_reading(pt.temp_c, pt.humidity_pct).absolute_humidity_g_m3
        }
        SecondaryMetric::Vpd => Psychrometrics::from_reading(pt.temp_c, pt.humidity_pct).vpd_kpa,
    }
}

fn format_secondary(val: f64, metric: SecondaryMetric, temp_unit: TempUnit) -> String {
    match metric {
        SecondaryMetric::Humidity => format!("{val:.1}%"),
        SecondaryMetric::DewPoint => format!("{val:.1} {}", temp_unit.symbol()),
        SecondaryMetric::AbsoluteHumidity => format!("{val:.1} g/m³"),
        SecondaryMetric::Vpd => format!("{val:.2} kPa"),
    }
}

fn nice_ticks(min_v: f64, max_v: f64, target_count: usize) -> (f64, f64, f64) {
    let raw_span = (max_v - min_v).abs().max(0.2);
    let raw_step = raw_span / (target_count.max(2) as f64);
    let mag = 10.0_f64.powf(raw_step.log10().floor());
    let norm = raw_step / mag;
    let step = if norm <= 1.0 {
        1.0 * mag
    } else if norm <= 2.0 {
        2.0 * mag
    } else if norm <= 2.5 {
        2.5 * mag
    } else if norm <= 5.0 {
        5.0 * mag
    } else {
        10.0 * mag
    };
    let lo = (min_v / step).floor() * step;
    let hi = (max_v / step).ceil() * step;
    let hi = if hi <= lo { lo + step } else { hi };
    (lo, hi, step)
}

fn choose_time_step_secs(span_secs: f64, plot_w: f64) -> i64 {
    let desired_ticks = (plot_w / 105.0).clamp(3.0, 11.0);
    let approx = span_secs / desired_ticks;
    let candidates = [
        300,
        900,
        1800,
        3600,
        2 * 3600,
        3 * 3600,
        6 * 3600,
        12 * 3600,
        24 * 3600,
        2 * 24 * 3600,
        5 * 24 * 3600,
        7 * 24 * 3600,
    ];
    for c in candidates {
        if (c as f64) >= approx {
            return c;
        }
    }
    7 * 24 * 3600
}

fn local_time_ticks(vs: f64, ve: f64, plot_w: f64) -> Vec<i64> {
    let step = choose_time_step_secs(ve - vs, plot_w);
    let Some(start_local) = DateTime::from_timestamp(vs as i64, 0).map(|d| d.with_timezone(&Local)) else {
        return Vec::new();
    };
    let offset_secs = start_local.offset().local_minus_utc() as i64;
    let first_aligned = ((vs as i64 + offset_secs).div_euclid(step) + 1) * step - offset_secs;
    let mut ticks = Vec::new();
    let mut t = first_aligned;
    while (t as f64) <= ve {
        if (t as f64) >= vs {
            ticks.push(t);
        }
        t += step;
    }
    ticks
}

#[derive(Debug, Clone, Copy)]
struct Stats {
    min: f64,
    mean: f64,
    max: f64,
    last: f64,
    last_ts: i64,
}

fn compute_stats(points: &[HistoryPoint], f: impl Fn(&HistoryPoint) -> f64) -> Option<Stats> {
    let first = points.first()?;
    let mut min = f(first);
    let mut max = min;
    let mut sum = 0.0;
    let mut last = min;
    let mut last_ts = first.timestamp_unix;
    for pt in points {
        let v = f(pt);
        if v < min {
            min = v;
        }
        if v > max {
            max = v;
        }
        sum += v;
        last = v;
        last_ts = pt.timestamp_unix;
    }
    Some(Stats {
        min,
        mean: sum / points.len() as f64,
        max,
        last,
        last_ts,
    })
}

#[allow(clippy::too_many_arguments)]
fn draw_text(
    cr: &Context,
    text: &str,
    x: f64,
    y: f64,
    size_px: f64,
    weight: pango::Weight,
    color: (f64, f64, f64, f64),
    align_x: f64,
    align_y: f64,
) -> (f64, f64) {
    let layout = pangocairo::functions::create_layout(cr);
    let mut font = pango::FontDescription::new();
    font.set_family("Sans");
    font.set_weight(weight);
    font.set_absolute_size(size_px * pango::SCALE as f64);
    layout.set_font_description(Some(&font));
    layout.set_text(text);
    let (tw, th) = layout.pixel_size();
    let twf = tw as f64;
    let thf = th as f64;
    cr.move_to(x - twf * align_x, y - thf * align_y);
    cr.set_source_rgba(color.0, color.1, color.2, color.3);
    pangocairo::functions::show_layout(cr, &layout);
    (twf, thf)
}

fn draw_chart(cr: &Context, width: f64, height: f64, state: &ChartState, for_export: bool) {
    let theme = ChartTheme::for_dark(state.is_dark);

    // Background
    cr.set_source_rgb(theme.bg.0, theme.bg.1, theme.bg.2);
    cr.paint().ok();

    if state.points.is_empty() {
        return;
    }

    let (slice, vs, ve) = state.visible_slice();
    if slice.is_empty() {
        return;
    }

    let pad_left = 68.0;
    let pad_right = if for_export { 82.0 } else { 24.0 };
    let header_h = if for_export { 76.0 } else { 14.0 };
    let axis_footer_h = if for_export { 68.0 } else { 62.0 };
    let panel_gap = 42.0;
    let panel_title_h = 26.0;

    let plot_w = (width - pad_left - pad_right).max(120.0);
    let avail_h = (height - header_h - axis_footer_h - panel_gap - 2.0 * panel_title_h).max(120.0);
    let top_h = avail_h * 0.52;
    let bot_h = avail_h - top_h;

    let top_y = header_h + panel_title_h;
    let bot_y = top_y + top_h + panel_gap + panel_title_h;

    // Export title banner
    if for_export {
        draw_text(
            cr,
            "H5075 sensor history",
            28.0,
            26.0,
            26.0,
            pango::Weight::Bold,
            (theme.text.0, theme.text.1, theme.text.2, 1.0),
            0.0,
            0.5,
        );
        if !state.device_label.is_empty() {
            draw_text(
                cr,
                &state.device_label,
                width - 28.0,
                26.0,
                14.0,
                pango::Weight::Semibold,
                (theme.text_muted.0, theme.text_muted.1, theme.text_muted.2, 1.0),
                1.0,
                0.5,
            );
        }
        let first_dt = slice.first().unwrap().local_datetime();
        let last_dt = slice.last().unwrap().local_datetime();
        let subtitle = format!(
            "{} – {}  /  {} readings at one-minute intervals",
            first_dt.format("%d %b %Y, %H:%M"),
            last_dt.format("%d %b %Y, %H:%M"),
            format_count(slice.len())
        );
        draw_text(
            cr,
            &subtitle,
            28.0,
            52.0,
            13.0,
            pango::Weight::Normal,
            (theme.text_muted.0, theme.text_muted.1, theme.text_muted.2, 1.0),
            0.0,
            0.5,
        );
    }

    // Compute visible stats
    let temp_stats = compute_stats(slice, |p| state.temp_unit.convert(p.temp_c)).unwrap();
    let sec_stats = compute_stats(slice, |p| {
        secondary_value(p, state.secondary_metric, state.temp_unit)
    })
    .unwrap();

    // Shared X-axis grid ticks
    let ticks = local_time_ticks(vs, ve, plot_w);

    // Top panel: Temperature
    draw_panel(
        cr,
        &theme,
        "Temperature",
        &format!(
            "Low {}   Mean {}   High {}",
            state.temp_unit.format_temp(state.points_temp_to_c(temp_stats.min)),
            state.temp_unit.format_temp(state.points_temp_to_c(temp_stats.mean)),
            state.temp_unit.format_temp(state.points_temp_to_c(temp_stats.max)),
        ),
        pad_left,
        top_y,
        plot_w,
        top_h,
        vs,
        ve,
        &ticks,
        temp_stats,
        slice,
        |p| state.temp_unit.convert(p.temp_c),
        |v| format!("{v:.0} {}", state.temp_unit.symbol()),
        |v| format!("{v:.1} {}", state.temp_unit.symbol()),
        theme.temp_line,
        theme.temp_fill_top,
        theme.temp_fill_bot,
        for_export,
    );

    // Bottom panel: Secondary series (RH, Dew Point, Abs Humidity, VPD)
    let sec_metric = state.secondary_metric;
    let t_unit = state.temp_unit;
    let sec_fmt_tick = |v: f64| match sec_metric {
        SecondaryMetric::Humidity => format!("{v:.0}%"),
        SecondaryMetric::DewPoint => format!("{v:.0} {}", t_unit.symbol()),
        SecondaryMetric::AbsoluteHumidity => format!("{v:.1}"),
        SecondaryMetric::Vpd => format!("{v:.2}"),
    };
    let sec_fmt_val = |v: f64| format_secondary(v, sec_metric, t_unit);

    draw_panel(
        cr,
        &theme,
        sec_metric.title(),
        &format!(
            "Low {}   Mean {}   High {}",
            sec_fmt_val(sec_stats.min),
            sec_fmt_val(sec_stats.mean),
            sec_fmt_val(sec_stats.max),
        ),
        pad_left,
        bot_y,
        plot_w,
        bot_h,
        vs,
        ve,
        &ticks,
        sec_stats,
        slice,
        |p| secondary_value(p, sec_metric, t_unit),
        sec_fmt_tick,
        sec_fmt_val,
        theme.sec_line,
        theme.sec_fill_top,
        theme.sec_fill_bot,
        for_export,
    );

    // Shared X-axis labels (time + day markers at midnight / first tick)
    let mut prev_day: Option<(i32, u32)> = None;
    for (idx, &tick_unix) in ticks.iter().enumerate() {
        let x = pad_left + ((tick_unix as f64 - vs) / (ve - vs)) * plot_w;
        if x < pad_left - 2.0 || x > pad_left + plot_w + 2.0 {
            continue;
        }
        let Some(local_dt) = Local.timestamp_opt(tick_unix, 0).single() else {
            continue;
        };
        let time_label = local_dt.format("%H:%M").to_string();
        draw_text(
            cr,
            &time_label,
            x,
            bot_y + bot_h + 15.0,
            11.5,
            pango::Weight::Medium,
            (theme.text.0, theme.text.1, theme.text.2, 0.88),
            0.5,
            0.5,
        );
        let day_key = (local_dt.year(), local_dt.ordinal());
        let show_date = idx == 0 || prev_day != Some(day_key) || (local_dt.hour() == 0 && local_dt.minute() == 0);
        if show_date {
            draw_text(
                cr,
                &local_dt.format("%d %b").to_string(),
                x,
                bot_y + bot_h + 31.0,
                10.5,
                pango::Weight::Normal,
                (theme.text_muted.0, theme.text_muted.1, theme.text_muted.2, 1.0),
                0.5,
                0.5,
            );
        }
        prev_day = Some(day_key);
    }

    // Subtle timezone footer
    let tz_offset = Local::now().format("UTC%:z").to_string();
    let footer = if for_export {
        format!(
            "Estimated local time ({tz_offset}). The Govee H5075 reports the age of each reading in whole minutes."
        )
    } else {
        format!("Local time ({tz_offset}) · Scroll to zoom · Drag to pan · Double-click to reset")
    };
    draw_text(
        cr,
        &footer,
        if for_export { 28.0 } else { pad_left },
        height - 12.0,
        10.5,
        pango::Weight::Normal,
        (theme.text_muted.0, theme.text_muted.1, theme.text_muted.2, 0.85),
        0.0,
        0.5,
    );

    // Interactive hover crosshair & tooltip (interactive widget only)
    if !for_export {
        if let Some(idx) = state.hover_idx {
            if let Some(pt) = state.points.get(idx) {
                let x = pad_left + ((pt.timestamp_unix as f64 - vs) / (ve - vs)) * plot_w;
                if x >= pad_left && x <= pad_left + plot_w {
                    cr.save().ok();
                    cr.set_source_rgba(
                        theme.crosshair.0,
                        theme.crosshair.1,
                        theme.crosshair.2,
                        theme.crosshair.3,
                    );
                    cr.set_line_width(1.0);
                    cr.set_dash(&[4.0, 3.0], 0.0);
                    cr.move_to(x, top_y);
                    cr.line_to(x, top_y + top_h);
                    cr.move_to(x, bot_y);
                    cr.line_to(x, bot_y + bot_h);
                    let _ = cr.stroke();
                    cr.restore().ok();

                    // Highlight dots snapped to exact curve Y values
                    let (t_lo, t_hi, _) = nice_ticks(temp_stats.min, temp_stats.max, 4);
                    let (s_lo, s_hi, _) = nice_ticks(sec_stats.min, sec_stats.max, 4);
                    let t_val = state.temp_unit.convert(pt.temp_c);
                    let s_val = secondary_value(pt, sec_metric, t_unit);
                    let ty = top_y + top_h - ((t_val - t_lo) / (t_hi - t_lo)) * top_h;
                    let sy = bot_y + bot_h - ((s_val - s_lo) / (s_hi - s_lo)) * bot_h;

                    draw_ring_dot(cr, x, ty, theme.temp_line, theme.bg);
                    draw_ring_dot(cr, x, sy, theme.sec_line, theme.bg);

                    draw_tooltip(cr, &theme, width, pad_left, plot_w, top_y, x, pt, state);
                }
            }
        }
    }
}

trait TempRevert {
    fn points_temp_to_c(&self, displayed: f64) -> f64;
}

impl TempRevert for ChartState {
    fn points_temp_to_c(&self, displayed: f64) -> f64 {
        match self.temp_unit {
            TempUnit::Celsius => displayed,
            TempUnit::Fahrenheit => (displayed - 32.0) * 5.0 / 9.0,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_panel(
    cr: &Context,
    theme: &ChartTheme,
    title: &str,
    stats_label: &str,
    x0: f64,
    y0: f64,
    plot_w: f64,
    plot_h: f64,
    vs: f64,
    ve: f64,
    x_ticks: &[i64],
    stats: Stats,
    slice: &[HistoryPoint],
    value_fn: impl Fn(&HistoryPoint) -> f64,
    format_tick: impl Fn(f64) -> String,
    format_callout: impl Fn(f64) -> String,
    line_rgb: (f64, f64, f64),
    fill_top: (f64, f64, f64, f64),
    fill_bot: (f64, f64, f64, f64),
    show_callout: bool,
) {
    let (lo, hi, step) = nice_ticks(stats.min, stats.max, 4);
    let y_span = (hi - lo).max(0.01);

    // Panel title & inline Low / Mean / High stats
    draw_text(
        cr,
        title,
        x0 - 2.0,
        y0 - 14.0,
        13.5,
        pango::Weight::Bold,
        (theme.text.0, theme.text.1, theme.text.2, 1.0),
        0.0,
        0.5,
    );
    draw_text(
        cr,
        stats_label,
        x0 + plot_w,
        y0 - 14.0,
        11.5,
        pango::Weight::Medium,
        (theme.text_muted.0, theme.text_muted.1, theme.text_muted.2, 1.0),
        1.0,
        0.5,
    );

    // Horizontal grid & Y tick labels
    let mut yv = lo;
    let mut guard = 0;
    while yv <= hi + step * 0.001 && guard < 12 {
        let yy = y0 + plot_h - ((yv - lo) / y_span) * plot_h;
        cr.set_source_rgba(theme.grid.0, theme.grid.1, theme.grid.2, theme.grid.3);
        cr.set_line_width(1.0);
        cr.move_to(x0, yy);
        cr.line_to(x0 + plot_w, yy);
        let _ = cr.stroke();

        draw_text(
            cr,
            &format_tick(yv),
            x0 - 10.0,
            yy,
            11.0,
            pango::Weight::Normal,
            (theme.text_muted.0, theme.text_muted.1, theme.text_muted.2, 1.0),
            1.0,
            0.5,
        );
        yv += step;
        guard += 1;
    }

    // Vertical grid lines
    cr.set_source_rgba(theme.grid.0, theme.grid.1, theme.grid.2, theme.grid.3);
    cr.set_line_width(1.0);
    for &tx in x_ticks {
        let xx = x0 + ((tx as f64 - vs) / (ve - vs)) * plot_w;
        if xx >= x0 && xx <= x0 + plot_w {
            cr.move_to(xx, y0);
            cr.line_to(xx, y0 + plot_h);
            let _ = cr.stroke();
        }
    }

    // Clip to panel bounds
    cr.save().ok();
    cr.rectangle(x0, y0 - 2.0, plot_w, plot_h + 4.0);
    cr.clip();

    // Build gap-aware segments with min/max pixel decimation for 28,800-point smoothness
    let max_buckets = (plot_w as usize).max(1);
    let segments = build_segments(slice, vs, ve, x0, y0, plot_w, plot_h, lo, y_span, max_buckets, value_fn);

    let grad = cairo::LinearGradient::new(0.0, y0, 0.0, y0 + plot_h);
    grad.add_color_stop_rgba(0.0, fill_top.0, fill_top.1, fill_top.2, fill_top.3);
    grad.add_color_stop_rgba(1.0, fill_bot.0, fill_bot.1, fill_bot.2, fill_bot.3);

    for seg in &segments {
        if seg.len() < 2 {
            continue;
        }
        // Area fill
        cr.new_path();
        cr.move_to(seg[0].0, y0 + plot_h);
        for &(px, py) in seg {
            cr.line_to(px, py);
        }
        cr.line_to(seg.last().unwrap().0, y0 + plot_h);
        cr.close_path();
        let _ = cr.set_source(&grad);
        let _ = cr.fill();

        // Stroke line
        cr.new_path();
        cr.move_to(seg[0].0, seg[0].1);
        for &(px, py) in &seg[1..] {
            cr.line_to(px, py);
        }
        cr.set_source_rgba(line_rgb.0, line_rgb.1, line_rgb.2, 1.0);
        cr.set_line_width(2.0);
        cr.set_line_join(cairo::LineJoin::Round);
        cr.set_line_cap(cairo::LineCap::Round);
        let _ = cr.stroke();
    }

    cr.restore().ok();

    // Endpoint dot (drawn outside clip so it is never half-clipped at the right edge)
    let last_x = x0 + ((stats.last_ts as f64 - vs) / (ve - vs)) * plot_w;
    let last_y = y0 + plot_h - ((stats.last - lo) / y_span) * plot_h;
    if last_x >= x0 - 4.0 && last_x <= x0 + plot_w + 4.0 {
        cr.set_source_rgb(theme.bg.0, theme.bg.1, theme.bg.2);
        cr.arc(last_x, last_y, 5.2, 0.0, 2.0 * PI);
        let _ = cr.fill();
        cr.set_source_rgba(line_rgb.0, line_rgb.1, line_rgb.2, 1.0);
        cr.arc(last_x, last_y, 3.6, 0.0, 2.0 * PI);
        let _ = cr.fill();
    }

    // Baseline axis rule
    cr.set_source_rgba(theme.axis.0, theme.axis.1, theme.axis.2, theme.axis.3);
    cr.set_line_width(1.0);
    cr.move_to(x0, y0 + plot_h);
    cr.line_to(x0 + plot_w, y0 + plot_h);
    let _ = cr.stroke();

    // Export right-edge latest reading callout
    if show_callout {
        draw_text(
            cr,
            &format_callout(stats.last),
            x0 + plot_w + 10.0,
            last_y.clamp(y0 + 10.0, y0 + plot_h - 14.0),
            12.5,
            pango::Weight::Bold,
            (line_rgb.0, line_rgb.1, line_rgb.2, 1.0),
            0.0,
            0.5,
        );
        if let Some(dt) = DateTime::from_timestamp(stats.last_ts, 0).map(|d| d.with_timezone(&Local)) {
            draw_text(
                cr,
                &format!("at {}", dt.format("%H:%M")),
                x0 + plot_w + 10.0,
                last_y.clamp(y0 + 10.0, y0 + plot_h - 14.0) + 14.0,
                10.0,
                pango::Weight::Normal,
                (theme.text_muted.0, theme.text_muted.1, theme.text_muted.2, 1.0),
                0.0,
                0.5,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_segments(
    slice: &[HistoryPoint],
    vs: f64,
    ve: f64,
    x0: f64,
    y0: f64,
    plot_w: f64,
    plot_h: f64,
    lo: f64,
    y_span: f64,
    max_buckets: usize,
    value_fn: impl Fn(&HistoryPoint) -> f64,
) -> Vec<Vec<(f64, f64)>> {
    let mut segments: Vec<Vec<(f64, f64)>> = Vec::new();
    let mut current: Vec<(f64, f64)> = Vec::new();
    let mut prev_ts: Option<i64> = None;

    let to_xy = |pt: &HistoryPoint| -> (f64, f64) {
        let px = x0 + ((pt.timestamp_unix as f64 - vs) / (ve - vs)) * plot_w;
        let py = y0 + plot_h - ((value_fn(pt) - lo) / y_span) * plot_h;
        (px, py)
    };

    let decimate = slice.len() > max_buckets * 2;
    if !decimate {
        for pt in slice {
            if let Some(prev) = prev_ts {
                if pt.timestamp_unix - prev > GAP_THRESHOLD_SECS && !current.is_empty() {
                    segments.push(std::mem::take(&mut current));
                }
            }
            current.push(to_xy(pt));
            prev_ts = Some(pt.timestamp_unix);
        }
        if !current.is_empty() {
            segments.push(current);
        }
        return segments;
    }

    // Min/max pixel column decimation preserving extrema within each horizontal bucket.
    let mut bucket_id: Option<isize> = None;
    let mut b_min: Option<(f64, f64)> = None;
    let mut b_max: Option<(f64, f64)> = None;
    let mut b_last: Option<(f64, f64)> = None;

    let flush = |cur: &mut Vec<(f64, f64)>,
                 bmin: &mut Option<(f64, f64)>,
                 bmax: &mut Option<(f64, f64)>,
                 blast: &mut Option<(f64, f64)>| {
        if let (Some(mn), Some(mx), Some(ls)) = (bmin.take(), bmax.take(), blast.take()) {
            // Note: lower y is higher value in screen coordinates.
            cur.push(mx);
            if (mn.1 - mx.1).abs() > 0.25 {
                cur.push(mn);
            }
            if (ls.1 - mn.1).abs() > 0.25 && (ls.1 - mx.1).abs() > 0.25 {
                cur.push(ls);
            }
        }
    };

    for pt in slice {
        if let Some(prev) = prev_ts {
            if pt.timestamp_unix - prev > GAP_THRESHOLD_SECS {
                flush(&mut current, &mut b_min, &mut b_max, &mut b_last);
                bucket_id = None;
                if !current.is_empty() {
                    segments.push(std::mem::take(&mut current));
                }
            }
        }
        let (px, py) = to_xy(pt);
        let bid = (px - x0).floor() as isize;
        if bucket_id != Some(bid) {
            flush(&mut current, &mut b_min, &mut b_max, &mut b_last);
            bucket_id = Some(bid);
            current.push((px, py));
            b_min = Some((px, py));
            b_max = Some((px, py));
            b_last = Some((px, py));
        } else {
            if py > b_min.unwrap().1 {
                b_min = Some((px, py));
            }
            if py < b_max.unwrap().1 {
                b_max = Some((px, py));
            }
            b_last = Some((px, py));
        }
        prev_ts = Some(pt.timestamp_unix);
    }
    flush(&mut current, &mut b_min, &mut b_max, &mut b_last);
    if !current.is_empty() {
        segments.push(current);
    }
    segments
}

fn draw_ring_dot(cr: &Context, x: f64, y: f64, fg: (f64, f64, f64), bg: (f64, f64, f64)) {
    cr.set_source_rgb(bg.0, bg.1, bg.2);
    cr.arc(x, y, 6.2, 0.0, 2.0 * PI);
    let _ = cr.fill();
    cr.set_source_rgb(fg.0, fg.1, fg.2);
    cr.arc(x, y, 4.2, 0.0, 2.0 * PI);
    let _ = cr.fill();
}

#[allow(clippy::too_many_arguments)]
fn draw_tooltip(
    cr: &Context,
    theme: &ChartTheme,
    _width: f64,
    pad_left: f64,
    plot_w: f64,
    top_y: f64,
    crosshair_x: f64,
    pt: &HistoryPoint,
    state: &ChartState,
) {
    let dt = pt.local_datetime();
    let psy = Psychrometrics::from_reading(pt.temp_c, pt.humidity_pct);
    let age_str = format_relative_age(dt);
    let lines = [
        (
            format!("{}  ·  {}", dt.format("%d %b %Y, %H:%M"), age_str),
            11.0,
            pango::Weight::Semibold,
            (theme.text.0, theme.text.1, theme.text.2, 1.0),
        ),
        (
            format!(
                "Temp: {}  ({})",
                state.temp_unit.format_temp(pt.temp_c),
                state.temp_unit.other().format_temp(pt.temp_c)
            ),
            11.5,
            pango::Weight::Bold,
            (theme.temp_line.0, theme.temp_line.1, theme.temp_line.2, 1.0),
        ),
        (
            format!("Humidity: {:.1}% RH  ·  Dew Pt: {}", pt.humidity_pct, state.temp_unit.format_temp(psy.dew_point_c)),
            11.0,
            pango::Weight::Medium,
            (theme.sec_line.0, theme.sec_line.1, theme.sec_line.2, 1.0),
        ),
        (
            format!(
                "Abs: {:.1} g/m³  ·  VPD: {:.2} kPa  ·  {}",
                psy.absolute_humidity_g_m3,
                psy.vpd_kpa,
                psy.comfort.label()
            ),
            10.5,
            pango::Weight::Normal,
            (theme.text_muted.0, theme.text_muted.1, theme.text_muted.2, 1.0),
        ),
    ];

    let box_w = 248.0;
    let box_h = 84.0;
    let bx = if crosshair_x + 14.0 + box_w <= pad_left + plot_w {
        crosshair_x + 14.0
    } else {
        (crosshair_x - 14.0 - box_w).max(pad_left + 4.0)
    };
    let by = top_y + 6.0;

    // Subtle drop shadow
    rounded_rect(cr, bx + 1.0, by + 3.0, box_w, box_h, 10.0);
    cr.set_source_rgba(0.0, 0.0, 0.0, if state.is_dark { 0.35 } else { 0.09 });
    let _ = cr.fill();

    // Card fill & border
    rounded_rect(cr, bx, by, box_w, box_h, 10.0);
    cr.set_source_rgba(
        theme.tooltip_bg.0,
        theme.tooltip_bg.1,
        theme.tooltip_bg.2,
        theme.tooltip_bg.3,
    );
    let _ = cr.fill_preserve();
    cr.set_source_rgba(
        theme.tooltip_border.0,
        theme.tooltip_border.1,
        theme.tooltip_border.2,
        theme.tooltip_border.3,
    );
    cr.set_line_width(1.0);
    let _ = cr.stroke();

    for (i, (txt, size, weight, col)) in lines.iter().enumerate() {
        draw_text(
            cr,
            txt,
            bx + 12.0,
            by + 16.0 + (i as f64) * 17.5,
            *size,
            *weight,
            *col,
            0.0,
            0.5,
        );
    }
}

fn format_relative_age(dt: DateTime<Local>) -> String {
    let diff: Duration = Local::now().signed_duration_since(dt);
    let mins = diff.num_minutes();
    if mins < 0 {
        "in future".to_string()
    } else if mins < 60 {
        format!("{mins}m ago")
    } else if mins < 48 * 60 {
        format!("{}h {}m ago", mins / 60, mins % 60)
    } else {
        format!("{}d {}h ago", mins / (24 * 60), (mins / 60) % 24)
    }
}

fn format_count(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + 4);
    for (i, ch) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

fn rounded_rect(cr: &Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w / 2.0).min(h / 2.0);
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -PI / 2.0, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, PI / 2.0);
    cr.arc(x + r, y + h - r, r, PI / 2.0, PI);
    cr.arc(x + r, y + r, r, PI, 3.0 * PI / 2.0);
    cr.close_path();
}

/// Export a crisp 2000×1280 high-DPI PNG of the chart.
pub fn export_chart_png(path: &Path, state: &ChartState) -> Result<()> {
    let logical_w = 1000.0;
    let logical_h = 640.0;
    let scale = 2.0;
    let surface = ImageSurface::create(
        Format::ARgb32,
        (logical_w * scale) as i32,
        (logical_h * scale) as i32,
    )?;
    let cr = Context::new(&surface)?;
    cr.scale(scale, scale);
    draw_chart(&cr, logical_w, logical_h, state, true);
    let mut file = std::fs::File::create(path)?;
    surface.write_to_png(&mut file)?;
    Ok(())
}

/// Render a tiny smooth sparkline for hero telemetry cards.
pub fn draw_sparkline(
    cr: &Context,
    width: f64,
    height: f64,
    values: &[f64],
    rgb: (f64, f64, f64),
) {
    if values.len() < 2 {
        return;
    }
    let mut min_v = values[0];
    let mut max_v = values[0];
    for &v in values {
        if v < min_v {
            min_v = v;
        }
        if v > max_v {
            max_v = v;
        }
    }
    let span = (max_v - min_v).max(0.4);
    let pad = 3.0;
    let usable_h = (height - 2.0 * pad).max(4.0);
    let step_x = width / ((values.len() - 1) as f64);

    let pts: Vec<(f64, f64)> = values
        .iter()
        .enumerate()
        .map(|(i, &v)| {
            let x = (i as f64) * step_x;
            let y = height - pad - ((v - min_v) / span) * usable_h;
            (x, y)
        })
        .collect();

    let grad = cairo::LinearGradient::new(0.0, 0.0, 0.0, height);
    grad.add_color_stop_rgba(0.0, rgb.0, rgb.1, rgb.2, 0.22);
    grad.add_color_stop_rgba(1.0, rgb.0, rgb.1, rgb.2, 0.01);

    cr.new_path();
    cr.move_to(pts[0].0, height);
    for &(x, y) in &pts {
        cr.line_to(x, y);
    }
    cr.line_to(pts.last().unwrap().0, height);
    cr.close_path();
    let _ = cr.set_source(&grad);
    let _ = cr.fill();

    cr.new_path();
    cr.move_to(pts[0].0, pts[0].1);
    for &(x, y) in &pts[1..] {
        cr.line_to(x, y);
    }
    cr.set_source_rgba(rgb.0, rgb.1, rgb.2, 0.92);
    cr.set_line_width(1.75);
    cr.set_line_join(cairo::LineJoin::Round);
    cr.set_line_cap(cairo::LineCap::Round);
    let _ = cr.stroke();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::load_csv;

    #[test]
    fn renders_light_and_dark_chart_pngs_from_real_csv() {
        let csv_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample_1531pt.csv");
        let points = load_csv(&csv_path).unwrap();
        assert_eq!(points.len(), 1531);

        let out_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/chart_preview");
        std::fs::create_dir_all(&out_dir).unwrap();

        let light_state = ChartState {
            points: points.clone(),
            temp_unit: TempUnit::Celsius,
            secondary_metric: SecondaryMetric::Humidity,
            is_dark: false,
            device_label: "GVH5075_2B3C".to_string(),
            ..Default::default()
        };
        let light_png = out_dir.join("preview_light.png");
        export_chart_png(&light_png, &light_state).unwrap();
        assert!(std::fs::metadata(&light_png).unwrap().len() > 10_000);

        let dark_state = ChartState {
            is_dark: true,
            ..light_state
        };
        let dark_png = out_dir.join("preview_dark.png");
        export_chart_png(&dark_png, &dark_state).unwrap();
        assert!(std::fs::metadata(&dark_png).unwrap().len() > 10_000);
    }
}
