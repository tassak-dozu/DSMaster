//! Client-side window decorations for the frameless main window.
//!
//! On Windows the custom titlebar relies on GPUI's native caption hit-testing
//! (`window_control_area`) and the OS draws the frame, so nothing here applies:
//! `window_decorations()` always reports [`Decorations::Server`] there.
//!
//! On Linux the window requests client-side decorations (see `main.rs`). When the
//! compositor honours that ([`Decorations::Client`]: GNOME/Mutter, KWin, wlroots, or X11 with
//! a compositing manager) DSMaster draws its own frame: a transparent shadow inset that also
//! serves as the resize grab area, a 1 px border, rounded corners on untiled sides, and
//! drag / double-click / window-menu / minimize / maximize / close behaviour in the titlebar.
//! When the compositor insists on server-side decorations (X11 without a compositor, or a
//! Wayland compositor that forces SSD) the frame is left to it and DSMaster hides its own
//! duplicate window buttons.

use gpui::{
    AnyElement, Bounds, CursorStyle, Decorations, Div, HitboxBehavior, Hsla, MouseButton, Pixels,
    Point, ResizeEdge, Size, Tiling, Window, canvas, div, point, prelude::*, px, transparent_black,
};

use super::theme::{BORDER_STRONG, color};

/// Width of the transparent shadow inset around the window (also the resize grab area).
pub const SHADOW_SIZE: Pixels = px(10.0);
/// Corner radius of the decorated window on untiled corners.
pub const CORNER_RADIUS: Pixels = px(10.0);
/// Width of the hairline border drawn around the window content.
const BORDER_WIDTH: Pixels = px(1.0);
/// How far along an edge (measured from the corner) the diagonal resize handles reach.
const CORNER_GRAB: Pixels = px(24.0);

/// Whether the titlebar is driven by the platform's native caption hit-testing
/// (`WindowControlArea`) instead of DSMaster's own event handlers.
pub const NATIVE_CAPTION_HIT_TEST: bool = cfg!(windows);

/// Snapshot of how the main window is decorated for the current frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WindowFrame {
    /// DSMaster draws the frame, shadow, resize edges and window buttons itself.
    pub client: bool,
    /// Which window edges are tiled / maximized (no shadow, rounding or resizing there).
    pub tiling: Tiling,
}

impl WindowFrame {
    pub fn from_window(window: &Window) -> Self {
        match window.window_decorations() {
            Decorations::Server => Self::default(),
            Decorations::Client { tiling } => Self {
                client: true,
                tiling,
            },
        }
    }

    /// Whether DSMaster must draw its own minimize / maximize / close buttons and handle
    /// titlebar dragging itself (Linux with client-side decorations).
    pub fn custom_window_controls(&self) -> bool {
        !NATIVE_CAPTION_HIT_TEST && self.client
    }

    /// Whether the window buttons should be rendered at all. On Windows they are native
    /// caption areas; on Linux they are hidden when the compositor already draws them.
    pub fn show_window_controls(&self) -> bool {
        NATIVE_CAPTION_HIT_TEST || self.client
    }

    pub fn round_top_left(&self) -> bool {
        self.client && !(self.tiling.top || self.tiling.left)
    }

    pub fn round_top_right(&self) -> bool {
        self.client && !(self.tiling.top || self.tiling.right)
    }

    pub fn round_bottom_left(&self) -> bool {
        self.client && !(self.tiling.bottom || self.tiling.left)
    }

    pub fn round_bottom_right(&self) -> bool {
        self.client && !(self.tiling.bottom || self.tiling.right)
    }

    /// Radius for inner elements that sit flush against a rounded corner (outer radius
    /// minus the border).
    pub fn inner_radius(&self) -> Pixels {
        CORNER_RADIUS - BORDER_WIDTH
    }

    /// Distance from each window edge to the content (shadow inset + border), as
    /// `(top, right, bottom, left)`.
    pub fn content_insets(&self) -> (Pixels, Pixels, Pixels, Pixels) {
        if !self.client {
            return (px(0.0), px(0.0), px(0.0), px(0.0));
        }
        let side = |tiled: bool| {
            if tiled {
                px(0.0)
            } else {
                SHADOW_SIZE + BORDER_WIDTH
            }
        };
        (
            side(self.tiling.top),
            side(self.tiling.right),
            side(self.tiling.bottom),
            side(self.tiling.left),
        )
    }
}

/// Which resize handle (if any) lies under `pos` for a window of `size` with the given
/// shadow inset. Only the transparent inset outside the content is a handle, so resizing
/// never competes with clicks on the titlebar buttons; tiled edges cannot be resized.
pub fn resize_edge(
    pos: Point<Pixels>,
    inset: Pixels,
    size: Size<Pixels>,
    tiling: Tiling,
) -> Option<ResizeEdge> {
    let content = Bounds::new(
        point(
            if tiling.left { px(0.0) } else { inset },
            if tiling.top { px(0.0) } else { inset },
        ),
        Size {
            width: size.width
                - if tiling.left { px(0.0) } else { inset }
                - if tiling.right { px(0.0) } else { inset },
            height: size.height
                - if tiling.top { px(0.0) } else { inset }
                - if tiling.bottom { px(0.0) } else { inset },
        },
    );
    if content.contains(&pos)
        || pos.x < px(0.0)
        || pos.y < px(0.0)
        || pos.x >= size.width
        || pos.y >= size.height
    {
        return None;
    }

    let near_top = !tiling.top && pos.y < inset + CORNER_GRAB;
    let near_bottom = !tiling.bottom && pos.y >= size.height - inset - CORNER_GRAB;
    let near_left = !tiling.left && pos.x < inset + CORNER_GRAB;
    let near_right = !tiling.right && pos.x >= size.width - inset - CORNER_GRAB;
    let on_top = !tiling.top && pos.y < inset;
    let on_bottom = !tiling.bottom && pos.y >= size.height - inset;
    let on_left = !tiling.left && pos.x < inset;
    let on_right = !tiling.right && pos.x >= size.width - inset;

    let edge = if (on_top && near_left) || (on_left && near_top) {
        ResizeEdge::TopLeft
    } else if (on_top && near_right) || (on_right && near_top) {
        ResizeEdge::TopRight
    } else if (on_bottom && near_left) || (on_left && near_bottom) {
        ResizeEdge::BottomLeft
    } else if (on_bottom && near_right) || (on_right && near_bottom) {
        ResizeEdge::BottomRight
    } else if on_top {
        ResizeEdge::Top
    } else if on_bottom {
        ResizeEdge::Bottom
    } else if on_left {
        ResizeEdge::Left
    } else if on_right {
        ResizeEdge::Right
    } else {
        return None;
    };
    Some(edge)
}

fn resize_cursor(edge: ResizeEdge) -> CursorStyle {
    match edge {
        ResizeEdge::Top | ResizeEdge::Bottom => CursorStyle::ResizeUpDown,
        ResizeEdge::Left | ResizeEdge::Right => CursorStyle::ResizeLeftRight,
        ResizeEdge::TopLeft | ResizeEdge::BottomRight => CursorStyle::ResizeUpLeftDownRight,
        ResizeEdge::TopRight | ResizeEdge::BottomLeft => CursorStyle::ResizeUpRightDownLeft,
    }
}

/// Wraps the window content in client-side decorations when [`WindowFrame::client`] is set;
/// otherwise returns the content unchanged.
pub fn decorate(content: Div, frame: WindowFrame, window: &mut Window) -> AnyElement {
    if !frame.client {
        if !NATIVE_CAPTION_HIT_TEST {
            // Server-side decorations (or a fallback after a compositor restart): no inset.
            window.set_client_inset(px(0.0));
        }
        return content.into_any_element();
    }
    window.set_client_inset(SHADOW_SIZE);

    let tiling = frame.tiling;
    let radius = CORNER_RADIUS;

    let inner = div()
        .cursor(CursorStyle::Arrow)
        .size_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .border_color(color(BORDER_STRONG))
        .when(frame.round_top_left(), |d| d.rounded_tl(radius))
        .when(frame.round_top_right(), |d| d.rounded_tr(radius))
        .when(frame.round_bottom_left(), |d| d.rounded_bl(radius))
        .when(frame.round_bottom_right(), |d| d.rounded_br(radius))
        .when(!tiling.top, |d| d.border_t(BORDER_WIDTH))
        .when(!tiling.bottom, |d| d.border_b(BORDER_WIDTH))
        .when(!tiling.left, |d| d.border_l(BORDER_WIDTH))
        .when(!tiling.right, |d| d.border_r(BORDER_WIDTH))
        .when(!tiling.is_tiled(), |d| {
            d.shadow(vec![gpui::BoxShadow {
                color: Hsla {
                    h: 0.0,
                    s: 0.0,
                    l: 0.0,
                    a: 0.45,
                },
                blur_radius: SHADOW_SIZE / 2.0,
                spread_radius: px(0.0),
                offset: point(px(0.0), px(0.0)),
            }])
        })
        // Mouse moves over the content must not trigger the backdrop's cursor refresh.
        .on_mouse_move(|_, _, cx| cx.stop_propagation())
        .child(content.size_full());

    div()
        .id("window-backdrop")
        .size_full()
        .bg(transparent_black())
        .when(!tiling.top, |d| d.pt(SHADOW_SIZE))
        .when(!tiling.bottom, |d| d.pb(SHADOW_SIZE))
        .when(!tiling.left, |d| d.pl(SHADOW_SIZE))
        .when(!tiling.right, |d| d.pr(SHADOW_SIZE))
        .on_mouse_move(|_, window, _| window.refresh())
        .on_mouse_down(MouseButton::Left, move |ev, window, cx| {
            let size = window.window_bounds().get_bounds().size;
            if let Some(edge) = resize_edge(ev.position, SHADOW_SIZE, size, tiling) {
                cx.stop_propagation();
                window.start_window_resize(edge);
            }
        })
        .child(inner)
        .child(
            canvas(
                |_bounds, window, _cx| {
                    window.insert_hitbox(
                        Bounds::new(
                            point(px(0.0), px(0.0)),
                            window.window_bounds().get_bounds().size,
                        ),
                        HitboxBehavior::Normal,
                    )
                },
                move |_bounds, hitbox, window, _cx| {
                    let size = window.window_bounds().get_bounds().size;
                    if let Some(edge) =
                        resize_edge(window.mouse_position(), SHADOW_SIZE, size, tiling)
                    {
                        window.set_cursor_style(resize_cursor(edge), &hitbox);
                    }
                },
            )
            .size_full()
            .absolute()
            .top_0()
            .left_0(),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: f32 = 1000.0;
    const H: f32 = 800.0;

    fn edge(x: f32, y: f32, tiling: Tiling) -> Option<ResizeEdge> {
        resize_edge(
            point(px(x), px(y)),
            SHADOW_SIZE,
            Size::new(px(W), px(H)),
            tiling,
        )
    }

    fn free() -> Tiling {
        Tiling::default()
    }

    #[test]
    fn content_area_is_never_a_resize_handle() {
        for (x, y) in [
            (10.0, 10.0),
            (500.0, 400.0),
            (989.9, 789.9),
            (10.0, 789.0),
            (989.0, 10.0),
        ] {
            assert_eq!(edge(x, y, free()), None, "({x}, {y})");
        }
    }

    #[test]
    fn straight_edges() {
        assert_eq!(edge(500.0, 2.0, free()), Some(ResizeEdge::Top));
        assert_eq!(edge(500.0, 795.0, free()), Some(ResizeEdge::Bottom));
        assert_eq!(edge(3.0, 400.0, free()), Some(ResizeEdge::Left));
        assert_eq!(edge(995.0, 400.0, free()), Some(ResizeEdge::Right));
    }

    #[test]
    fn corners_extend_along_both_edges() {
        assert_eq!(edge(1.0, 1.0, free()), Some(ResizeEdge::TopLeft));
        assert_eq!(edge(30.0, 2.0, free()), Some(ResizeEdge::TopLeft));
        assert_eq!(edge(2.0, 30.0, free()), Some(ResizeEdge::TopLeft));
        assert_eq!(edge(998.0, 1.0, free()), Some(ResizeEdge::TopRight));
        assert_eq!(edge(970.0, 5.0, free()), Some(ResizeEdge::TopRight));
        assert_eq!(edge(1.0, 799.0, free()), Some(ResizeEdge::BottomLeft));
        assert_eq!(edge(998.0, 798.0, free()), Some(ResizeEdge::BottomRight));
        assert_eq!(edge(995.0, 770.0, free()), Some(ResizeEdge::BottomRight));
        // Just past the corner grab length the straight edge takes over.
        assert_eq!(edge(40.0, 2.0, free()), Some(ResizeEdge::Top));
    }

    #[test]
    fn outside_window_is_ignored() {
        assert_eq!(edge(-1.0, 400.0, free()), None);
        assert_eq!(edge(500.0, 800.0, free()), None);
    }

    #[test]
    fn maximized_window_has_no_handles() {
        let tiled = Tiling::tiled();
        for (x, y) in [(0.0, 0.0), (500.0, 2.0), (999.0, 799.0), (2.0, 400.0)] {
            assert_eq!(edge(x, y, tiled), None, "({x}, {y})");
        }
    }

    #[test]
    fn tiled_side_is_not_resizable_but_others_are() {
        // Snapped to the left half: left/top/bottom tiled, right edge free.
        let snapped = Tiling {
            top: true,
            left: true,
            right: false,
            bottom: true,
        };
        assert_eq!(edge(2.0, 400.0, snapped), None);
        assert_eq!(edge(500.0, 2.0, snapped), None);
        assert_eq!(edge(995.0, 400.0, snapped), Some(ResizeEdge::Right));
        assert_eq!(edge(995.0, 2.0, snapped), Some(ResizeEdge::Right));
    }

    #[test]
    fn frame_insets_and_rounding_follow_tiling() {
        let server = WindowFrame::default();
        assert_eq!(
            server.content_insets(),
            (px(0.0), px(0.0), px(0.0), px(0.0))
        );
        assert!(!server.round_top_left());

        let floating = WindowFrame {
            client: true,
            tiling: free(),
        };
        let inset = SHADOW_SIZE + BORDER_WIDTH;
        assert_eq!(floating.content_insets(), (inset, inset, inset, inset));
        assert!(floating.round_top_left() && floating.round_bottom_right());
        assert!(floating.custom_window_controls() != NATIVE_CAPTION_HIT_TEST);

        let maximized = WindowFrame {
            client: true,
            tiling: Tiling::tiled(),
        };
        assert_eq!(
            maximized.content_insets(),
            (px(0.0), px(0.0), px(0.0), px(0.0))
        );
        assert!(!maximized.round_top_right() && !maximized.round_bottom_left());
    }
}
