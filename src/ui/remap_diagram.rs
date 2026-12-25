//! Interactive orthographic DualSense Remap Diagram built on `dualsense_paths` vector geometry.
//!
//! Renders the controller silhouette in the center of a 3-column layout with pixel-aligned elbow
//! leader lines connecting physical DualSense button anchors to clickable, keyboard-focusable
//! Spectrum callout pills on the left, right, and bottom rails. Clicking either a callout pill or
//! the button directly on the DualSense canvas selects it in the Binding Inspector.

use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, App, Background, Bounds, Div, ElementId, FontWeight, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, PathBuilder, Pixels, Point, RenderOnce,
    SharedString, Window, canvas, div, ease_out_quint, point, prelude::*, px,
};

use crate::engine::TelemetrySnapshot;
use crate::engine::profile::{ActionMap, ButtonAction, ButtonMap, RemappableButton};
use crate::protocol::{DPad, DualSenseButtons};
use crate::ui::dualsense_paths::{self, Seg};
use crate::ui::platform_text;
use crate::ui::spectrum::MotionPrefs;
use crate::ui::spectrum::focus::{FocusGate, apply_focus_ring, is_activate_key, resolve_focus_handle};
use crate::ui::spectrum::motion::lerp_color;
use crate::ui::theme::{FONT_MONO, Theme, color, color_alpha, metrics};

const DS_X_MIN: f32 = 0.0;
const DS_Y_MIN: f32 = 94.0;
const DS_W: f32 = 912.0;
const DS_H: f32 = 640.0;

const PILL_H: f32 = 30.0;
const PILL_GAP: f32 = 6.0;
const RAIL_COUNT: usize = 8;
/// Total height of both 8-item side rails and the center vector canvas.
const CANVAS_H: f32 = RAIL_COUNT as f32 * PILL_H + (RAIL_COUNT - 1) as f32 * PILL_GAP;

pub type RemapSelectHandler = Rc<dyn Fn(RemappableButton, &mut Window, &mut App)>;

/// Left-rail callouts ordered top-to-bottom to avoid crossing leader lines.
pub const LEFT_RAIL_BUTTONS: [RemappableButton; RAIL_COUNT] = [
    RemappableButton::L2,
    RemappableButton::L1,
    RemappableButton::Create,
    RemappableButton::DpadUp,
    RemappableButton::DpadLeft,
    RemappableButton::DpadRight,
    RemappableButton::DpadDown,
    RemappableButton::L3,
];

/// Right-rail callouts ordered top-to-bottom to avoid crossing leader lines.
pub const RIGHT_RAIL_BUTTONS: [RemappableButton; RAIL_COUNT] = [
    RemappableButton::R2,
    RemappableButton::R1,
    RemappableButton::Options,
    RemappableButton::Triangle,
    RemappableButton::Circle,
    RemappableButton::Square,
    RemappableButton::Cross,
    RemappableButton::R3,
];

/// Core bottom callouts (always shown).
pub const BOTTOM_CORE_BUTTONS: [RemappableButton; 2] =
    [RemappableButton::Touchpad, RemappableButton::MicMute];

/// DualSense Edge bottom callouts (shown when an Edge controller is active or any Edge button is customized).
pub const BOTTOM_EDGE_BUTTONS: [RemappableButton; 4] = [
    RemappableButton::EdgeFn1,
    RemappableButton::EdgePaddleL,
    RemappableButton::EdgePaddleR,
    RemappableButton::EdgeFn2,
];

/// Anchor coordinates `(x, y)` in `dualsense_paths` coordinate space (`x: 0..912, y: 94..734`).
pub fn diagram_anchor(btn: RemappableButton) -> Option<(f32, f32)> {
    Some(match btn {
        RemappableButton::L2 => (159.0, 125.0),
        RemappableButton::R2 => (751.0, 125.0),
        RemappableButton::L1 => (166.0, 152.0),
        RemappableButton::R1 => (744.0, 152.0),
        RemappableButton::Create => (227.5, 207.0),
        RemappableButton::Options => (682.5, 206.5),
        RemappableButton::Touchpad => (453.5, 237.0),
        RemappableButton::DpadUp => (158.7, 255.0),
        RemappableButton::DpadDown => (158.7, 336.0),
        RemappableButton::DpadLeft => (118.0, 295.5),
        RemappableButton::DpadRight => (199.0, 295.5),
        RemappableButton::Triangle => (753.3, 241.5),
        RemappableButton::Cross => (753.3, 349.5),
        RemappableButton::Square => (699.3, 295.5),
        RemappableButton::Circle => (807.3, 295.5),
        RemappableButton::L3 => (307.0, 415.0),
        RemappableButton::R3 => (605.0, 415.0),
        RemappableButton::MicMute => (454.8, 473.2),
        RemappableButton::EdgeFn1 => (307.0, 492.0),
        RemappableButton::EdgeFn2 => (605.0, 492.0),
        RemappableButton::EdgePaddleL => (210.0, 560.0),
        RemappableButton::EdgePaddleR => (702.0, 560.0),
        RemappableButton::None => return None,
    })
}

/// Match the DS4 front render (740 × 475 pixels) to the diagram's 912-unit width.
/// The trigger callouts sit above the shoulder buttons so both remain clickable.
fn physical_anchor(btn: RemappableButton, ds4: bool) -> Option<(f32, f32)> {
    if !ds4 {
        return diagram_anchor(btn);
    }
    use RemappableButton::*;
    let (x, y) = match btn {
        L2 => (135., -22.),
        R2 => (605., -22.),
        L1 => (135., 12.),
        R1 => (605., 12.),
        Create => (209., 64.),
        Options => (531., 64.),
        Touchpad => (370., 103.),
        DpadUp => (120., 104.),
        DpadLeft => (81., 143.),
        DpadDown => (120., 181.),
        DpadRight => (159., 143.),
        Triangle => (620., 85.),
        Circle => (678., 143.),
        Cross => (620., 201.),
        Square => (563., 143.),
        L3 => (242., 253.),
        R3 => (498., 253.),
        _ => return Option::None,
    };
    Some((x * DS_W / 740., 142. + y * DS_W / 740.))
}

/// Live physical button press state from `TelemetrySnapshot`.
pub fn is_button_pressed(btn: RemappableButton, snap: &TelemetrySnapshot) -> bool {
    if !snap.active {
        return false;
    }
    let b = snap.buttons;
    match btn {
        RemappableButton::Cross => b.contains(DualSenseButtons::CROSS),
        RemappableButton::Circle => b.contains(DualSenseButtons::CIRCLE),
        RemappableButton::Square => b.contains(DualSenseButtons::SQUARE),
        RemappableButton::Triangle => b.contains(DualSenseButtons::TRIANGLE),
        RemappableButton::L1 => b.contains(DualSenseButtons::L1),
        RemappableButton::R1 => b.contains(DualSenseButtons::R1),
        RemappableButton::L2 => b.contains(DualSenseButtons::L2_DIGITAL) || snap.l2_analog > 24,
        RemappableButton::R2 => b.contains(DualSenseButtons::R2_DIGITAL) || snap.r2_analog > 24,
        RemappableButton::L3 => b.contains(DualSenseButtons::L3),
        RemappableButton::R3 => b.contains(DualSenseButtons::R3),
        RemappableButton::Options => b.contains(DualSenseButtons::OPTIONS),
        RemappableButton::Create => b.contains(DualSenseButtons::CREATE),
        RemappableButton::Touchpad => b.contains(DualSenseButtons::TOUCHPAD),
        RemappableButton::MicMute => b.contains(DualSenseButtons::MIC_MUTE),
        RemappableButton::DpadUp => {
            matches!(snap.dpad, DPad::North | DPad::NorthEast | DPad::NorthWest)
        }
        RemappableButton::DpadDown => {
            matches!(snap.dpad, DPad::South | DPad::SouthEast | DPad::SouthWest)
        }
        RemappableButton::DpadLeft => {
            matches!(snap.dpad, DPad::West | DPad::NorthWest | DPad::SouthWest)
        }
        RemappableButton::DpadRight => {
            matches!(snap.dpad, DPad::East | DPad::NorthEast | DPad::SouthEast)
        }
        RemappableButton::EdgeFn1 => b.contains(DualSenseButtons::EDGE_FN1),
        RemappableButton::EdgeFn2 => b.contains(DualSenseButtons::EDGE_FN2),
        RemappableButton::EdgePaddleL => b.contains(DualSenseButtons::EDGE_PADDLE_L),
        RemappableButton::EdgePaddleR => b.contains(DualSenseButtons::EDGE_PADDLE_R),
        RemappableButton::None => false,
    }
}

#[derive(Clone, Copy)]
struct DiagramXform {
    ox: f32,
    oy: f32,
    s: f32,
    bounds: Bounds<Pixels>,
}

impl DiagramXform {
    fn from_bounds(bounds: Bounds<Pixels>) -> Self {
        let bw = f32::from(bounds.size.width).max(1.0);
        let bh = f32::from(bounds.size.height).max(1.0);
        // Reserve horizontal margin inside the canvas for crisp elbow leader lines.
        let pad_x = (bw * 0.12).clamp(24.0, 56.0);
        let pad_y = 14.0;
        let avail_w = (bw - pad_x * 2.0).max(40.0);
        let avail_h = (bh - pad_y * 2.0).max(40.0);
        let s = (avail_w / DS_W).min(avail_h / DS_H);
        let ox = f32::from(bounds.origin.x) + (bw - DS_W * s) * 0.5;
        let oy = f32::from(bounds.origin.y) + (bh - DS_H * s) * 0.5;
        Self { ox, oy, s, bounds }
    }

    #[inline]
    fn pt(&self, x: f32, y: f32) -> Point<Pixels> {
        point(
            px(self.ox + (x - DS_X_MIN) * self.s),
            px(self.oy + (y - DS_Y_MIN) * self.s),
        )
    }

    #[inline]
    fn pt_f32(&self, x: f32, y: f32) -> (f32, f32) {
        (
            self.ox + (x - DS_X_MIN) * self.s,
            self.oy + (y - DS_Y_MIN) * self.s,
        )
    }

    #[inline]
    fn len(&self, v: f32) -> Pixels {
        px((v * self.s).max(0.75))
    }

    /// Converts a window pixel coordinate back to DualSense space `(0..912, 94..734)`.
    fn to_ds(self, p: Point<Pixels>) -> (f32, f32) {
        let x = (f32::from(p.x) - self.ox) / self.s + DS_X_MIN;
        let y = (f32::from(p.y) - self.oy) / self.s + DS_Y_MIN;
        (x, y)
    }
}

fn add_segs(b: &mut PathBuilder, xf: &DiagramXform, segs: &[Seg]) {
    for &seg in segs {
        match seg {
            Seg::M(x, y) => b.move_to(xf.pt(x, y)),
            Seg::L(x, y) => b.line_to(xf.pt(x, y)),
            Seg::C(c1x, c1y, c2x, c2y, ex, ey) => {
                b.cubic_bezier_to(xf.pt(ex, ey), xf.pt(c1x, c1y), xf.pt(c2x, c2y));
            }
            Seg::Z => b.close(),
        }
    }
}

fn add_circle(b: &mut PathBuilder, xf: &DiagramXform, cx: f32, cy: f32, r: f32) {
    let k = r * 0.552_284_8;
    b.move_to(xf.pt(cx, cy - r));
    b.cubic_bezier_to(xf.pt(cx + r, cy), xf.pt(cx + k, cy - r), xf.pt(cx + r, cy - k));
    b.cubic_bezier_to(xf.pt(cx, cy + r), xf.pt(cx + r, cy + k), xf.pt(cx + k, cy + r));
    b.cubic_bezier_to(xf.pt(cx - r, cy), xf.pt(cx - k, cy + r), xf.pt(cx - r, cy + k));
    b.cubic_bezier_to(xf.pt(cx, cy - r), xf.pt(cx - r, cy - k), xf.pt(cx - k, cy - r));
    b.close();
}

fn paint_fill(
    window: &mut Window,
    fill: impl Into<Background>,
    draw: impl FnOnce(&mut PathBuilder),
) {
    let mut b = PathBuilder::fill();
    draw(&mut b);
    if let Ok(path) = b.build() {
        window.paint_path(path, fill);
    }
}

fn paint_stroke(
    window: &mut Window,
    width: Pixels,
    stroke: impl Into<Background>,
    draw: impl FnOnce(&mut PathBuilder),
) {
    let mut b = PathBuilder::stroke(width);
    draw(&mut b);
    if let Ok(path) = b.build() {
        window.paint_path(path, stroke);
    }
}

#[derive(Clone, Copy, Default)]
struct ButtonVisualState {
    selected: bool,
    custom: bool,
    pressed: bool,
    disabled_out: bool,
    sys_mic: bool,
}

impl ButtonVisualState {
    fn of(
        btn: RemappableButton,
        selected: Option<RemappableButton>,
        button_map: &ButtonMap,
        action_map: &ActionMap,
        mic_controls_sys: bool,
        snap: &TelemetrySnapshot,
    ) -> Self {
        let sys_mic = btn == RemappableButton::MicMute && mic_controls_sys;
        let dst = button_map.get(btn);
        let act = action_map.get(btn);
        let has_act = !act.is_none();
        Self {
            selected: selected == Some(btn),
            custom: sys_mic || dst != btn || has_act,
            pressed: is_button_pressed(btn, snap),
            disabled_out: !sys_mic && !has_act && dst == RemappableButton::None,
            sys_mic,
        }
    }

    fn fill_and_stroke(self, theme: &Theme) -> (Background, Background, f32) {
        if self.selected {
            (
                color_alpha(theme.accent_default, 0xCC).into(),
                color(theme.accent_hover).into(),
                2.2,
            )
        } else if self.pressed {
            (
                color_alpha(theme.positive, 0xB8).into(),
                color(theme.positive).into(),
                2.0,
            )
        } else if self.disabled_out {
            (
                color_alpha(theme.negative, 0x40).into(),
                color(theme.negative).into(),
                1.5,
            )
        } else if self.custom {
            (
                color_alpha(theme.accent_default, 0x3D).into(),
                color(theme.accent_default).into(),
                1.6,
            )
        } else {
            (
                color(theme.gray_200).into(),
                color(theme.border_field).into(),
                1.1,
            )
        }
    }

    fn leader_color(self, theme: &Theme, any_selected: bool) -> (Background, f32) {
        if self.selected {
            (color(theme.accent_default).into(), 2.0)
        } else if self.pressed {
            (color(theme.positive).into(), 1.8)
        } else if any_selected {
            if self.disabled_out {
                (color_alpha(theme.negative, 0x66).into(), 1.0)
            } else if self.custom {
                (color_alpha(theme.accent_default, 0x6B).into(), 1.1)
            } else {
                (color_alpha(theme.border_field, 0x48).into(), 0.9)
            }
        } else if self.disabled_out {
            (color_alpha(theme.negative, 0xB0).into(), 1.2)
        } else if self.custom {
            (color_alpha(theme.accent_default, 0xB0).into(), 1.25)
        } else {
            (color_alpha(theme.border_field, 0x99).into(), 1.0)
        }
    }
}

/// Snapshot of state needed to render the interactive DualSense remap diagram.
pub struct RemapDiagramProps<'a> {
    pub selected: Option<RemappableButton>,
    pub button_map: &'a ButtonMap,
    pub action_map: &'a ActionMap,
    pub mic_controls_sys: bool,
    pub snap: TelemetrySnapshot,
    pub show_edge: bool,
    pub on_select: RemapSelectHandler,
}

fn binding_badge(
    btn: RemappableButton,
    button_map: &ButtonMap,
    action_map: &ActionMap,
    mic_controls_sys: bool,
) -> String {
    if btn == RemappableButton::MicMute && mic_controls_sys {
        return platform_text::sys_mic_badge();
    }
    let act = action_map.get(btn);
    if !act.is_none() {
        return match act {
            ButtonAction::Key { .. } | ButtonAction::Media(_) | ButtonAction::Macro { .. } => {
                act.format_label()
            }
            ButtonAction::None => btn.display_label(),
        };
    }
    let dst = button_map.get(btn);
    if dst != btn {
        format!("→ {}", dst.display_label())
    } else {
        crate::i18n::t_str("state-default")
    }
}

struct CalloutSelState {
    last_selected: bool,
    anim_gen: u64,
}

#[derive(IntoElement)]
struct DiagramCalloutPill {
    btn: RemappableButton,
    st: ButtonVisualState,
    badge: String,
    align_right: bool,
    ds4: bool,
    on_select: RemapSelectHandler,
}

impl RenderOnce for DiagramCalloutPill {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = Theme::of(cx);
        let reduced = MotionPrefs::reduced(cx);
        let btn = self.btn;
        let st = self.st;
        let id = ElementId::Name(SharedString::from(format!("rd-pill-{}", btn.label())));
        let focus = resolve_focus_handle(&id, None, window, cx);

        let sel_key = ElementId::NamedChild(Box::new(id.clone()), "rd-sel".into());
        let sel_state = window.use_keyed_state(sel_key, cx, |_, _| CalloutSelState {
            last_selected: st.selected,
            anim_gen: 0,
        });
        let sel_gen = sel_state.update(cx, |s, _| {
            if s.last_selected != st.selected {
                s.last_selected = st.selected;
                s.anim_gen = s.anim_gen.wrapping_add(1).max(1);
            }
            s.anim_gen
        });

        let bg = if st.selected {
            color_alpha(theme.accent_default, if theme.is_dark { 0x2E } else { 0x1E })
        } else if st.pressed {
            color_alpha(theme.positive, if theme.is_dark { 0x2B } else { 0x1E })
        } else if st.custom {
            color(theme.gray_200)
        } else {
            color(theme.bg_control)
        };
        let border = if st.selected {
            color(theme.accent_default)
        } else if st.pressed {
            color(theme.positive)
        } else if st.disabled_out {
            color(theme.negative)
        } else if st.custom {
            color_alpha(theme.accent_default, 0x99)
        } else {
            color(theme.border_divider)
        };
        let badge_col = if st.sys_mic {
            theme.positive
        } else if st.disabled_out {
            theme.negative
        } else if st.custom || st.selected {
            theme.accent_default
        } else {
            theme.text_muted
        };

        let dot = div()
            .size(px(6.0))
            .rounded_full()
            .flex_shrink_0()
            .bg(color(if st.selected {
                theme.accent_default
            } else if st.pressed {
                theme.positive
            } else if st.disabled_out {
                theme.negative
            } else if st.custom {
                theme.accent_default
            } else {
                theme.gray_400
            }));

        let label_el = div()
            .text_xs()
            .font_weight(if st.selected || st.custom {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .text_color(color(theme.text_primary))
            .whitespace_nowrap()
            .child(if self.ds4 && btn == RemappableButton::Create {
                "Share".to_owned()
            } else {
                btn.display_label()
            });

        let badge_el = div()
            .text_size(px(11.0))
            .font_family(FONT_MONO)
            .text_color(color(badge_col))
            .whitespace_nowrap()
            .overflow_hidden()
            .max_w(px(96.0))
            .child(self.badge);

        let on_click = Rc::clone(&self.on_select);
        let on_key = self.on_select;
        let focus_click = focus.clone();
        let border_hover = theme.border_field;
        let bg_hover = theme.gray_200;

        let pill_id = id.clone();
        let mut pill = div()
            .id(id)
            .h(px(PILL_H))
            .w_full()
            .px(px(10.0))
            .rounded(metrics::RADIUS_SM)
            .bg(bg)
            .border_1()
            .border_color(border)
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .cursor_pointer()
            .hover(move |s| {
                if st.selected {
                    s
                } else {
                    s.bg(color(bg_hover)).border_color(color(border_hover))
                }
            })
            .on_click(move |_, window, cx| {
                window.focus(&focus_click);
                on_click(btn, window, cx);
            })
            .on_key_down(move |ev: &KeyDownEvent, window, cx| {
                if !FocusGate::is_capturing(cx) && is_activate_key(ev) {
                    cx.stop_propagation();
                    on_key(btn, window, cx);
                }
            });

        pill = apply_focus_ring(pill, &focus, false, theme, px(1.0));

        let pill = if self.align_right {
            // Right rail: [dot + label] on left, [badge] on right
            pill.child(div().flex().items_center().gap(px(6.0)).child(dot).child(label_el))
                .child(badge_el)
        } else {
            // Left rail: [label] on left, [badge + dot] on right (dot faces the leader line)
            pill.child(label_el)
                .child(div().flex().items_center().gap(px(6.0)).child(badge_el).child(dot))
        };

        if sel_gen > 0 && !reduced && !st.pressed {
            let base_bg = if st.custom {
                theme.gray_200
            } else {
                theme.bg_control
            };
            let sel_bg = lerp_color(
                base_bg,
                theme.accent_default,
                if theme.is_dark { 0.18 } else { 0.12 },
            );
            let base_bd = if st.disabled_out {
                theme.negative
            } else if st.custom {
                lerp_color(theme.border_divider, theme.accent_default, 0.6)
            } else {
                theme.border_divider
            };
            let sel_bd = theme.accent_default;
            let selected = st.selected;
            let anim_id = ElementId::NamedChild(
                Box::new(pill_id),
                format!("rd-sel-anim-{sel_gen}").into(),
            );
            pill.with_animation(
                anim_id,
                Animation::new(Duration::from_millis(120)).with_easing(ease_out_quint()),
                move |el, t| {
                    let p = if selected { t } else { 1.0 - t };
                    el.bg(color(lerp_color(base_bg, sel_bg, p)))
                        .border_color(color(lerp_color(base_bd, sel_bd, p)))
                },
            )
            .into_any_element()
        } else {
            pill.into_any_element()
        }
    }
}

/// Renders the interactive DualSense button remap diagram with callout rails and live press highlights.
pub fn render_remap_diagram(props: RemapDiagramProps<'_>, theme: &Theme) -> Div {
    let RemapDiagramProps {
        selected,
        button_map,
        action_map,
        mic_controls_sys,
        snap,
        show_edge,
        on_select,
    } = props;
    let ds4 = snap.is_ds4();

    let mut states = [ButtonVisualState::default(); RemappableButton::ALL.len()];
    for btn in RemappableButton::SOURCES {
        states[btn as usize] =
            ButtonVisualState::of(btn, selected, button_map, action_map, mic_controls_sys, &snap);
    }
    let pill = |btn: RemappableButton, align_right| DiagramCalloutPill {
        btn,
        st: states[btn as usize],
        badge: binding_badge(btn, button_map, action_map, mic_controls_sys),
        ds4,
        align_right,
        on_select: Rc::clone(&on_select),
    };
    let rail = |buttons: &[RemappableButton], right| {
        div()
            .w(px(192.0))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(PILL_GAP))
            .children(buttons.iter().map(|&btn| pill(btn, right)))
    };

    // Center DualSense orthographic vector canvas + direct hit-testing
    let canvas_bounds = Rc::new(std::cell::RefCell::new(Bounds::default()));
    let bounds_for_paint = Rc::clone(&canvas_bounds);
    let bounds_for_click = Rc::clone(&canvas_bounds);
    let theme_copy = *theme;
    let on_canvas_select = Rc::clone(&on_select);

    let center_canvas = div()
        .id("rd-dualsense-canvas")
        .flex_1()
        .min_w(px(280.0))
        .h(px(CANVAS_H))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, window, cx| {
            let bounds = *bounds_for_click.borrow();
            if f32::from(bounds.size.width) <= 1.0 {
                return;
            }
            let xf = DiagramXform::from_bounds(bounds);
            let (dx, dy) = xf.to_ds(ev.position);
            let mut best: Option<(RemappableButton, f32)> = None;
            for &btn in &RemappableButton::SOURCES {
                if btn.is_edge_only() && !show_edge {
                    continue;
                }
                if let Some((ax, ay)) = physical_anchor(btn, ds4) {
                    let dist = ((dx - ax).powi(2) + (dy - ay).powi(2)).sqrt();
                    let hit_r = match btn {
                        RemappableButton::Touchpad => 86.0,
                        RemappableButton::L3 | RemappableButton::R3 => 56.0,
                        _ => 42.0,
                    };
                    if dist <= hit_r && best.is_none_or(|(_, bd)| dist < bd) {
                        best = Some((btn, dist));
                    }
                }
            }
            if let Some((btn, _)) = best {
                on_canvas_select(btn, window, cx);
            }
        })
        .child(
            canvas(
                move |bounds, _, _| {
                    *bounds_for_paint.borrow_mut() = bounds;
                    bounds
                },
                move |bounds, _, window, _| {
                    paint_remap_diagram(window, bounds, &states, show_edge, ds4, &theme_copy);
                },
            )
            .size_full(),
        );

    // Bottom rail: Touchpad + Mic Mute (+ optional DualSense Edge Fn/Paddle row)
    let mut bottom_core = div().flex().items_center().justify_center().gap_3();
    for btn in BOTTOM_CORE_BUTTONS {
        if ds4 && btn == RemappableButton::MicMute {
            continue;
        }
        bottom_core = bottom_core.child(div().w(px(210.0)).child(pill(btn, true)));
    }

    let mut root = div()
        .w_full()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap(px(4.0))
                .child(rail(&LEFT_RAIL_BUTTONS, false))
                .child(center_canvas)
                .child(rail(&RIGHT_RAIL_BUTTONS, true)),
        )
        .child(bottom_core);

    if show_edge {
        let mut edge_row = div()
            .pt_2()
            .border_t_1()
            .border_color(color(theme.border_divider))
            .flex()
            .flex_wrap()
            .items_center()
            .justify_center()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color(theme.text_muted))
                    .pr_1()
                    .child("DualSense Edge"),
            );
        for btn in BOTTOM_EDGE_BUTTONS {
            edge_row = edge_row.child(div().w(px(178.0)).child(pill(btn, true)));
        }
        root = root.child(edge_row);
    }

    root
}

fn paint_remap_diagram(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    states: &[ButtonVisualState],
    show_edge: bool,
    ds4: bool,
    theme: &Theme,
) {
    let xf = DiagramXform::from_bounds(bounds);
    let state_of = |btn: RemappableButton| states[btn as usize];

    // 1. Triggers & Bumpers (behind main shell)
    for (btn, segs) in [
        (RemappableButton::L2, dualsense_paths::TRIGGER_L2),
        (RemappableButton::R2, dualsense_paths::TRIGGER_R2),
        (RemappableButton::L1, dualsense_paths::BUMPER_L1),
        (RemappableButton::R1, dualsense_paths::BUMPER_R1),
    ] {
        let (fill, stroke, sw) = state_of(btn).fill_and_stroke(theme);
        paint_fill(window, fill, |b| add_segs(b, &xf, segs));
        paint_stroke(window, px(sw), stroke, |b| add_segs(b, &xf, segs));
    }

    if ds4 {
        use std::sync::{Arc, LazyLock};
        static FRONT: LazyLock<Arc<gpui::RenderImage>> = LazyLock::new(|| {
            let mut pixels = image::load_from_memory(super::controller_view::DS4_FRONT)
                .expect("bundled DS4 front render")
                .into_rgba8();
            for p in pixels.pixels_mut() {
                p.0.swap(0, 2);
            }
            Arc::new(gpui::RenderImage::new(vec![image::Frame::new(pixels)]))
        });
        let width = DS_W * xf.s;
        let rect = Bounds::new(xf.pt(0., 142.), gpui::size(px(width), px(width * 475. / 740.)));
        let _ = window.paint_image(rect, gpui::Corners::all(px(0.)), FRONT.clone(), 0, false);
        for btn in RemappableButton::SOURCES {
            let st = state_of(btn);
            if (st.selected || st.pressed) && let Some((x, y)) = physical_anchor(btn, true) {
                let (_, stroke, sw) = st.fill_and_stroke(theme);
                paint_stroke(window, px(sw), stroke, |b| add_circle(b, &xf, x, y, 31.));
            }
        }
    } else {
        paint_dualsense_body(window, xf, show_edge, theme, state_of);
    }

    paint_leaders(window, xf, states, ds4, theme);
}

fn paint_dualsense_body(
    window: &mut Window,
    xf: DiagramXform,
    show_edge: bool,
    theme: &Theme,
    state_of: impl Fn(RemappableButton) -> ButtonVisualState,
) {
    // 2. Main DualSense silhouette (outer chassis + wings + center deck)
    let wing_fill = if theme.is_dark {
        theme.ds_shell_mid
    } else {
        theme.gray_50
    };
    let center_fill = if theme.is_dark {
        theme.gray_75
    } else {
        theme.gray_200
    };
    paint_fill(window, color(theme.gray_100), |b| {
        add_segs(b, &xf, dualsense_paths::BODY_OUTER);
    });
    paint_fill(window, color(wing_fill), |b| {
        add_segs(b, &xf, dualsense_paths::WING_LEFT);
        add_segs(b, &xf, dualsense_paths::WING_RIGHT);
    });
    paint_fill(window, color(center_fill), |b| {
        add_segs(b, &xf, dualsense_paths::CHASSIS_CENTER);
    });
    paint_stroke(window, px(1.3), color(theme.border_field), |b| {
        add_segs(b, &xf, dualsense_paths::BODY_OUTER);
    });
    paint_stroke(window, px(1.0), color(theme.border_divider), |b| {
        add_segs(b, &xf, dualsense_paths::WING_LEFT);
        add_segs(b, &xf, dualsense_paths::WING_RIGHT);
    });

    // 3. Touchpad
    {
        let st = state_of(RemappableButton::Touchpad);
        let touchpad_default = if theme.is_dark {
            theme.ds_touchpad_top
        } else {
            theme.gray_100
        };
        let (fill, stroke, sw) = if st.selected || st.pressed || st.custom || st.disabled_out {
            st.fill_and_stroke(theme)
        } else {
            (
                color(touchpad_default).into(),
                color(theme.border_field).into(),
                1.2,
            )
        };
        paint_fill(window, fill, |b| add_segs(b, &xf, dualsense_paths::TOUCHPAD));
        paint_stroke(window, px(sw), stroke, |b| {
            add_segs(b, &xf, dualsense_paths::TOUCHPAD);
        });
    }

    // 4. Create, Options, D-Pad, Mic Mute vector shapes
    for (btn, segs) in [
        (RemappableButton::Create, dualsense_paths::CREATE_BTN),
        (RemappableButton::Options, dualsense_paths::OPTIONS_BTN),
        (RemappableButton::DpadUp, dualsense_paths::DPAD_UP),
        (RemappableButton::DpadDown, dualsense_paths::DPAD_DOWN),
        (RemappableButton::DpadLeft, dualsense_paths::DPAD_LEFT),
        (RemappableButton::DpadRight, dualsense_paths::DPAD_RIGHT),
        (RemappableButton::MicMute, dualsense_paths::MUTE_BTN),
    ] {
        let (fill, stroke, sw) = state_of(btn).fill_and_stroke(theme);
        paint_fill(window, fill, |b| add_segs(b, &xf, segs));
        paint_stroke(window, px(sw), stroke, |b| add_segs(b, &xf, segs));
    }

    // 5. Face buttons (Triangle, Circle, Square, Cross) with geometric glyphs
    for btn in [
        RemappableButton::Triangle,
        RemappableButton::Circle,
        RemappableButton::Square,
        RemappableButton::Cross,
    ] {
        let Some((cx, cy)) = diagram_anchor(btn) else {
            continue;
        };
        let st = state_of(btn);
        let (fill, stroke, sw) = st.fill_and_stroke(theme);
        paint_fill(window, fill, |b| add_circle(b, &xf, cx, cy, 26.0));
        paint_stroke(window, px(sw), stroke, |b| add_circle(b, &xf, cx, cy, 26.0));

        let glyph_col = color(if st.selected {
            theme.accent_fg
        } else if st.pressed {
            0xFFFFFF
        } else {
            theme.text_secondary
        });
        paint_stroke(window, xf.len(3.4), glyph_col, |b| match btn {
            RemappableButton::Triangle => {
                b.move_to(xf.pt(cx, cy - 11.5));
                b.line_to(xf.pt(cx + 11.0, cy + 8.5));
                b.line_to(xf.pt(cx - 11.0, cy + 8.5));
                b.close();
            }
            RemappableButton::Circle => {
                add_circle(b, &xf, cx, cy, 10.5);
            }
            RemappableButton::Square => {
                b.move_to(xf.pt(cx - 9.5, cy - 9.5));
                b.line_to(xf.pt(cx + 9.5, cy - 9.5));
                b.line_to(xf.pt(cx + 9.5, cy + 9.5));
                b.line_to(xf.pt(cx - 9.5, cy + 9.5));
                b.close();
            }
            RemappableButton::Cross => {
                b.move_to(xf.pt(cx - 9.0, cy - 9.0));
                b.line_to(xf.pt(cx + 9.0, cy + 9.0));
                b.move_to(xf.pt(cx + 9.0, cy - 9.0));
                b.line_to(xf.pt(cx - 9.0, cy + 9.0));
            }
            _ => {}
        });
    }

    // 6. Analog sticks (L3 / R3)
    for btn in [RemappableButton::L3, RemappableButton::R3] {
        let Some((cx, cy)) = diagram_anchor(btn) else {
            continue;
        };
        let st = state_of(btn);
        let (fill, stroke, sw) = st.fill_and_stroke(theme);
        // Well bezel
        paint_fill(window, color(theme.gray_100), |b| add_circle(b, &xf, cx, cy, 62.0));
        paint_stroke(window, px(1.1), color(theme.border_divider), |b| {
            add_circle(b, &xf, cx, cy, 62.0);
        });
        // Cap
        paint_fill(window, fill, |b| add_circle(b, &xf, cx, cy, 42.0));
        paint_stroke(window, px(sw), stroke, |b| add_circle(b, &xf, cx, cy, 42.0));
        // Inner thumb dome ring
        paint_stroke(window, px(0.9), color_alpha(theme.border_field, 0x88), |b| {
            add_circle(b, &xf, cx, cy, 24.0);
        });
    }

    // Decorative center PS button silhouette
    paint_fill(window, color(theme.gray_200), |b| {
        add_circle(b, &xf, 456.0, 415.0, 16.0);
    });
    paint_stroke(window, px(1.0), color(theme.border_divider), |b| {
        add_circle(b, &xf, 456.0, 415.0, 16.0);
    });

    // Optional DualSense Edge Fn & Paddle indicator markers
    if show_edge {
        for btn in BOTTOM_EDGE_BUTTONS {
            let Some((cx, cy)) = diagram_anchor(btn) else {
                continue;
            };
            let (fill, stroke, sw) = state_of(btn).fill_and_stroke(theme);
            paint_fill(window, fill, |b| add_circle(b, &xf, cx, cy, 14.0));
            paint_stroke(window, px(sw), stroke, |b| add_circle(b, &xf, cx, cy, 14.0));
        }
    }
}

fn paint_leaders(
    window: &mut Window,
    xf: DiagramXform,
    states: &[ButtonVisualState],
    ds4: bool,
    theme: &Theme,
) {
    // 7. Elbow leader lines connecting physical anchors to side & bottom callout rails
    let left_edge = f32::from(xf.bounds.origin.x);
    let right_edge = f32::from(xf.bounds.origin.x) + f32::from(xf.bounds.size.width);
    let top_edge = f32::from(xf.bounds.origin.y);
    let bottom_edge = top_edge + f32::from(xf.bounds.size.height);
    let any_selected = states.iter().any(|s| s.selected);
    let paint_anchor_dot = |window: &mut Window, ax_ds: f32, ay_ds: f32, st: ButtonVisualState, lcol: Background| {
        let dot_r = if st.selected { 8.0 } else if st.pressed { 7.0 } else { 5.2 };
        let halo_alpha = if st.selected || st.pressed {
            0xF2
        } else if any_selected {
            0x99
        } else {
            0xCC
        };
        let halo_hex = if theme.is_dark { theme.gray_25 } else { theme.gray_900 };
        paint_fill(window, color_alpha(halo_hex, halo_alpha), |b| {
            add_circle(b, &xf, ax_ds, ay_ds, dot_r + 3.4);
        });
        paint_fill(window, lcol, |b| {
            add_circle(b, &xf, ax_ds, ay_ds, dot_r);
        });
    };

    // Draw non-selected leaders first, then selected leader on top so it never gets obscured.
    for pass_selected in [false, true] {
        for (side, direction, buttons) in [
            (left_edge, 1., LEFT_RAIL_BUTTONS),
            (right_edge, -1., RIGHT_RAIL_BUTTONS),
        ] {
            for (idx, btn) in buttons.into_iter().enumerate() {
                let st = states[btn as usize];
                if st.selected != pass_selected {
                    continue;
                }
                let Some((x, y)) = physical_anchor(btn, ds4) else { continue };
                let (ax, ay) = xf.pt_f32(x, y);
                let py = top_edge + idx as f32 * (PILL_H + PILL_GAP) + PILL_H * 0.5;
                let inset = (14.0 + idx as f32 * 2.5).min((ax - side).abs() - 8.).max(6.);
                let (lcol, lw) = st.leader_color(theme, any_selected);
                paint_stroke(window, px(lw), lcol, |b| {
                    b.move_to(point(px(side), px(py)));
                    b.line_to(point(px(side + direction * inset), px(py)));
                    b.line_to(point(px(ax), px(ay)));
                });
                paint_anchor_dot(window, x, y, st, lcol);
            }
        }

        // Bottom anchors for Touchpad (left of center) and MicMute (right of center)
        for (btn, dx_off) in [
            (RemappableButton::Touchpad, -56.0f32),
            (RemappableButton::MicMute, 56.0f32),
        ] {
            let st = states[btn as usize];
            if st.selected != pass_selected {
                continue;
            }
            let Some((ax_ds, ay_ds)) = physical_anchor(btn, ds4) else {
                continue;
            };
            let (ax, ay) = xf.pt_f32(ax_ds, ay_ds);
            let mid_x = (left_edge + right_edge) * 0.5 + dx_off;
            let (lcol, lw) = st.leader_color(theme, any_selected);
            paint_stroke(window, px(lw), lcol, |b| {
                b.move_to(point(px(ax), px(ay)));
                b.line_to(point(px(mid_x), px(bottom_edge - 8.0)));
                b.line_to(point(px(mid_x), px(bottom_edge)));
            });
            paint_anchor_dot(window, ax_ds, ay_ds, st, lcol);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_remappable_source_has_anchor_and_callout() {
        let mut all_callouts = Vec::new();
        all_callouts.extend_from_slice(&LEFT_RAIL_BUTTONS);
        all_callouts.extend_from_slice(&RIGHT_RAIL_BUTTONS);
        all_callouts.extend_from_slice(&BOTTOM_CORE_BUTTONS);
        all_callouts.extend_from_slice(&BOTTOM_EDGE_BUTTONS);

        assert_eq!(
            all_callouts.len(),
            RemappableButton::SOURCES.len(),
            "callout rail count must match RemappableButton::SOURCES"
        );

        for btn in RemappableButton::SOURCES {
            assert_eq!(
                physical_anchor(btn, true).is_some(),
                !btn.is_edge_only() && btn != RemappableButton::MicMute,
                "wrong DS4 anchor for {btn:?}",
            );
            let anchor = diagram_anchor(btn);
            assert!(
                anchor.is_some(),
                "missing diagram_anchor for {btn:?}"
            );
            let (x, y) = anchor.unwrap();
            assert!(
                (DS_X_MIN..=DS_X_MIN + DS_W).contains(&x)
                    && (DS_Y_MIN..=DS_Y_MIN + DS_H).contains(&y),
                "anchor ({x}, {y}) for {btn:?} out of DualSense bounds"
            );
            assert_eq!(
                all_callouts.iter().filter(|&&b| b == btn).count(),
                1,
                "button {btn:?} must appear exactly once in callout rails"
            );
        }
    }
}
