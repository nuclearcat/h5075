use std::f64::consts::PI;

use cairo::{Context, Format, ImageSurface};

pub type SniPixmap = (i32, i32, Vec<u8>);

fn temp_accent_rgb(temp_c: f64) -> (f64, f64, f64) {
    if temp_c < 18.0 {
        (0.28, 0.62, 0.98) // crisp cool sky blue
    } else if temp_c <= 24.5 {
        (0.18, 0.80, 0.64) // balanced emerald-teal
    } else {
        (0.96, 0.45, 0.25) // warm terracotta/coral
    }
}

/// Convert Cairo ARGB32 (native-endian premultiplied BGRA on LE) to SNI big-endian straight [A,R,G,B].
fn surface_to_sni_pixmap(surface: &mut ImageSurface) -> SniPixmap {
    let w = surface.width();
    let h = surface.height();
    let stride = surface.stride() as usize;
    let data = surface.data().expect("cairo image surface data");
    let mut out = Vec::with_capacity((w * h * 4) as usize);

    for y in 0..h as usize {
        let row = &data[y * stride..y * stride + (w as usize) * 4];
        for px in row.chunks_exact(4) {
            #[cfg(target_endian = "little")]
            let (b, g, r, a) = (px[0], px[1], px[2], px[3]);
            #[cfg(target_endian = "big")]
            let (a, r, g, b) = (px[0], px[1], px[2], px[3]);

            if a == 0 {
                out.extend_from_slice(&[0, 0, 0, 0]);
            } else if a == 255 {
                out.extend_from_slice(&[255, r, g, b]);
            } else {
                let af = a as f64 / 255.0;
                let ur = (r as f64 / af).round().clamp(0.0, 255.0) as u8;
                let ug = (g as f64 / af).round().clamp(0.0, 255.0) as u8;
                let ub = (b as f64 / af).round().clamp(0.0, 255.0) as u8;
                out.extend_from_slice(&[a, ur, ug, ub]);
            }
        }
    }

    (w, h, out)
}

pub fn render_thermometer_pixmaps(live_temp_c: Option<f64>, syncing: bool) -> Vec<SniPixmap> {
    [22, 32, 64]
        .into_iter()
        .map(|size| render_thermometer_single(size, live_temp_c, syncing))
        .collect()
}

pub fn render_thermometer_single(size: i32, live_temp_c: Option<f64>, syncing: bool) -> SniPixmap {
    let mut surface = ImageSurface::create(Format::ARgb32, size, size).expect("surface");
    let cr = Context::new(&surface).expect("context");
    let s = size as f64;
    cr.scale(s / 32.0, s / 32.0);

    let (fr, fg, fb) = live_temp_c
        .map(temp_accent_rgb)
        .unwrap_or((0.68, 0.72, 0.78));

    let fill_ratio = live_temp_c
        .map(|t| ((t - 10.0) / 26.0).clamp(0.22, 0.92))
        .unwrap_or(0.0);

    // Subtle dark backing halo for crisp visibility on light & dark panels alike.
    cr.set_line_join(cairo::LineJoin::Round);
    cr.set_line_cap(cairo::LineCap::Round);

    // Outer glass tube silhouette
    let tube_x = 16.0;
    let tube_top = 4.0;
    let tube_bottom = 19.5;
    let tube_r = 3.6;
    let bulb_cy = 23.0;
    let bulb_r = 6.2;

    // Draw dark drop shadow outline
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.35);
    cr.set_line_width(4.8);
    draw_tube_path(&cr, tube_x, tube_top, tube_bottom, tube_r, bulb_cy, bulb_r);
    let _ = cr.stroke();

    // Inner subtle frosted fill
    cr.set_source_rgba(0.10, 0.12, 0.15, 0.55);
    draw_tube_path(&cr, tube_x, tube_top, tube_bottom, tube_r, bulb_cy, bulb_r);
    let _ = cr.fill();

    // Outer crisp white/light stroke
    let outline_alpha = if live_temp_c.is_some() { 0.96 } else { 0.65 };
    cr.set_source_rgba(0.96, 0.97, 0.99, outline_alpha);
    cr.set_line_width(2.4);
    draw_tube_path(&cr, tube_x, tube_top, tube_bottom, tube_r, bulb_cy, bulb_r);
    let _ = cr.stroke();

    // Mercury bulb & column when receiving live beacons
    if live_temp_c.is_some() {
        cr.set_source_rgba(fr, fg, fb, 1.0);
        cr.arc(tube_x, bulb_cy, 3.6, 0.0, 2.0 * PI);
        let _ = cr.fill();

        let col_top = 19.0 - fill_ratio * 12.2;
        cr.set_line_width(3.0);
        cr.move_to(tube_x, bulb_cy - 1.5);
        cr.line_to(tube_x, col_top);
        let _ = cr.stroke();

        // Tiny specular highlight on bulb
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.55);
        cr.arc(tube_x - 1.3, bulb_cy - 1.3, 1.0, 0.0, 2.0 * PI);
        let _ = cr.fill();
    } else {
        // Muted center dot when waiting / no fresh beacon
        cr.set_source_rgba(0.75, 0.78, 0.84, 0.65);
        cr.arc(tube_x, bulb_cy, 2.2, 0.0, 2.0 * PI);
        let _ = cr.fill();
    }

    // Small tick marks on the right side
    cr.set_source_rgba(0.96, 0.97, 0.99, if live_temp_c.is_some() { 0.75 } else { 0.35 });
    cr.set_line_width(1.6);
    for y in [8.5, 12.5, 16.5] {
        cr.move_to(22.2, y);
        cr.line_to(25.2, y);
        let _ = cr.stroke();
    }

    // Optional syncing indicator dot
    if syncing {
        cr.set_source_rgba(0.10, 0.12, 0.15, 0.95);
        cr.arc(25.5, 6.5, 4.6, 0.0, 2.0 * PI);
        let _ = cr.fill();
        cr.set_source_rgba(0.98, 0.76, 0.18, 1.0);
        cr.arc(25.5, 6.5, 3.2, 0.0, 2.0 * PI);
        let _ = cr.fill();
    }

    drop(cr);
    surface_to_sni_pixmap(&mut surface)
}

fn draw_tube_path(
    cr: &Context,
    cx: f64,
    top: f64,
    bottom: f64,
    r: f64,
    bulb_cy: f64,
    bulb_r: f64,
) {
    let dy = bulb_cy - bottom;
    let angle = (r / bulb_r).clamp(-0.99, 0.99).asin();
    let start_ang = -PI / 2.0 + angle;
    let end_ang = 3.0 * PI / 2.0 - angle;
    let _ = dy;

    cr.new_path();
    cr.arc(cx, top + r, r, PI, 0.0);
    cr.line_to(cx + r, bottom);
    cr.arc(cx, bulb_cy, bulb_r, start_ang, end_ang);
    cr.close_path();
}

pub fn render_badge_pixmaps(label: &str, temp_c: f64, syncing: bool) -> Vec<SniPixmap> {
    [22, 32, 64]
        .into_iter()
        .map(|size| render_badge_single(size, label, temp_c, syncing))
        .collect()
}

pub fn render_badge_single(size: i32, label: &str, temp_c: f64, syncing: bool) -> SniPixmap {
    let mut surface = ImageSurface::create(Format::ARgb32, size, size).expect("surface");
    let cr = Context::new(&surface).expect("context");
    let s = size as f64;
    let (ar, ag, ab) = temp_accent_rgb(temp_c);

    // High-contrast dark rounded squircle with temperature-colored accent border
    let pad = s * 0.06;
    let rad = s * 0.24;
    rounded_rect(&cr, pad, pad, s - 2.0 * pad, s - 2.0 * pad, rad);
    cr.set_source_rgba(0.08, 0.10, 0.14, 0.92);
    let _ = cr.fill_preserve();
    cr.set_source_rgba(ar, ag, ab, 0.95);
    cr.set_line_width((s * 0.075).max(1.4));
    let _ = cr.stroke();

    // Crisp Pango numeric text centered inside badge
    let layout = pangocairo::functions::create_layout(&cr);
    let mut font = pango::FontDescription::new();
    font.set_family("Sans");
    font.set_weight(pango::Weight::Bold);
    let font_px = if label.len() <= 2 {
        s * 0.44
    } else if label.len() == 3 {
        s * 0.36
    } else {
        s * 0.30
    };
    font.set_absolute_size(font_px * pango::SCALE as f64);
    layout.set_font_description(Some(&font));
    layout.set_text(label);
    let (tw, th) = layout.pixel_size();
    cr.move_to((s - tw as f64) / 2.0, (s - th as f64) / 2.0 - s * 0.02);
    cr.set_source_rgba(0.98, 0.99, 1.0, 1.0);
    pangocairo::functions::show_layout(&cr, &layout);

    if syncing {
        cr.set_source_rgba(0.98, 0.76, 0.18, 1.0);
        cr.arc(s * 0.84, s * 0.16, (s * 0.11).max(2.0), 0.0, 2.0 * PI);
        let _ = cr.fill();
    }

    drop(cr);
    surface_to_sni_pixmap(&mut surface)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_all_icon_variants_with_valid_buffers() {
        let live = render_thermometer_pixmaps(Some(23.4), false);
        assert_eq!(live.len(), 3);
        for (w, h, buf) in live {
            assert_eq!(buf.len(), (w * h * 4) as usize);
            assert!(buf.iter().any(|&b| b > 0));
        }

        let idle = render_thermometer_single(32, None, false);
        assert_eq!(idle.2.len(), 32 * 32 * 4);
        assert!(idle.2.iter().any(|&b| b > 0));

        let badge = render_badge_pixmaps("24°", 24.0, true);
        assert_eq!(badge.len(), 3);
        assert_eq!(badge[1].2.len(), 32 * 32 * 4);
    }
}
