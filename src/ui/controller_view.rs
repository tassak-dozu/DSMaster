//! The flat controller stage shown above most pages: the 3D model face-on (see
//! `gyro_view::paint_flat_model`) between the L2/R2 travel gauges, on a 430×228 logical canvas.

use std::time::Duration;

use gpui::{
    Animation, AnimationExt, App, Background, Div, IntoElement, PathBuilder, Pixels, Point,
    RenderOnce, Window, canvas, div, ease_out_quint, point, prelude::*, px,
};

use super::gyro_view::paint_flat_model;
use super::spectrum::MotionPrefs;
use super::spectrum::motion::{EMPHASIS_MS, lerp};
use super::theme::{Theme, color};
use crate::engine::TelemetrySnapshot;

pub(super) const DS4_FRONT: &[u8] = include_bytes!("../../assets/dualshock4.png");

const LOGICAL_W: f32 = 430.0;
const LOGICAL_H: f32 = 228.0;
/// Opacity of the model while no controller is connected (matches the Motion stage).
const PLACEHOLDER_OPACITY: f32 = 0.82;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HighlightZone {
    None,
    Sticks,
    Triggers,
    Lighting,
    Buttons,
}

#[derive(Debug, Clone, Copy)]
pub struct ControllerPreviewState {
    pub snap: TelemetrySnapshot,
    pub override_lightbar: bool,
    pub lightbar_rgb: [u8; 3],
    pub show_raw_sticks: bool,
    pub highlight: HighlightZone,
    pub connected: bool,
}

#[derive(Debug, Clone, Copy)]
struct CanvasXform {
    ox: f32,
    oy: f32,
    s: f32,
}

impl CanvasXform {
    #[inline]
    fn from_bounds(bounds: gpui::Bounds<Pixels>, logical_w: f32, logical_h: f32) -> Self {
        let bw = f32::from(bounds.size.width).max(1.0);
        let bh = f32::from(bounds.size.height).max(1.0);
        let s = (bw / logical_w).min(bh / logical_h);
        let ox = f32::from(bounds.origin.x) + (bw - logical_w * s) * 0.5;
        let oy = f32::from(bounds.origin.y) + (bh - logical_h * s) * 0.5;
        Self { ox, oy, s }
    }

    /// Stage coordinates (`0..430`, `0..228`).
    #[inline]
    fn pt(&self, x: f32, y: f32) -> Point<Pixels> {
        point(px(self.ox + x * self.s), px(self.oy + y * self.s))
    }

    #[inline]
    fn len(&self, v: f32) -> Pixels {
        px((v * self.s).max(0.75))
    }
}

pub fn resolve_lightbar_preview(state: &ControllerPreviewState) -> Option<([u8; 3], bool)> {
    if !state.override_lightbar && state.snap.active_lightbar_rgb.is_none() {
        return Some(([0, 112, 255], true));
    }
    let rgb = state.snap.active_lightbar_rgb.unwrap_or(state.lightbar_rgb);
    if rgb == [0, 0, 0] {
        None
    } else {
        Some((rgb, false))
    }
}

fn add_rounded_rect_abs(
    b: &mut PathBuilder,
    xf: &CanvasXform,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
) {
    let r = r.min(w * 0.5).min(h * 0.5);
    b.move_to(xf.pt(x + r, y));
    b.line_to(xf.pt(x + w - r, y));
    b.curve_to(xf.pt(x + w, y + r), xf.pt(x + w, y));
    b.line_to(xf.pt(x + w, y + h - r));
    b.curve_to(xf.pt(x + w - r, y + h), xf.pt(x + w, y + h));
    b.line_to(xf.pt(x + r, y + h));
    b.curve_to(xf.pt(x, y + h - r), xf.pt(x, y + h));
    b.line_to(xf.pt(x, y + r));
    b.curve_to(xf.pt(x + r, y), xf.pt(x, y));
    b.close();
}

fn paint_fill(
    window: &mut Window,
    fill_color: impl Into<Background>,
    draw: impl FnOnce(&mut PathBuilder),
) {
    let mut b = PathBuilder::fill();
    draw(&mut b);
    if let Ok(path) = b.build() {
        window.paint_path(path, fill_color);
    }
}

fn paint_stroke(
    window: &mut Window,
    width: Pixels,
    stroke_color: impl Into<Background>,
    draw: impl FnOnce(&mut PathBuilder),
) {
    let mut b = PathBuilder::stroke(width);
    draw(&mut b);
    if let Ok(path) = b.build() {
        window.paint_path(path, stroke_color);
    }
}

/// Flanking vertical L2/R2 analog travel gauges.
fn paint_side_gauge(
    window: &mut Window,
    xf: &CanvasXform,
    is_right: bool,
    trigger_val: u8,
    highlighted: bool,
    theme: Theme,
) {
    let x = if is_right { 398.0 } else { 20.0 };
    let y = 34.0;
    let w = 12.0;
    let h = 148.0;

    paint_fill(window, color(theme.gray_100), |b| {
        add_rounded_rect_abs(b, xf, x, y, w, h, 5.0);
    });
    paint_stroke(
        window,
        xf.len(if highlighted { 1.4 } else { 1.0 }),
        color(if highlighted {
            theme.accent_default
        } else {
            theme.border_field
        }),
        |b| add_rounded_rect_abs(b, xf, x, y, w, h, 5.0),
    );

    let tick_x1 = if is_right { x - 5.0 } else { x + w + 2.0 };
    let tick_x2 = tick_x1 + 3.0;
    paint_stroke(window, xf.len(0.9), color(theme.border_field), |b| {
        for i in 0..=4 {
            let ty = y + 6.0 + (h - 12.0) * (i as f32 / 4.0);
            b.move_to(xf.pt(tick_x1, ty));
            b.line_to(xf.pt(tick_x2, ty));
        }
    });

    let ratio = (trigger_val as f32 / 255.0).clamp(0.0, 1.0);
    if ratio > 0.01 {
        let fh = (h - 4.0) * ratio;
        let fy = y + h - 2.0 - fh;
        paint_fill(window, color(theme.accent_default), |b| {
            add_rounded_rect_abs(b, xf, x + 2.0, fy, w - 4.0, fh.max(3.0), 3.0);
        });
    }
}

struct HeroConnectState {
    last_connected: bool,
    anim_gen: u64,
}

#[derive(IntoElement)]
struct FlatModelLayer {
    state: ControllerPreviewState,
    theme: Theme,
}

impl RenderOnce for FlatModelLayer {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let reduced = MotionPrefs::reduced(cx);
        let connected = self.state.connected;
        let conn_state = window.use_keyed_state("sp-hero-conn", cx, |_, _| HeroConnectState {
            last_connected: connected,
            anim_gen: 0,
        });
        let anim_gen = conn_state.update(cx, |s, _| {
            if s.last_connected != connected {
                s.last_connected = connected;
                s.anim_gen = s.anim_gen.wrapping_add(1).max(1);
            }
            s.anim_gen
        });

        let state = self.state;
        let theme = self.theme;
        let layer = div().absolute().inset_0().child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    let xf = CanvasXform::from_bounds(bounds, LOGICAL_W, LOGICAL_H);
                    let drawing = gpui::Bounds::new(
                        xf.pt(0.0, 0.0),
                        gpui::size(px(LOGICAL_W * xf.s), px(LOGICAL_H * xf.s)),
                    );
                    paint_flat_model(drawing, &state, theme, window);
                },
            )
            .size_full(),
        );

        if anim_gen > 0 && !reduced {
            let (from_op, to_op) = if connected {
                (PLACEHOLDER_OPACITY, 1.0)
            } else {
                (1.0, PLACEHOLDER_OPACITY)
            };
            layer
                .with_animation(
                    ("sp-hero-conn-fade", anim_gen),
                    Animation::new(Duration::from_millis(EMPHASIS_MS)).with_easing(ease_out_quint()),
                    move |el, t| el.opacity(lerp(from_op, to_op, t)),
                )
                .into_any_element()
        } else if !connected {
            layer.opacity(PLACEHOLDER_OPACITY).into_any_element()
        } else {
            layer.into_any_element()
        }
    }
}

pub fn virtual_dualsense(state: ControllerPreviewState, height_px: f32, theme: Theme) -> Div {
    let hl_trig = state.highlight == HighlightZone::Triggers;
    let shadow_color = if theme.is_dark {
        gpui::rgba(0x00000038)
    } else {
        gpui::rgba(0x0f172a18)
    };
    let shadow_core = if theme.is_dark {
        gpui::rgba(0x00000028)
    } else {
        gpui::rgba(0x0f172a12)
    };
    div()
        .relative()
        .w_full()
        .h(px(height_px))
        .child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom(px(height_px * 0.08))
                .flex()
                .justify_center()
                .child(
                    div()
                        .w(px(height_px * 0.86))
                        .h(px(height_px * 0.075))
                        .rounded_full()
                        .bg(shadow_color)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .w(px(height_px * 0.54))
                                .h(px(height_px * 0.038))
                                .rounded_full()
                                .bg(shadow_core),
                        ),
                ),
        )
        .child(FlatModelLayer { state, theme })
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    let xf = CanvasXform::from_bounds(bounds, LOGICAL_W, LOGICAL_H);
                    paint_side_gauge(window, &xf, false, state.snap.l2_analog, hl_trig, theme);
                    paint_side_gauge(window, &xf, true, state.snap.r2_analog, hl_trig, theme);
                },
            )
            .absolute()
            .inset_0(),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lightbar_preview_respects_untouched_off_and_ds4_override() {
        let mut st = ControllerPreviewState {
            snap: TelemetrySnapshot::default(),
            override_lightbar: false,
            lightbar_rgb: [235, 56, 56],
            show_raw_sticks: false,
            highlight: HighlightZone::None,
            connected: true,
        };
        assert_eq!(resolve_lightbar_preview(&st), Some(([0, 112, 255], true)));

        st.override_lightbar = true;
        assert_eq!(resolve_lightbar_preview(&st), Some(([235, 56, 56], false)));

        st.snap.active_lightbar_rgb = Some([32, 200, 96]);
        assert_eq!(resolve_lightbar_preview(&st), Some(([32, 200, 96], false)));

        st.snap.active_lightbar_rgb = None;
        st.lightbar_rgb = [0, 0, 0];
        assert_eq!(resolve_lightbar_preview(&st), None);
    }
}
