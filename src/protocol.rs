use anyhow::{bail, Result};
use chrono::{DateTime, Duration, Local, Timelike, Utc};
use serde::{Deserialize, Serialize};

pub const GOVEE_MFG_ID: u16 = 0xEC88;
pub const UUID_INFO: &str = "494e5445-4c4c-495f-524f-434b535f2011";
pub const UUID_CONTROL: &str = "494e5445-4c4c-495f-524f-434b535f2012";
pub const UUID_DATA: &str = "494e5445-4c4c-495f-524f-434b535f2013";
pub const MAX_HISTORY_MINUTES: u16 = 20 * 24 * 60; // 28,800 minutes (20 days)
pub const OPCODE_HW_VERSION: u8 = 0x0D;
pub const OPCODE_FW_VERSION: u8 = 0x0E;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum TempUnit {
    #[default]
    Celsius,
    Fahrenheit,
}

impl TempUnit {
    pub fn symbol(self) -> &'static str {
        match self {
            TempUnit::Celsius => "°C",
            TempUnit::Fahrenheit => "°F",
        }
    }

    pub fn short_symbol(self) -> char {
        match self {
            TempUnit::Celsius => 'C',
            TempUnit::Fahrenheit => 'F',
        }
    }

    pub fn convert(self, temp_c: f64) -> f64 {
        match self {
            TempUnit::Celsius => temp_c,
            TempUnit::Fahrenheit => temp_c * 9.0 / 5.0 + 32.0,
        }
    }

    pub fn format_temp(self, temp_c: f64) -> String {
        format!("{:.1} {}", self.convert(temp_c), self.symbol())
    }

    pub fn format_temp_compact(self, temp_c: f64) -> String {
        format!("{:.1}°{}", self.convert(temp_c), self.short_symbol())
    }

    pub fn other(self) -> Self {
        match self {
            TempUnit::Celsius => TempUnit::Fahrenheit,
            TempUnit::Fahrenheit => TempUnit::Celsius,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DecodedAdvertisement {
    pub temp_c: f64,
    pub humidity_pct: f64,
    pub battery_pct: u8,
    pub raw_hex: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryPoint {
    pub timestamp_unix: i64,
    pub temp_c: f64,
    pub humidity_pct: f64,
}

impl HistoryPoint {
    pub fn utc_datetime(&self) -> DateTime<Utc> {
        DateTime::from_timestamp(self.timestamp_unix, 0).unwrap_or(DateTime::UNIX_EPOCH)
    }

    pub fn local_datetime(&self) -> DateTime<Local> {
        self.utc_datetime().with_timezone(&Local)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct VerifiedHistory {
    pub points: Vec<HistoryPoint>,
    pub packets_verified: usize,
    pub expected_packets: usize,
    pub missing_readings: usize,
    pub requested_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComfortZone {
    Optimal,
    Dry,
    Humid,
    Cool,
    Warm,
}

impl ComfortZone {
    pub fn label(self) -> &'static str {
        match self {
            ComfortZone::Optimal => "Optimal",
            ComfortZone::Dry => "Dry Air",
            ComfortZone::Humid => "Humid",
            ComfortZone::Cool => "Cool",
            ComfortZone::Warm => "Warm",
        }
    }

    pub fn css_class(self) -> &'static str {
        match self {
            ComfortZone::Optimal => "badge-optimal",
            ComfortZone::Dry => "badge-warn",
            ComfortZone::Humid => "badge-humid",
            ComfortZone::Cool => "badge-cool",
            ComfortZone::Warm => "badge-warm",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoldRisk {
    Low,
    Moderate,
    Elevated,
}

impl MoldRisk {
    pub fn label(self) -> &'static str {
        match self {
            MoldRisk::Low => "Low Risk",
            MoldRisk::Moderate => "Moderate",
            MoldRisk::Elevated => "Elevated",
        }
    }

    pub fn css_class(self) -> &'static str {
        match self {
            MoldRisk::Low => "badge-optimal",
            MoldRisk::Moderate => "badge-warn",
            MoldRisk::Elevated => "badge-danger",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Psychrometrics {
    pub dew_point_c: f64,
    pub wet_bulb_c: f64,
    pub apparent_temp_c: f64,
    pub es_hpa: f64,
    pub e_hpa: f64,
    pub vpd_kpa: f64,
    pub absolute_humidity_g_m3: f64,
    pub comfort: ComfortZone,
    pub mold_risk: MoldRisk,
}

impl Psychrometrics {
    pub fn from_reading(temp_c: f64, humidity_pct: f64) -> Self {
        let rh = humidity_pct.clamp(0.1, 100.0);

        // Dew point via Magnus-Tetens approximation (Alduchov & Eskridge coefficients).
        let a = 17.625;
        let b = 243.04;
        let alpha = (rh / 100.0).ln() + (a * temp_c) / (b + temp_c);
        let dew_point_c = (b * alpha) / (a - alpha);

        // Saturation & actual vapor pressure (hPa) and VPD (kPa).
        let es_hpa = 6.112 * ((17.67 * temp_c) / (temp_c + 243.5)).exp();
        let e_hpa = es_hpa * (rh / 100.0);
        let vpd_kpa = ((es_hpa - e_hpa) / 10.0).max(0.0);

        // Absolute humidity (g/m^3).
        let absolute_humidity_g_m3 = (216.7 * e_hpa) / (temp_c + 273.15);

        // Wet-bulb temperature via Stull (2011) empirical equation.
        let wet_bulb_c = temp_c * (0.151_977 * (rh + 8.313_659).sqrt()).atan()
            + (temp_c + rh).atan()
            - (rh - 1.676_331).atan()
            + 0.003_918_38 * rh.powf(1.5) * (0.023_101 * rh).atan()
            - 4.686_035;

        // Feels-like / apparent temperature: Rothfusz Heat Index in hot humid conditions,
        // otherwise Steadman indoor apparent temperature (wind = 0 m/s).
        let apparent_temp_c = if temp_c >= 26.7 && humidity_pct >= 40.0 {
            heat_index_c(temp_c, rh)
        } else {
            temp_c + 0.33 * e_hpa - 4.0
        };

        let comfort = if humidity_pct < 35.0 {
            ComfortZone::Dry
        } else if humidity_pct > 60.0 {
            ComfortZone::Humid
        } else if temp_c < 20.0 {
            ComfortZone::Cool
        } else if temp_c > 26.0 {
            ComfortZone::Warm
        } else {
            ComfortZone::Optimal
        };

        let mold_risk = if humidity_pct >= 68.0 {
            MoldRisk::Elevated
        } else if humidity_pct >= 60.0 {
            MoldRisk::Moderate
        } else {
            MoldRisk::Low
        };

        Self {
            dew_point_c,
            wet_bulb_c,
            apparent_temp_c,
            es_hpa,
            e_hpa,
            vpd_kpa,
            absolute_humidity_g_m3,
            comfort,
            mold_risk,
        }
    }
}

fn heat_index_c(temp_c: f64, rh: f64) -> f64 {
    let t = temp_c * 9.0 / 5.0 + 32.0;
    let hi_f = -42.379
        + 2.049_015_23 * t
        + 10.143_331_27 * rh
        - 0.224_755_41 * t * rh
        - 0.006_837_83 * t * t
        - 0.054_817_17 * rh * rh
        + 0.001_228_74 * t * t * rh
        + 0.000_852_82 * t * rh * rh
        - 0.000_001_99 * t * t * rh * rh;
    (hi_f - 32.0) * 5.0 / 9.0
}

pub fn format_bytes_hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Decode a three-byte temperature and humidity sample from BLE or history.
pub fn decode_measurement(data: &[u8]) -> Option<(f64, f64)> {
    if data.len() != 3 {
        return None;
    }
    let packed = ((data[0] as u32) << 16) | ((data[1] as u32) << 8) | (data[2] as u32);
    let abs_val = (packed & 0x7F_FFFF) as i32;
    let mut temp_tenths = abs_val / 1000;
    let hum_tenths = abs_val % 1000;
    if (packed & 0x80_0000) != 0 {
        temp_tenths = -temp_tenths;
    }
    if !(-400..=1000).contains(&temp_tenths) || !(0..=1000).contains(&hum_tenths) {
        return None;
    }
    Some((temp_tenths as f64 / 10.0, hum_tenths as f64 / 10.0))
}

/// Decode the six bytes under manufacturer ID 0xEC88, ignoring error frames.
pub fn decode_advertisement(payload: &[u8]) -> Option<DecodedAdvertisement> {
    if payload.len() != 6 || payload[4] > 100 {
        // High bit of battery byte flags a sensor error frame.
        return None;
    }
    let (temp_c, humidity_pct) = decode_measurement(&payload[1..4])?;
    Some(DecodedAdvertisement {
        temp_c,
        humidity_pct,
        battery_pct: payload[4],
        raw_hex: format_bytes_hex(payload),
    })
}

pub fn xor_checksum(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0u8, |acc, &b| acc ^ b)
}

pub fn build_history_request(minutes: u16) -> Result<[u8; 20]> {
    if !(1..=MAX_HISTORY_MINUTES).contains(&minutes) {
        bail!("Choose between 1 and {MAX_HISTORY_MINUTES} minutes.");
    }
    let mut packet = [0u8; 20];
    packet[0] = 0x33;
    packet[1] = 0x01;
    let [hi, lo] = minutes.to_be_bytes();
    packet[2] = hi;
    packet[3] = lo;
    packet[4] = 0x00;
    packet[5] = 0x01;
    packet[19] = xor_checksum(&packet[..19]);
    Ok(packet)
}

pub fn build_info_command(opcode: u8) -> [u8; 20] {
    let mut packet = [0u8; 20];
    packet[0] = 0xAA;
    packet[1] = opcode;
    packet[19] = xor_checksum(&packet[..19]);
    packet
}

pub fn parse_version_reply(packet: &[u8], expected_opcode: u8) -> Option<String> {
    if packet.len() != 20 || xor_checksum(packet) != 0 {
        return None;
    }
    if packet[0] != 0xAA || packet[1] != expected_opcode {
        return None;
    }
    let payload = &packet[2..19];
    let end = payload
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(payload.len());
    let text = std::str::from_utf8(&payload[..end]).ok()?.trim();
    if text.is_empty()
        || !text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'_')
    {
        return None;
    }
    Some(text.to_string())
}

pub fn decode_history_capture(
    requested_at: DateTime<Utc>,
    limit_minutes: u16,
    replies: &[[u8; 20]],
    frames: &[[u8; 20]],
) -> Result<VerifiedHistory> {
    if !(1..=MAX_HISTORY_MINUTES).contains(&limit_minutes) {
        bail!("Invalid history lookback limit: {limit_minutes}");
    }
    if replies.len() != 2 || &replies[0][..2] != b"\x33\x01" || &replies[1][..2] != b"\xee\x01" {
        bail!("Missing start or completion message from sensor.");
    }
    if replies.iter().any(|r| xor_checksum(r) != 0) {
        bail!("Invalid history control message checksum.");
    }
    let expected = u16::from_be_bytes([replies[1][2], replies[1][3]]) as usize;
    if frames.len() != expected {
        bail!(
            "Received {} of {} history packets. Please retry.",
            frames.len(),
            expected
        );
    }

    let anchor = requested_at
        .with_second(0)
        .and_then(|dt| dt.with_nanosecond(0))
        .unwrap_or(requested_at);

    let mut previous_offset: Option<u16> = None;
    let mut max_minutes_ago: Option<u16> = None;
    let mut points = Vec::with_capacity(frames.len() * 6);

    for frame in frames {
        let offset = u16::from_be_bytes([frame[0], frame[1]]);
        if offset < 1 || offset > limit_minutes {
            bail!("Unexpected packet offset {offset} outside 1..={limit_minutes}.");
        }
        if let Some(prev) = previous_offset {
            if prev.checked_sub(offset) != Some(6) {
                bail!("Unexpected packet order at minute offset {offset} (previous {prev}).");
            }
        }
        previous_offset = Some(offset);
        if max_minutes_ago.is_none() {
            max_minutes_ago = Some(offset);
        }

        for i in 0..6u16 {
            let start = 2 + (i as usize) * 3;
            let sample = &frame[start..start + 3];
            if sample == [0xFF, 0xFF, 0xFF] {
                continue;
            }
            let Some((temp_c, humidity_pct)) = decode_measurement(sample) else {
                bail!("Invalid reading at minute offset {}.", offset.saturating_sub(i));
            };
            if offset <= i {
                bail!("Sample index {i} exceeds packet offset {offset}.");
            }
            let minutes_ago = offset - i;
            let ts = anchor - Duration::minutes(minutes_ago as i64);
            points.push(HistoryPoint {
                timestamp_unix: ts.timestamp(),
                temp_c,
                humidity_pct,
            });
        }
    }

    // Chronological order (oldest -> newest).
    points.sort_by_key(|p| p.timestamp_unix);

    let missing_readings = max_minutes_ago
        .map(|first| (first as usize).saturating_sub(points.len()))
        .unwrap_or(0);

    Ok(VerifiedHistory {
        points,
        packets_verified: frames.len(),
        expected_packets: expected,
        missing_readings,
        requested_at,
    })
}

pub fn rssi_quality(rssi: i16) -> (&'static str, u8) {
    if rssi >= -60 {
        ("Excellent", 4)
    } else if rssi >= -72 {
        ("Good", 3)
    } else if rssi >= -82 {
        ("Fair", 2)
    } else {
        ("Weak", 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_positive_and_negative_measurements() {
        // 0x036238 = 221752 -> 22.1 C, 75.2%
        let (t, h) = decode_measurement(&[0x03, 0x62, 0x38]).unwrap();
        assert!((t - 22.1).abs() < 1e-9);
        assert!((h - 75.2).abs() < 1e-9);

        // Negative: 0x800000 | 123450 = -12.3 C, 45.0%
        let packed = 0x80_0000u32 | 123_450u32;
        let bytes = [
            ((packed >> 16) & 0xFF) as u8,
            ((packed >> 8) & 0xFF) as u8,
            (packed & 0xFF) as u8,
        ];
        let (t, h) = decode_measurement(&bytes).unwrap();
        assert!((t - (-12.3)).abs() < 1e-9);
        assert!((h - 45.0).abs() < 1e-9);

        // Out of range rejected.
        assert!(decode_measurement(&[0x7F, 0xFF, 0xFF]).is_none());
        assert!(decode_measurement(&[0x03, 0x62]).is_none());
    }

    #[test]
    fn decode_advertisement_handles_error_frames() {
        let valid = [0x00, 0x03, 0x62, 0x38, 92, 0x00];
        let decoded = decode_advertisement(&valid).unwrap();
        assert!((decoded.temp_c - 22.1).abs() < 1e-9);
        assert!((decoded.humidity_pct - 75.2).abs() < 1e-9);
        assert_eq!(decoded.battery_pct, 92);
        assert_eq!(decoded.raw_hex, "00 03 62 38 5c 00");

        let error_frame = [0x00, 0x03, 0x62, 0x38, 0x80 | 50, 0x00];
        assert!(decode_advertisement(&error_frame).is_none());
        assert!(decode_advertisement(&[0x00, 0x01, 0x02]).is_none());
    }

    #[test]
    fn history_request_matches_known_capture() {
        let req = build_history_request(MAX_HISTORY_MINUTES).unwrap();
        let hex: String = req.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "33017080000100000000000000000000000000c3");
        assert!(build_history_request(0).is_err());
        assert!(build_history_request(MAX_HISTORY_MINUTES + 1).is_err());
    }

    #[test]
    fn parse_version_replies() {
        let mut hw = [0u8; 20];
        hw[0] = 0xAA;
        hw[1] = OPCODE_HW_VERSION;
        let ver = b"1.03.02";
        hw[2..2 + ver.len()].copy_from_slice(ver);
        hw[19] = xor_checksum(&hw[..19]);
        assert_eq!(
            parse_version_reply(&hw, OPCODE_HW_VERSION).as_deref(),
            Some("1.03.02")
        );
        hw[19] ^= 0xFF;
        assert!(parse_version_reply(&hw, OPCODE_HW_VERSION).is_none());
    }

    #[test]
    fn verify_real_json_capture_matches_csv() {
        let json_text = include_str!("../tests/fixtures/sample_12pt.json");
        let csv_text = include_str!("../tests/fixtures/sample_12pt.csv");

        #[derive(Deserialize)]
        struct Capture {
            requested_at: String,
            replies: Vec<String>,
            frames: Vec<String>,
        }

        fn parse_hex20(s: &str) -> [u8; 20] {
            let mut out = [0u8; 20];
            for (i, slot) in out.iter_mut().enumerate() {
                *slot = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap();
            }
            out
        }

        let cap: Capture = serde_json::from_str(json_text).unwrap();
        let requested_at = DateTime::parse_from_rfc3339(&cap.requested_at)
            .unwrap()
            .with_timezone(&Utc);
        let replies: Vec<[u8; 20]> = cap.replies.iter().map(|s| parse_hex20(s)).collect();
        let frames: Vec<[u8; 20]> = cap.frames.iter().map(|s| parse_hex20(s)).collect();

        let history =
            decode_history_capture(requested_at, MAX_HISTORY_MINUTES, &replies, &frames).unwrap();
        assert_eq!(history.packets_verified, 2);
        assert_eq!(history.missing_readings, 0);

        let mut rdr = csv::Reader::from_reader(csv_text.as_bytes());
        let mut expected_rows = Vec::new();
        for rec in rdr.records() {
            let r = rec.unwrap();
            let temp: f64 = r[2].parse().unwrap();
            let hum: f64 = r[3].parse().unwrap();
            expected_rows.push((temp, hum));
        }

        assert_eq!(history.points.len(), expected_rows.len());
        for (pt, (et, eh)) in history.points.iter().zip(expected_rows.iter()) {
            assert!((pt.temp_c - et).abs() < 1e-6);
            assert!((pt.humidity_pct - eh).abs() < 1e-6);
        }
    }

    #[test]
    fn psychrometrics_sanity() {
        let p = Psychrometrics::from_reading(22.0, 50.0);
        assert!((p.dew_point_c - 11.1).abs() < 0.3);
        assert!(p.absolute_humidity_g_m3 > 9.0 && p.absolute_humidity_g_m3 < 10.5);
        assert!(p.vpd_kpa > 1.2 && p.vpd_kpa < 1.45);
        assert!(p.wet_bulb_c > 14.5 && p.wet_bulb_c < 16.0);
        assert_eq!(p.comfort, ComfortZone::Optimal);
        assert_eq!(p.mold_risk, MoldRisk::Low);

        let humid = Psychrometrics::from_reading(25.0, 72.0);
        assert_eq!(humid.comfort, ComfortZone::Humid);
        assert_eq!(humid.mold_risk, MoldRisk::Elevated);
    }
}
