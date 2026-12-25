use std::sync::{Arc, LazyLock};

use crate::engine::profiles_store::ControllerAppearance;
use crate::i18n::{t_args_str, t_str};
use crate::protocol::{BatteryStatus, Transport};
use crate::ui::theme::Theme;

// OS presentation of the rendered banner + chime playback (layered window + PlaySound on
// Windows; see `toast/sys_linux.rs` for Linux).
#[cfg_attr(windows, path = "toast/sys_windows.rs")]
#[cfg_attr(target_os = "linux", path = "toast/sys_linux.rs")]
#[cfg_attr(target_os = "macos", path = "toast/sys_macos.rs")]
mod sys;
pub use self::sys::{play_notify_sound, show_toast_popup};

const SVG_DUALSENSE_WHITE: &str = include_str!("../../assets/toast_svgs/dualsense white.svg");
const SVG_DUALSENSE_BLACK: &str = include_str!("../../assets/toast_svgs/dualsense black.svg");
const SVG_EDGE_WHITE: &str = include_str!("../../assets/toast_svgs/edge white.svg");
const SVG_EDGE_BLACK: &str = include_str!("../../assets/toast_svgs/edge black.svg");
const NOTIFY_WAV_BYTES: &[u8] = include_bytes!("../../assets/notify.wav");
const FONT_SOURCESANS_500: &[u8] = include_bytes!("../../assets/fonts/SourceSans3-500.ttf");
const FONT_SOURCESANS_600: &[u8] = include_bytes!("../../assets/fonts/SourceSans3-600.ttf");

const CANVAS_W: f32 = 442.0;
const CANVAS_H: f32 = 96.0;
const SLIDE_DISTANCE_LOGICAL: f32 = 56.0;
const MARGIN_RIGHT_LOGICAL: f32 = 20.0;
const MARGIN_TOP_LOGICAL: f32 = 20.0;

const ENTER_MS: f32 = 300.0;
const HOLD_MS: f32 = 3100.0;
const EXIT_MS: f32 = 300.0;
const TOTAL_MS: f32 = ENTER_MS + HOLD_MS + EXIT_MS;


/// Converts a 0..=100 UI volume percentage to a linear PCM amplitude gain using a
/// perceptual cubic taper (`(vol / 100)^3`), so 50% sounds roughly half/quarter as loud
/// (-18 dB) rather than barely quieter (-6 dB).
#[inline]
pub fn volume_percent_to_gain(volume_percent: u8) -> f32 {
    let t = (volume_percent.min(100) as f32) / 100.0;
    t * t * t
}

/// Scales the 16-bit PCM sample data in a standard RIFF/WAVE buffer by `volume_percent` (0..=100).
pub fn scale_wav_pcm16(wav: &[u8], volume_percent: u8) -> Vec<u8> {
    let mut out = wav.to_vec();
    let vol = volume_percent.min(100);
    if vol == 100 || out.len() < 12 || &out[0..4] != b"RIFF" || &out[8..12] != b"WAVE" {
        return out;
    }

    let gain = volume_percent_to_gain(vol);
    let mut is_pcm16 = false;
    let mut offset = 12usize;

    while offset + 8 <= out.len() {
        let chunk_id = [
            out[offset],
            out[offset + 1],
            out[offset + 2],
            out[offset + 3],
        ];
        let chunk_size = u32::from_le_bytes([
            out[offset + 4],
            out[offset + 5],
            out[offset + 6],
            out[offset + 7],
        ]) as usize;
        let data_start = offset + 8;
        let data_end = data_start.saturating_add(chunk_size).min(out.len());

        if &chunk_id == b"fmt " && data_end - data_start >= 16 {
            let audio_format = u16::from_le_bytes([out[data_start], out[data_start + 1]]);
            let bits_per_sample = u16::from_le_bytes([out[data_start + 14], out[data_start + 15]]);
            is_pcm16 = audio_format == 1 && bits_per_sample == 16;
        } else if &chunk_id == b"data" && is_pcm16 {
            for sample_bytes in out[data_start..data_end].chunks_exact_mut(2) {
                let sample = i16::from_le_bytes([sample_bytes[0], sample_bytes[1]]);
                let scaled = ((sample as f32) * gain)
                    .round()
                    .clamp(i16::MIN as f32, i16::MAX as f32) as i16;
                sample_bytes.copy_from_slice(&scaled.to_le_bytes());
            }
            break;
        }

        let padded = chunk_size.saturating_add(chunk_size & 1);
        offset = match data_start.checked_add(padded) {
            Some(next) if next > offset => next,
            _ => break,
        };
    }

    out
}


#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Connected,
    Disconnected,
    LowBattery,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToastPalette {
    pub is_dark: bool,
    pub bg_top: u32,
    pub bg_bot: u32,
    pub title: u32,
    pub muted: u32,
    pub batt_well: u32,
    pub batt_high: u32,
    pub positive: u32,
    pub notice: u32,
    pub negative: u32,
    pub border: u32,
}

impl ToastPalette {
    pub fn from_theme(theme: &Theme) -> Self {
        Self {
            is_dark: theme.is_dark,
            bg_top: if theme.is_dark {
                theme.bg_panel
            } else {
                theme.gray_25
            },
            bg_bot: theme.bg_canvas,
            title: theme.text_heading,
            muted: theme.text_secondary,
            batt_well: if theme.is_dark {
                theme.gray_25
            } else {
                theme.gray_200
            },
            batt_high: theme.text_primary,
            positive: theme.positive,
            notice: theme.notice,
            negative: theme.negative,
            border: if theme.is_dark {
                theme.gray_400
            } else {
                theme.border_divider
            },
        }
    }
}

#[derive(Debug, Clone)]
pub struct ToastPayload {
    pub product_id: u16,
    pub appearance: ControllerAppearance,
    pub kind: ToastKind,
    #[allow(dead_code)]
    pub transport: Transport,
    pub battery_percent: Option<u8>,
    pub battery_status: BatteryStatus,
    /// Lightbar LED RGB color to tint the SVG LEDs when connected.
    pub led_rgb: [u8; 3],
    pub play_sound: bool,
    /// Notification chime volume percentage (0..=100, default 100).
    pub sound_volume_percent: u8,
    /// Visual scale percentage (50..=200, default 100).
    pub scale_percent: u16,
    /// Surface & status colors matching the active DSMaster palette.
    pub palette: ToastPalette,
}

#[cfg(windows)]
fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn format_hex(rgb: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2])
}

fn lighten_rgb(rgb: [u8; 3], amount: f32) -> [u8; 3] {
    [
        (rgb[0] as f32 + (255.0 - rgb[0] as f32) * amount)
            .round()
            .clamp(0.0, 255.0) as u8,
        (rgb[1] as f32 + (255.0 - rgb[1] as f32) * amount)
            .round()
            .clamp(0.0, 255.0) as u8,
        (rgb[2] as f32 + (255.0 - rgb[2] as f32) * amount)
            .round()
            .clamp(0.0, 255.0) as u8,
    ]
}

fn darken_rgb(rgb: [u8; 3], factor: f32) -> [u8; 3] {
    [
        (rgb[0] as f32 * factor).round().clamp(0.0, 255.0) as u8,
        (rgb[1] as f32 * factor).round().clamp(0.0, 255.0) as u8,
        (rgb[2] as f32 * factor).round().clamp(0.0, 255.0) as u8,
    ]
}

/// Replaces the template lightbar LED gradient colors in the DualSense SVGs with the
/// active lightbar RGB (or a dimmed off-state when disconnected).
pub fn tint_controller_svg(svg_template: &str, led_rgb: Option<[u8; 3]>) -> String {
    match led_rgb {
        Some(rgb) => {
            let hi = format_hex(lighten_rgb(rgb, 0.35));
            let mid = format_hex(rgb);
            let lo = format_hex(darken_rgb(rgb, 0.72));
            svg_template
                .replace("#4d88ff", &hi)
                .replace("#1f5cff", &mid)
                .replace("#1540d6", &lo)
        }
        None => svg_template
            .replace("#4d88ff", "#343946")
            .replace("#1f5cff", "#252934")
            .replace("#1540d6", "#1a1d26")
            .replace("#e6f0ff", "#2e3340")
            .replace("#eef4ff", "#2e3340"),
    }
}

fn select_svg_template(appearance: ControllerAppearance, detected_is_edge: bool) -> &'static str {
    let (use_edge, use_black) = appearance.resolve(detected_is_edge);
    match (use_edge, use_black) {
        (true, true) => SVG_EDGE_BLACK,
        (true, false) => SVG_EDGE_WHITE,
        (false, true) => SVG_DUALSENSE_BLACK,
        (false, false) => SVG_DUALSENSE_WHITE,
    }
}

static TOAST_FONTS: LazyLock<Arc<resvg::usvg::fontdb::Database>> = LazyLock::new(|| {
    let mut db = resvg::usvg::fontdb::Database::new();
    db.load_font_data(FONT_SOURCESANS_500.to_vec());
    db.load_font_data(FONT_SOURCESANS_600.to_vec());
    db.load_system_fonts();
    Arc::new(db)
});

impl ToastPayload {
    fn model_name(&self) -> &'static str {
        if crate::protocol::constants::is_ds4(self.product_id) {
            return crate::protocol::constants::model_name(self.product_id);
        }
        let (use_edge, _) = self.appearance.resolve(self.product_id == crate::protocol::DUALSENSE_EDGE_PID);
        if use_edge {
            "DualSense Edge"
        } else {
            "DualSense"
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn desktop_text(&self) -> (String, String) {
        let percentage_text =
            |key, percent: u8| t_args_str(key, &[("percent", percent.min(100).into())]);
        let (title, body) = match self.kind {
            ToastKind::Connected => {
                let body = match (self.battery_status, self.battery_percent) {
                    (BatteryStatus::Full, _) => percentage_text("toast-battery-level", 100),
                    (BatteryStatus::Charging, Some(percent)) => {
                        percentage_text("toast-battery-charging", percent)
                    }
                    (BatteryStatus::Discharging, Some(percent)) => {
                        percentage_text("toast-battery-level", percent)
                    }
                    _ => String::new(),
                };
                ("toast-connected", body)
            }
            ToastKind::Disconnected => ("toast-disconnected", String::new()),
            ToastKind::LowBattery => {
                let body = match self.battery_percent {
                    Some(percent) => percentage_text("toast-low-battery-sub-with-level", percent),
                    None => t_str("toast-low-battery-sub"),
                };
                ("toast-low-battery", body)
            }
        };
        (
            t_args_str(title, &[("model", self.model_name().into())]),
            body,
        )
    }
}

fn build_banner_svg(payload: &ToastPayload) -> String {
    let model_name = payload.model_name();

    // Surface & status tokens derived from the active DSMaster palette.
    let p = payload.palette;
    let bg_top = format!("#{:06X}", p.bg_top);
    let bg_bot = format!("#{:06X}", p.bg_bot);
    let title_col = format!("#{:06X}", p.title);
    let muted_col = format!("#{:06X}", p.muted);
    let batt_well = format!("#{:06X}", p.batt_well);
    let batt_stroke = format!("#{:06X}", p.muted);
    let batt_high_fill = format!("#{:06X}", p.batt_high);
    let batt_pos_fill = format!("#{:06X}", p.positive);
    let batt_warn_fill = format!("#{:06X}", p.notice);
    let batt_neg_fill = format!("#{:06X}", p.negative);
    let low_sub_col = format!("#{:06X}", p.negative);
    let neutral_border = format!("#{:06X}", p.border);
    let (shadow_op, divider_col, divider_op, neutral_border_op, neg_border_op) = if p.is_dark {
        ("0.46", "#FFFFFF", "0.18", "0.95", "0.52")
    } else {
        ("0.22", "#151821", "0.14", "1.0", "0.65")
    };

    let (pill_stroke, pill_stroke_opacity, text_block, battery_block) = match payload.kind {
        ToastKind::Connected => {
            let title = t_args_str("toast-connected", &[("model", model_name.into())]);
            let charging = matches!(payload.battery_status, BatteryStatus::Charging);
            let pct = payload.battery_percent.unwrap_or(0).min(100);
            let fill_color = if charging {
                batt_pos_fill.as_str()
            } else if pct > 40 {
                batt_high_fill.as_str()
            } else if pct > 20 {
                batt_warn_fill.as_str()
            } else {
                batt_neg_fill.as_str()
            };
            let fill_w = (pct as f32 / 100.0 * 24.0).clamp(0.0, 24.0);
            let pct_label = match payload.battery_status {
                BatteryStatus::Charging => format!("{pct}%"),
                BatteryStatus::Full => "100%".to_owned(),
                BatteryStatus::Discharging if payload.battery_percent.is_some() => format!("{pct}%"),
                _ => String::new(),
            };
            let bolt = if charging {
                format!(
                    r##"<path d="M 392,32 L 388,38 L 391.5,38 L 390,43 L 394.5,37 L 391,37 Z" fill="{batt_pos_fill}" />"##
                )
            } else {
                String::new()
            };
            let pct_svg = if pct_label.is_empty() {
                String::new()
            } else {
                format!(
                    r##"<text x="391" y="62" text-anchor="middle" font-family="Source Sans 3" font-weight="500" font-size="11.5" fill="{muted_col}">{pct_label}</text>"##
                )
            };
            let text_svg = format!(
                r##"
            <text x="118" y="54" font-family="Source Sans 3" font-weight="600" font-size="17" fill="{title_col}">{title}</text>
            "##
            );
            let batt_svg = format!(
                r##"
            <g>
              <line x1="358" y1="26" x2="358" y2="70" stroke="{divider_col}" stroke-opacity="{divider_op}" stroke-width="1.2" />
              <rect x="375" y="31" width="30" height="15" rx="3.5" fill="{batt_well}" stroke="{batt_stroke}" stroke-opacity="0.85" stroke-width="1.4" />
              <rect x="378" y="34" width="{fill_w:.1}" height="9" rx="1.5" fill="{fill_color}" />
              <rect x="406" y="35.5" width="2.8" height="6" rx="1.2" fill="{batt_stroke}" fill-opacity="0.85" />
              {bolt}
              {pct_svg}
            </g>
            "##
            );
            (neutral_border, neutral_border_op, text_svg, batt_svg)
        }
        ToastKind::Disconnected => {
            let title = t_args_str("toast-disconnected", &[("model", model_name.into())]);
            let text_svg = format!(
                r##"
            <text x="118" y="54" font-family="Source Sans 3" font-weight="600" font-size="17" fill="{title_col}">{title}</text>
            "##
            );
            (neutral_border, neutral_border_op, text_svg, String::new())
        }
        ToastKind::LowBattery => {
            let title = t_args_str("toast-low-battery", &[("model", model_name.into())]);
            let sub = t_str("toast-low-battery-sub");
            let pct = payload.battery_percent.unwrap_or(0).min(100);
            let fill_w = if pct == 0 {
                0.0
            } else {
                (pct as f32 / 100.0 * 24.0).clamp(2.5, 24.0)
            };
            let pct_svg = if payload.battery_percent.is_some() {
                format!(
                    r##"<text x="391" y="62" text-anchor="middle" font-family="Source Sans 3" font-weight="600" font-size="11.5" fill="{batt_neg_fill}">{pct}%</text>"##
                )
            } else {
                String::new()
            };
            let text_svg = format!(
                r##"
            <text x="118" y="43" font-family="Source Sans 3" font-weight="600" font-size="16" fill="{title_col}">{title}</text>
            <text x="118" y="63" font-family="Source Sans 3" font-weight="500" font-size="12.5" fill="{low_sub_col}">{sub}</text>
            "##
            );
            let batt_svg = format!(
                r##"
            <g>
              <line x1="358" y1="26" x2="358" y2="70" stroke="{batt_neg_fill}" stroke-opacity="0.28" stroke-width="1.2" />
              <rect x="375" y="31" width="30" height="15" rx="3.5" fill="{batt_well}" stroke="{batt_neg_fill}" stroke-opacity="0.9" stroke-width="1.4" />
              <rect x="378" y="34" width="{fill_w:.1}" height="9" rx="1.5" fill="{batt_neg_fill}" />
              <rect x="406" y="35.5" width="2.8" height="6" rx="1.2" fill="{batt_neg_fill}" fill-opacity="0.9" />
              {pct_svg}
            </g>
            "##
            );
            (batt_neg_fill, neg_border_op, text_svg, batt_svg)
        }
    };

    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {CANVAS_W} {CANVAS_H}" width="{CANVAS_W}" height="{CANVAS_H}">
  <defs>
    <linearGradient id="pill-bg" x1="0%" y1="0%" x2="0%" y2="100%">
      <stop offset="0%" stop-color="{bg_top}" stop-opacity="0.98" />
      <stop offset="100%" stop-color="{bg_bot}" stop-opacity="0.98" />
    </linearGradient>
    <filter id="pill-shadow" x="-6%" y="-14%" width="112%" height="136%">
      <feDropShadow dx="0" dy="3" stdDeviation="5" flood-color="#000000" flood-opacity="{shadow_op}" />
    </filter>
  </defs>
  <rect x="10" y="10" width="422" height="76" rx="14" fill="url(#pill-bg)" stroke="{pill_stroke}" stroke-opacity="{pill_stroke_opacity}" stroke-width="1" filter="url(#pill-shadow)" />
  {text_block}
  {battery_block}
</svg>"##
    )
}

/// Renders the entire PS5-style notification (pill + text + battery + controller SVG inside)
/// into a premultiplied RGBA `tiny_skia::Pixmap` with true per-pixel alpha transparency.
pub fn render_toast_pixmap(payload: &ToastPayload, scale: f32) -> Option<tiny_skia::Pixmap> {
    let w = (CANVAS_W * scale).round().max(1.0) as u32;
    let h = (CANVAS_H * scale).round().max(1.0) as u32;
    let mut pixmap = tiny_skia::Pixmap::new(w, h)?;

    let opts = resvg::usvg::Options {
        fontdb: Arc::clone(&TOAST_FONTS),
        ..Default::default()
    };

    // 1. Render the dark rounded pill, text, and (when connected) battery indicator.
    let banner_svg = build_banner_svg(payload);
    let banner_tree = resvg::usvg::Tree::from_str(&banner_svg, &opts).ok()?;
    let banner_tf = tiny_skia::Transform::from_scale(scale, scale);
    resvg::render(&banner_tree, banner_tf, &mut pixmap.as_mut());

    paint_controller(&mut pixmap, payload, 20. * scale, 19. * scale, 88. * scale, 58. * scale)?;
    Some(pixmap)
}

fn paint_controller(
    pixmap: &mut tiny_skia::Pixmap,
    payload: &ToastPayload,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
) -> Option<()> {
    let led = match payload.kind {
        ToastKind::Connected => Some(payload.led_rgb),
        ToastKind::Disconnected => None,
        ToastKind::LowBattery => Some([239, 68, 68]),
    };
    let fit = |width: f32, height: f32| {
        let scale = (w / width).min(h / height);
        let tx = x + (w - width * scale) * 0.5;
        let ty = y + (h - height * scale) * 0.5;
        tiny_skia::Transform::from_scale(scale, scale).post_translate(tx, ty)
    };
    if crate::protocol::constants::is_ds4(payload.product_id) {
        static FRONT: LazyLock<Option<tiny_skia::Pixmap>> = LazyLock::new(|| {
            tiny_skia::Pixmap::decode_png(super::controller_view::DS4_FRONT).ok()
        });
        let front = FRONT.as_ref()?;
        let tf = fit(front.width() as f32, front.height() as f32);
        let paint = tiny_skia::PixmapPaint {
            quality: tiny_skia::FilterQuality::Bilinear,
            ..Default::default()
        };
        pixmap.draw_pixmap(0, 0, front.as_ref(), &paint, tf, None);
        if let Some([r, g, b]) = led {
            let mut paint = tiny_skia::Paint::default();
            paint.set_color_rgba8(r, g, b, 255);
            let strip = tiny_skia::Rect::from_xywh(260., 58., 220., 10.)?;
            pixmap.fill_rect(strip, &paint, tf, None);
        }
    } else {
        let edge = payload.product_id == crate::protocol::DUALSENSE_EDGE_PID;
        let template = select_svg_template(payload.appearance, edge);
        let svg = tint_controller_svg(template, led);
        let tree = resvg::usvg::Tree::from_str(&svg, &resvg::usvg::Options::default()).ok()?;
        resvg::render(&tree, fit(tree.size().width(), tree.size().height()), &mut pixmap.as_mut());
    }
    Some(())
}

/// Renders a square (`size`×`size`) rounded controller icon with straight RGBA8 pixels,
/// suitable for freedesktop desktop notifications (`image-data`) where a wide pill banner
/// would be squashed.
#[cfg(target_os = "linux")]
pub fn render_toast_square_icon(payload: &ToastPayload, size: u32) -> Option<(u32, u32, Vec<u8>)> {
    let size = size.clamp(32, 256);
    let mut pixmap = tiny_skia::Pixmap::new(size, size)?;
    let s = size as f32;
    let accent = match payload.kind {
        ToastKind::Connected => format_hex(payload.led_rgb),
        ToastKind::Disconnected => "#525866".to_owned(),
        ToastKind::LowBattery => "#ef4444".to_owned(),
    };
    let badge_bg = format!("#{:06X}", payload.palette.bg_top);
    let bg_svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{size}" height="{size}" viewBox="0 0 {size} {size}">
            <rect x="2" y="2" width="{w}" height="{w}" rx="{r}" fill="{badge_bg}" stroke="{accent}" stroke-opacity="0.65" stroke-width="2.5"/>
        </svg>"##,
        w = s - 4.0,
        r = (s * 0.22).round(),
    );
    if let Ok(bg_tree) = resvg::usvg::Tree::from_str(&bg_svg, &resvg::usvg::Options::default()) {
        resvg::render(&bg_tree, tiny_skia::Transform::identity(), &mut pixmap.as_mut());
    }
    paint_controller(&mut pixmap, payload, s * 0.14, s * 0.14, s * 0.72, s * 0.72)?;
    let rgba = pixmap
        .pixels()
        .iter()
        .flat_map(|px| {
            let c = px.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        })
        .collect();
    Some((size, size, rgba))
}

/// Computes `(alpha 0..=255, slide_offset_px)` for slide-left fade-in / slide-right fade-out.
pub fn animation_frame(elapsed_ms: f32, slide_px: f32) -> (u8, i32) {
    if elapsed_ms < ENTER_MS {
        let p = (elapsed_ms / ENTER_MS).clamp(0.0, 1.0);
        let ease_out = 1.0 - (1.0 - p).powi(3);
        (
            (ease_out * 255.0).round().clamp(0.0, 255.0) as u8,
            (slide_px * (1.0 - ease_out)).round() as i32,
        )
    } else if elapsed_ms < ENTER_MS + HOLD_MS {
        (255, 0)
    } else {
        let p = ((elapsed_ms - ENTER_MS - HOLD_MS) / EXIT_MS).clamp(0.0, 1.0);
        let ease_in = p.powi(3);
        (
            ((1.0 - ease_in) * 255.0).round().clamp(0.0, 255.0) as u8,
            (slide_px * ease_in).round() as i32,
        )
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tint_controller_svg_replaces_led_gradient_colors() {
        let tinted = tint_controller_svg(SVG_EDGE_WHITE, Some([255, 0, 128]));
        assert!(!tinted.contains("#1f5cff"));
        assert!(tinted.contains("#ff0080"));
    }

    #[test]
    fn renders_connected_and_disconnected_toast_pixmaps() {
        for kind in [
            ToastKind::Connected,
            ToastKind::Disconnected,
            ToastKind::LowBattery,
        ] {
            for appearance in ControllerAppearance::ALL {
                let (battery_percent, battery_status) = match kind {
                    ToastKind::Connected => (Some(80), BatteryStatus::Discharging),
                    ToastKind::Disconnected => (None, BatteryStatus::Unknown),
                    ToastKind::LowBattery => (Some(15), BatteryStatus::Discharging),
                };
                let payload = ToastPayload {
                    product_id: crate::protocol::DUALSENSE_EDGE_PID,
                    appearance,
                    kind,
                    transport: Transport::Bluetooth,
                    battery_percent,
                    battery_status,
                    led_rgb: [31, 92, 255],
                    play_sound: false,
                    sound_volume_percent: 100,
                    scale_percent: 100,
                    palette: ToastPalette::from_theme(&Theme::dark()),
                };
                let pm = render_toast_pixmap(&payload, 1.0).expect("toast pixmap should render");
                assert_eq!(pm.width(), CANVAS_W as u32);
                assert_eq!(pm.height(), CANVAS_H as u32);
                // Top-right outer corner must remain fully transparent (no DWM/background leak).
                let top_right_alpha = pm.data()[((pm.width() - 1) * 4 + 3) as usize];
                assert_eq!(top_right_alpha, 0);
            }
        }
    }

    #[test]
    fn low_battery_banner_svg_contains_warning_text_and_accent() {
        let dark_theme = Theme::dark();
        let edge_payload = ToastPayload {
            product_id: crate::protocol::DUALSENSE_EDGE_PID,
            appearance: ControllerAppearance::AutoWhite,
            kind: ToastKind::LowBattery,
            transport: Transport::Bluetooth,
            battery_percent: Some(15),
            battery_status: BatteryStatus::Discharging,
            led_rgb: [239, 68, 68],
            play_sound: false,
            sound_volume_percent: 100,
            scale_percent: 100,
            palette: ToastPalette::from_theme(&dark_theme),
        };
        let edge_svg = build_banner_svg(&edge_payload);
        assert!(edge_svg.contains("DualSense Edge Low Battery"));
        assert!(edge_svg.contains("Connect USB to charge"));
        assert!(edge_svg.contains("15%"));
        assert!(edge_svg.contains(&format!("#{:06X}", dark_theme.negative)));

        let light_theme = Theme::light();
        let std_payload = ToastPayload {
            product_id: crate::protocol::DUALSENSE_PID,
            appearance: ControllerAppearance::AutoWhite,
            kind: ToastKind::LowBattery,
            transport: Transport::Bluetooth,
            battery_percent: Some(10),
            battery_status: BatteryStatus::Discharging,
            led_rgb: [239, 68, 68],
            play_sound: false,
            sound_volume_percent: 100,
            scale_percent: 100,
            palette: ToastPalette::from_theme(&light_theme),
        };
        let ds4 = ToastPayload {
            product_id: crate::protocol::constants::DS4_V2_PID,
            ..std_payload.clone()
        };
        assert!(build_banner_svg(&ds4).contains("DualShock 4 Low Battery"));
        assert!(render_toast_pixmap(&ds4, 1.0).is_some());
        let std_svg = build_banner_svg(&std_payload);
        assert!(std_svg.contains("DualSense Low Battery"));
        assert!(std_svg.contains("Connect USB to charge"));
        assert!(std_svg.contains("10%"));
        assert!(std_svg.contains(&format!("#{:06X}", light_theme.negative)));
        assert!(std_svg.contains("#FFFFFF"));
        let light_pm = render_toast_pixmap(&std_payload, 1.0).expect("light toast renders");
        assert_eq!(light_pm.width(), CANVAS_W as u32);
    }

    #[test]
    fn animation_slides_in_left_holds_and_slides_out_right() {
        let (a0, x0) = animation_frame(0.0, 56.0);
        assert_eq!(a0, 0);
        assert_eq!(x0, 56);

        let (a_hold, x_hold) = animation_frame(ENTER_MS + 500.0, 56.0);
        assert_eq!(a_hold, 255);
        assert_eq!(x_hold, 0);

        let (a_end, x_end) = animation_frame(TOTAL_MS, 56.0);
        assert_eq!(a_end, 0);
        assert_eq!(x_end, 56);
    }

    #[test]
    fn scale_wav_pcm16_scales_notify_samples() {
        let full = scale_wav_pcm16(NOTIFY_WAV_BYTES, 100);
        assert_eq!(full, NOTIFY_WAV_BYTES);

        let half = scale_wav_pcm16(NOTIFY_WAV_BYTES, 50);
        assert_eq!(half.len(), NOTIFY_WAV_BYTES.len());
        // Header and LIST chunk before `data` (offset 78) must be untouched.
        assert_eq!(&half[..78], &NOTIFY_WAV_BYTES[..78]);

        let max_orig = NOTIFY_WAV_BYTES[78..]
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]).unsigned_abs())
            .max()
            .unwrap_or(0);
        let max_half = half[78..]
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]).unsigned_abs())
            .max()
            .unwrap_or(0);
        assert!(max_orig > 1000, "notify.wav should contain non-silent audio");
        let expected_half = ((max_orig as f32) * volume_percent_to_gain(50)).round() as i32;
        assert!(
            (max_half as i32 - expected_half).abs() <= 2,
            "50% peak {max_half} should match perceptual gain peak {expected_half}"
        );

        let muted = scale_wav_pcm16(NOTIFY_WAV_BYTES, 0);
        assert!(
            muted[78..].iter().all(|&b| b == 0),
            "0% volume should zero out all PCM samples"
        );
    }
}
