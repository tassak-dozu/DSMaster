//! Tiny CPU rasterizer for the DualSense model: perspective projection, back-face culling,
//! a 1/w z-buffer, perspective-correct texturing, Gouraud key/fill/rim lighting and ordered
//! supersampling. Output is straight-alpha RGBA with a transparent background.

use std::sync::{Arc, Mutex, Weak};

use super::mesh::{Albedo, Btn, Mesh, PartKind, build_dualsense, cross, dot, normalize};
use super::texture::{Texture, paint_bottom, paint_top};
use crate::engine::imu::Quat;
use crate::protocol::{DPad, DualSenseButtons};
use crate::ui::controller_view::HighlightZone;

/// Everything about the controller that changes between frames.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pose {
    pub orientation: Quat,
    pub left_stick: [u8; 2],
    pub right_stick: [u8; 2],
    pub l2: u8,
    pub r2: u8,
    /// Held buttons; held ones press in and glow.
    pub buttons: DualSenseButtons,
    pub dpad: DPad,
    /// Controls of this zone glow softly (the zone the current page edits).
    pub zone: HighlightZone,
    /// Lightbar emission colour (linear 0..1), `None` when the lightbar is off.
    pub lightbar: Option<[f32; 3]>,
}

impl Default for Pose {
    fn default() -> Self {
        Self {
            orientation: Quat::IDENTITY,
            left_stick: [128, 128],
            right_stick: [128, 128],
            l2: 0,
            r2: 0,
            buttons: DualSenseButtons::empty(),
            dpad: DPad::Center,
            zone: HighlightZone::None,
            lightbar: Some([0.23, 0.51, 0.96]),
        }
    }
}

const CAM_DISTANCE: f32 = 420.0;
const CAM_ELEVATION_DEG: f32 = 42.0;
const CAM_TARGET: [f32; 3] = [0.0, -8.0, 4.0];

const STICK_TILT_DEG: f32 = 20.0;
const TRIGGER_TRAVEL_DEG: f32 = 24.0;
const BUTTON_TRAVEL_MM: f32 = 1.6;
/// Accent (theme `ACCENT`) mixed into held controls (glow 1) and the edited zone.
const GLOW_RGB: [f32; 3] = [0.345, 0.596, 0.98];
const GLOW_MIX: f32 = 0.7;
const ZONE_GLOW: f32 = 0.45;
/// Triangle, Circle, Cross, Square (`PartKind::FaceButton` order).
const FACE_FLAGS: [DualSenseButtons; 4] = [
    DualSenseButtons::TRIANGLE,
    DualSenseButtons::CIRCLE,
    DualSenseButtons::CROSS,
    DualSenseButtons::SQUARE,
];

/// Light directions (toward the light) in world space; the lights stay fixed to the camera
/// so the controller turns under a studio rig.
const KEY_DIR: [f32; 3] = [-0.45, 0.80, 0.40];
const FILL_DIR: [f32; 3] = [0.75, 0.25, 0.35];
const AMBIENT: f32 = 0.40;
const KEY: f32 = 0.56;
const FILL: f32 = 0.16;
/// Soft bounce from below so undersides never go fully black.
const BOUNCE: f32 = 0.14;
const SHININESS: i32 = 24;
const RIM_RGB: [f32; 3] = [0.45, 0.62, 1.0];

/// Orientation that shows the controller's face square-on to the camera, the way the flat
/// 2D controller stage draws it (triggers at the top). Used as the hand-off pose when the
/// 2D stage morphs into the live 3D model and back.
pub fn face_on_orientation() -> Quat {
    Quat::from_axis_angle([1.0, 0.0, 0.0], (90.0 - CAM_ELEVATION_DEG).to_radians())
}

/// Pin-hole camera looking at the controller from the player's side, above it.
#[derive(Debug, Clone, Copy)]
pub struct Camera {
    pub pos: [f32; 3],
    right: [f32; 3],
    up: [f32; 3],
    back: [f32; 3],
    focal: f32,
    cx: f32,
    cy: f32,
}

impl Camera {
    pub fn new(width: f32, height: f32) -> Self {
        let e = CAM_ELEVATION_DEG.to_radians();
        let pos = [
            CAM_TARGET[0],
            CAM_TARGET[1] + CAM_DISTANCE * e.sin(),
            CAM_TARGET[2] + CAM_DISTANCE * e.cos(),
        ];
        let back = normalize([
            pos[0] - CAM_TARGET[0],
            pos[1] - CAM_TARGET[1],
            pos[2] - CAM_TARGET[2],
        ]);
        let right = normalize(cross([0.0, 1.0, 0.0], back));
        let up = cross(back, right);
        // The model fits in a ~95 mm sphere around the pivot: size it so any orientation
        // stays inside the viewport, while using the width when the viewport is wide.
        let px_per_mm = (width * 0.86 / 170.0).min(height * 0.5 / 95.0);
        Self {
            pos,
            right,
            up,
            back,
            focal: px_per_mm * CAM_DISTANCE,
            cx: width * 0.5,
            cy: height * 0.5,
        }
    }

    /// World point → `(screen x, screen y, 1/depth)`; `None` behind the near plane.
    #[inline]
    pub fn project(&self, p: [f32; 3]) -> Option<[f32; 3]> {
        let d = [p[0] - self.pos[0], p[1] - self.pos[1], p[2] - self.pos[2]];
        let depth = -dot(d, self.back);
        if depth < 1.0 {
            return None;
        }
        let iw = 1.0 / depth;
        Some([
            self.cx + self.focal * dot(d, self.right) * iw,
            self.cy - self.focal * dot(d, self.up) * iw,
            iw,
        ])
    }
}

/// Rigid local transform of an animated part: rotate about `pivot`, then translate.
#[derive(Clone, Copy)]
struct LocalXf {
    rot: Quat,
    pivot: [f32; 3],
    offset: [f32; 3],
}

fn part_xf(kind: PartKind, pivot: [f32; 3], pose: &Pose) -> Option<LocalXf> {
    let deg = std::f32::consts::PI / 180.0;
    let axis = |v: u8| ((v as f32 - 128.0) / 127.0).clamp(-1.0, 1.0);
    match kind {
        PartKind::Static => None,
        PartKind::Stick { right } => {
            let s = if right {
                pose.right_stick
            } else {
                pose.left_stick
            };
            // Stick up (y < 128) tips the cap forward (−Z); stick right tips it toward +X.
            let rx = Quat::from_axis_angle([1.0, 0.0, 0.0], axis(s[1]) * STICK_TILT_DEG * deg);
            let rz = Quat::from_axis_angle([0.0, 0.0, 1.0], -axis(s[0]) * STICK_TILT_DEG * deg);
            Some(LocalXf {
                rot: rx.mul(rz),
                pivot,
                offset: [0.0; 3],
            })
        }
        PartKind::FaceButton(k) => face_held(k, pose).then_some(LocalXf {
            rot: Quat::IDENTITY,
            pivot,
            offset: [0.0, -BUTTON_TRAVEL_MM, 0.0],
        }),
        // Bumpers push back into the shoulder; everything else into the face.
        PartKind::Button(b) => btn_held(b, pose).then_some(LocalXf {
            rot: Quat::IDENTITY,
            pivot,
            offset: if matches!(b, Btn::L1 | Btn::R1) {
                [0.0, 0.0, BUTTON_TRAVEL_MM]
            } else {
                [0.0, -BUTTON_TRAVEL_MM, 0.0]
            },
        }),
        PartKind::Trigger { right } => {
            let v = if right { pose.r2 } else { pose.l2 };
            // Pulling swings the paddle's lower edge back toward the player.
            let a = -(v as f32 / 255.0) * TRIGGER_TRAVEL_DEG * deg;
            Some(LocalXf {
                rot: Quat::from_axis_angle([1.0, 0.0, 0.0], a),
                pivot,
                offset: [0.0; 3],
            })
        }
    }
}

fn face_held(k: u8, pose: &Pose) -> bool {
    FACE_FLAGS
        .get(k as usize)
        .is_some_and(|&f| pose.buttons.contains(f))
}

fn btn_held(b: Btn, pose: &Pose) -> bool {
    use DPad::*;
    let d = pose.dpad;
    let flag = match b {
        Btn::DpadUp => return matches!(d, North | NorthEast | NorthWest),
        Btn::DpadRight => return matches!(d, East | NorthEast | SouthEast),
        Btn::DpadDown => return matches!(d, South | SouthEast | SouthWest),
        Btn::DpadLeft => return matches!(d, West | NorthWest | SouthWest),
        Btn::L1 => DualSenseButtons::L1,
        Btn::R1 => DualSenseButtons::R1,
        Btn::Create => DualSenseButtons::CREATE,
        Btn::Options => DualSenseButtons::OPTIONS,
        Btn::Ps => DualSenseButtons::PS_HOME,
        Btn::Mute => DualSenseButtons::MIC_MUTE,
    };
    pose.buttons.contains(flag)
}

/// Accent glow of a part (0..1): held inputs fully (triggers by travel), the edited zone softly.
fn part_glow(kind: PartKind, pose: &Pose) -> f32 {
    use HighlightZone as Z;
    let (held, zone) = match kind {
        PartKind::Static => return 0.0,
        PartKind::Stick { right } => {
            let click = if right {
                DualSenseButtons::R3
            } else {
                DualSenseButtons::L3
            };
            (pose.buttons.contains(click) as u8 as f32, Z::Sticks)
        }
        PartKind::FaceButton(k) => (face_held(k, pose) as u8 as f32, Z::Buttons),
        PartKind::Trigger { right } => {
            let v = if right { pose.r2 } else { pose.l2 };
            (v as f32 / 255.0, Z::Triggers)
        }
        PartKind::Button(b) => {
            let zone = match b {
                Btn::L1 | Btn::R1 => Z::Triggers,
                Btn::DpadUp | Btn::DpadRight | Btn::DpadDown | Btn::DpadLeft => Z::Buttons,
                _ => Z::None,
            };
            (btn_held(b, pose) as u8 as f32, zone)
        }
    };
    let soft = if zone != Z::None && pose.zone == zone {
        ZONE_GLOW
    } else {
        0.0
    };
    held.max(soft)
}

#[derive(Clone, Copy, Default)]
struct ScreenVert {
    x: f32,
    y: f32,
    iw: f32,
    /// Shading terms: diffuse, specular, rim.
    diff: f32,
    spec: f32,
    rim: f32,
    /// Accent glow (see [`part_glow`]).
    glow: f32,
    visible: bool,
}

/// The controller model with its textures (~16 MB decoded).
struct Model {
    mesh: Mesh,
    textures: Vec<Texture>,
}

/// One model shared by every live renderer; it is freed with the last of them.
static MODEL: Mutex<Weak<Model>> = Mutex::new(Weak::new());

fn shared_model() -> Arc<Model> {
    let mut slot = MODEL.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(model) = slot.upgrade() {
        return model;
    }
    // The bundled scanned model; the procedural one only if the asset ever fails to parse.
    let (mesh, textures) = super::model::load()
        .unwrap_or_else(|| (build_dualsense(), vec![paint_top(), paint_bottom()]));
    let model = Arc::new(Model { mesh, textures });
    *slot = Arc::downgrade(&model);
    model
}

pub struct Renderer {
    model: Arc<Model>,
    world: Vec<[f32; 3]>,
    screen: Vec<ScreenVert>,
    color: Vec<[u8; 4]>,
    depth: Vec<f32>,
}

impl Default for Renderer {
    fn default() -> Self {
        Self::new()
    }
}

impl Renderer {
    pub fn new() -> Self {
        Self {
            model: shared_model(),
            world: Vec::new(),
            screen: Vec::new(),
            color: Vec::new(),
            depth: Vec::new(),
        }
    }

    /// Renders a `width × height` straight-alpha RGBA frame, supersampled `ss × ss`.
    pub fn render(&mut self, pose: &Pose, width: u32, height: u32, ss: u32) -> Vec<u8> {
        let ss = ss.clamp(1, 4);
        let (iw, ih) = (width.max(1) * ss, height.max(1) * ss);
        self.draw(pose, iw, ih);
        downsample(&self.color, iw, ih, ss)
    }

    fn draw(&mut self, pose: &Pose, w: u32, h: u32) {
        let n = (w * h) as usize;
        self.color.clear();
        self.color.resize(n, [0; 4]);
        self.depth.clear();
        self.depth.resize(n, 0.0);

        let cam = Camera::new(w as f32, h as f32);
        let q = pose.orientation.normalized();
        let key = normalize(KEY_DIR);
        let fill = normalize(FILL_DIR);

        // Per-vertex local transforms (parts) → world, lighting and projection.
        let nv = self.model.mesh.verts.len();
        self.world.resize(nv, [0.0; 3]);
        self.screen.resize(nv, ScreenVert::default());
        let mut xf_of: Vec<(Option<LocalXf>, f32)> = Vec::new();
        xf_of.resize(nv, (None, 0.0));
        for p in &self.model.mesh.parts {
            let part = (part_xf(p.kind, p.pivot, pose), part_glow(p.kind, pose));
            if part.0.is_some() || part.1 > 0.0 {
                for i in p.verts.clone() {
                    xf_of[i as usize] = part;
                }
            }
        }
        for (i, v) in self.model.mesh.verts.iter().enumerate() {
            let (xf, glow) = xf_of[i];
            let (pos, nrm) = match xf {
                Some(xf) => {
                    let r = xf.rot.rotate([
                        v.pos[0] - xf.pivot[0],
                        v.pos[1] - xf.pivot[1],
                        v.pos[2] - xf.pivot[2],
                    ]);
                    (
                        [
                            r[0] + xf.pivot[0] + xf.offset[0],
                            r[1] + xf.pivot[1] + xf.offset[1],
                            r[2] + xf.pivot[2] + xf.offset[2],
                        ],
                        xf.rot.rotate(v.normal),
                    )
                }
                None => (v.pos, v.normal),
            };
            let wp = q.rotate(pos);
            let wn = q.rotate(nrm);
            self.world[i] = wp;
            let view = normalize([cam.pos[0] - wp[0], cam.pos[1] - wp[1], cam.pos[2] - wp[2]]);
            let ndl = dot(wn, key).max(0.0);
            let diff =
                AMBIENT + KEY * ndl + FILL * dot(wn, fill).max(0.0) + BOUNCE * (-wn[1]).max(0.0);
            let half = normalize([key[0] + view[0], key[1] + view[1], key[2] + view[2]]);
            let spec = if ndl > 0.0 {
                dot(wn, half).max(0.0).powi(SHININESS)
            } else {
                0.0
            };
            let rim = (1.0 - dot(wn, view).clamp(0.0, 1.0)).powi(3);
            self.screen[i] = match cam.project(wp) {
                Some([x, y, iw]) => ScreenVert {
                    x,
                    y,
                    iw,
                    diff,
                    spec,
                    rim,
                    glow,
                    visible: true,
                },
                None => ScreenVert::default(),
            };
        }

        let lightbar = pose.lightbar;
        for t in &self.model.mesh.tris {
            let [a, b, c] = t.v.map(|i| i as usize);
            let (sa, sb, sc) = (self.screen[a], self.screen[b], self.screen[c]);
            if !(sa.visible && sb.visible && sc.visible) {
                continue;
            }
            // Back-face cull in world space (exact under perspective).
            let (wa, wb, wc) = (self.world[a], self.world[b], self.world[c]);
            let gn = cross(
                [wb[0] - wa[0], wb[1] - wa[1], wb[2] - wa[2]],
                [wc[0] - wa[0], wc[1] - wa[1], wc[2] - wa[2]],
            );
            let to_tri = [wa[0] - cam.pos[0], wa[1] - cam.pos[1], wa[2] - cam.pos[2]];
            if dot(gn, to_tri) >= 0.0 {
                continue;
            }
            let mat = self.model.mesh.materials[t.mat as usize];
            let shade = Shade {
                albedo: match mat.albedo {
                    Albedo::Tex(k) => ShadeAlbedo::Tex(&self.model.textures[k as usize]),
                    Albedo::Solid(c) => ShadeAlbedo::Solid(c),
                },
                spec: mat.spec,
                lightbar,
            };
            let uv = [
                self.model.mesh.verts[a].uv,
                self.model.mesh.verts[b].uv,
                self.model.mesh.verts[c].uv,
            ];
            raster_tri(
                &mut self.color,
                &mut self.depth,
                w,
                h,
                [sa, sb, sc],
                uv,
                &shade,
            );
        }
    }
}

enum ShadeAlbedo<'a> {
    Tex(&'a Texture),
    Solid([f32; 3]),
}

struct Shade<'a> {
    albedo: ShadeAlbedo<'a>,
    spec: f32,
    lightbar: Option<[f32; 3]>,
}

#[inline]
fn edge(ax: f32, ay: f32, bx: f32, by: f32, px: f32, py: f32) -> f32 {
    (bx - ax) * (py - ay) - (by - ay) * (px - ax)
}

fn raster_tri(
    color: &mut [[u8; 4]],
    depth: &mut [f32],
    w: u32,
    h: u32,
    v: [ScreenVert; 3],
    uv: [[f32; 2]; 3],
    shade: &Shade<'_>,
) {
    let area = edge(v[0].x, v[0].y, v[1].x, v[1].y, v[2].x, v[2].y);
    if area.abs() < 1e-6 {
        return;
    }
    let inv_area = 1.0 / area;
    let min_x = v
        .iter()
        .map(|s| s.x)
        .fold(f32::MAX, f32::min)
        .floor()
        .max(0.0) as i32;
    let max_x = v
        .iter()
        .map(|s| s.x)
        .fold(f32::MIN, f32::max)
        .ceil()
        .min(w as f32 - 1.0) as i32;
    let min_y = v
        .iter()
        .map(|s| s.y)
        .fold(f32::MAX, f32::min)
        .floor()
        .max(0.0) as i32;
    let max_y = v
        .iter()
        .map(|s| s.y)
        .fold(f32::MIN, f32::max)
        .ceil()
        .min(h as f32 - 1.0) as i32;
    if min_x > max_x || min_y > max_y {
        return;
    }
    // Perspective-correct texture coordinates: interpolate uv/w and 1/w.
    let uw = [uv[0][0] * v[0].iw, uv[1][0] * v[1].iw, uv[2][0] * v[2].iw];
    let vw = [uv[0][1] * v[0].iw, uv[1][1] * v[1].iw, uv[2][1] * v[2].iw];

    // Incremental barycentrics: b0/b1 are affine in the pixel position.
    let db0dx = -(v[2].y - v[1].y) * inv_area;
    let db0dy = (v[2].x - v[1].x) * inv_area;
    let db1dx = -(v[0].y - v[2].y) * inv_area;
    let db1dy = (v[0].x - v[2].x) * inv_area;
    let (fx0, fy0) = (min_x as f32 + 0.5, min_y as f32 + 0.5);
    let mut b0_row = edge(v[1].x, v[1].y, v[2].x, v[2].y, fx0, fy0) * inv_area;
    let mut b1_row = edge(v[2].x, v[2].y, v[0].x, v[0].y, fx0, fy0) * inv_area;

    for py in min_y..=max_y {
        let row = py as usize * w as usize;
        let (mut e0, mut e1) = (b0_row, b1_row);
        b0_row += db0dy;
        b1_row += db1dy;
        for px in min_x..=max_x {
            let (b0, b1) = (e0, e1);
            e0 += db0dx;
            e1 += db1dx;
            let b2 = 1.0 - b0 - b1;
            if b0 < 0.0 || b1 < 0.0 || b2 < 0.0 {
                continue;
            }
            let iw = b0 * v[0].iw + b1 * v[1].iw + b2 * v[2].iw;
            let idx = row + px as usize;
            if iw <= depth[idx] {
                continue;
            }
            depth[idx] = iw;

            let diff = b0 * v[0].diff + b1 * v[1].diff + b2 * v[2].diff;
            let spec = (b0 * v[0].spec + b1 * v[1].spec + b2 * v[2].spec) * shade.spec;
            let rim = (b0 * v[0].rim + b1 * v[1].rim + b2 * v[2].rim) * 0.22;
            let (alb, emit) = match shade.albedo {
                ShadeAlbedo::Solid(c) => (c, 0.0),
                ShadeAlbedo::Tex(t) => {
                    let inv = 1.0 / iw;
                    let u = (b0 * uw[0] + b1 * uw[1] + b2 * uw[2]) * inv;
                    let vv = (b0 * vw[0] + b1 * vw[1] + b2 * vw[2]) * inv;
                    let s = t.sample(u, vv);
                    (
                        [
                            s[0] as f32 * (1.0 / 255.0),
                            s[1] as f32 * (1.0 / 255.0),
                            s[2] as f32 * (1.0 / 255.0),
                        ],
                        s[3] as f32 * (1.0 / 255.0),
                    )
                }
            };
            let mut out = [0.0f32; 3];
            for k in 0..3 {
                out[k] = alb[k] * diff + spec + rim * RIM_RGB[k];
            }
            if emit > 0.0 {
                if let Some(tint) = shade.lightbar {
                    for k in 0..3 {
                        let glow = tint[k] * (0.85 + 0.3 * diff) + 0.18 * emit * emit;
                        out[k] = out[k] * (1.0 - emit) + glow * emit;
                    }
                }
            }
            let g = (b0 * v[0].glow + b1 * v[1].glow + b2 * v[2].glow) * GLOW_MIX;
            if g > 0.0 {
                for k in 0..3 {
                    out[k] += (GLOW_RGB[k] * (0.55 + 0.45 * diff) - out[k]) * g;
                }
            }
            color[idx] = [
                (out[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
                (out[1].clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
                (out[2].clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
                255,
            ];
        }
    }
}

/// Box-filters `ss × ss` blocks into straight-alpha RGBA bytes.
fn downsample(src: &[[u8; 4]], w: u32, h: u32, ss: u32) -> Vec<u8> {
    let (ow, oh) = ((w / ss) as usize, (h / ss) as usize);
    let mut out = vec![0u8; ow * oh * 4];
    let n = (ss * ss) as u32;
    for oy in 0..oh {
        for ox in 0..ow {
            let mut acc = [0u32; 4];
            for sy in 0..ss as usize {
                let row = (oy * ss as usize + sy) * w as usize;
                for sx in 0..ss as usize {
                    let p = src[row + ox * ss as usize + sx];
                    let a = p[3] as u32;
                    acc[0] += p[0] as u32 * a;
                    acc[1] += p[1] as u32 * a;
                    acc[2] += p[2] as u32 * a;
                    acc[3] += a;
                }
            }
            let o = (oy * ow + ox) * 4;
            if acc[3] > 0 {
                out[o] = (acc[0] / acc[3]) as u8;
                out[o + 1] = (acc[1] / acc[3]) as u8;
                out[o + 2] = (acc[2] / acc[3]) as u8;
                out[o + 3] = (acc[3] / n) as u8;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::imu::OrientationFilter;

    const DEG: f32 = std::f32::consts::PI / 180.0;

    fn screen_of(q: Quat, body: [f32; 3]) -> [f32; 3] {
        Camera::new(320.0, 240.0).project(q.rotate(body)).unwrap()
    }

    const FRONT: [f32; 3] = [0.0, 0.0, -50.0];
    const RIGHT_GRIP: [f32; 3] = [70.0, 0.0, 30.0];

    #[test]
    fn level_controller_is_centred_with_triggers_away_from_the_viewer() {
        let c = Camera::new(320.0, 240.0);
        let o = c.project([0.0, 0.0, 0.0]).unwrap();
        assert!((o[0] - 160.0).abs() < 1.0 && (o[1] - 120.0).abs() < 30.0);
        let front = screen_of(Quat::IDENTITY, FRONT);
        let back = screen_of(Quat::IDENTITY, [0.0, 0.0, 50.0]);
        assert!(front[1] < back[1], "front edge is higher on screen");
        assert!(front[2] < back[2], "front edge is further away");
        let right = screen_of(Quat::IDENTITY, RIGHT_GRIP);
        assert!(right[0] > 160.0, "right grip is on the right");
    }

    #[test]
    fn physical_motion_moves_the_model_the_same_way() {
        // Feed the real fusion filter gyro samples in the DualSense frame and check the
        // rendered model follows: nose up, turn left, right grip up.
        let id_front = screen_of(Quat::IDENTITY, FRONT);
        let id_right = screen_of(Quat::IDENTITY, RIGHT_GRIP);
        let spin = |g: [f32; 3]| {
            let mut f = OrientationFilter::new();
            f.recenter([0.0, 1.0, 0.0]);
            for _ in 0..125 {
                f.update(g, [0.0; 3], 0.004); // 0.5 s, accel ignored
            }
            f.quat()
        };

        let nose_up = spin([50.0, 0.0, 0.0]);
        assert!(screen_of(nose_up, FRONT)[1] < id_front[1] - 10.0);

        let turn_left = spin([0.0, 50.0, 0.0]);
        assert!(screen_of(turn_left, FRONT)[0] < id_front[0] - 10.0);

        let right_up = spin([0.0, 0.0, 50.0]);
        assert!(screen_of(right_up, RIGHT_GRIP)[1] < id_right[1] - 10.0);

        // And the Euler readout agrees with the right-hand gyro convention.
        assert!(nose_up.to_ypr().1 > 20.0 * DEG);
        assert!(turn_left.to_ypr().0 > 20.0 * DEG);
        assert!(right_up.to_ypr().2 > 20.0 * DEG);
    }

    fn coverage(img: &[u8]) -> f32 {
        img.chunks_exact(4).filter(|p| p[3] > 0).count() as f32 / (img.len() / 4) as f32
    }

    fn tinted(img: &[u8]) -> usize {
        img.chunks_exact(4)
            .filter(|p| {
                p[3] > 0 && p[1] as i32 > p[0] as i32 + 60 && p[1] as i32 > p[2] as i32 + 60
            })
            .count()
    }

    #[test]
    fn renders_model_with_tinted_lightbar() {
        let mut r = Renderer::new();
        let mut pose = Pose {
            lightbar: Some([0.0, 1.0, 0.0]),
            ..Pose::default()
        };
        let img = r.render(&pose, 320, 240, 2);
        assert_eq!(img.len(), 320 * 240 * 4);
        let cov = coverage(&img);
        assert!((0.2..0.8).contains(&cov), "coverage {cov}");
        assert!(tinted(&img) > 20, "green lightbar visible");
        // Corners stay transparent.
        assert_eq!(img[3], 0);

        pose.lightbar = None;
        let off = r.render(&pose, 320, 240, 2);
        assert_eq!(tinted(&off), 0);

        // Flipped face-down the face (and lightbar) is hidden.
        pose.lightbar = Some([0.0, 1.0, 0.0]);
        pose.orientation = Quat::from_ypr(0.0, 0.0, 180.0 * DEG);
        let flipped = r.render(&pose, 320, 240, 1);
        assert!(coverage(&flipped) > 0.15);
        assert!(tinted(&flipped) < 3);
    }

    /// Bounding box `(x0, y0, x1, y1)` of the non-transparent pixels.
    fn opaque_bbox(img: &[u8], w: u32) -> (u32, u32, u32, u32) {
        let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
        for (i, p) in img.chunks_exact(4).enumerate() {
            if p[3] > 8 {
                let (x, y) = (i as u32 % w, i as u32 / w);
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
            }
        }
        (x0, y0, x1, y1)
    }

    #[test]
    fn face_on_pose_points_the_face_at_the_camera() {
        let q = face_on_orientation();
        let top = q.rotate([0.0, 1.0, 0.0]);
        let e = CAM_ELEVATION_DEG.to_radians();
        let to_cam = [0.0, e.sin(), e.cos()];
        assert!(dot(top, to_cam) > 0.999, "top surface faces the camera");
        // Triggers (front edge) end up at the top of the screen like the 2D drawing.
        assert!(screen_of(q, FRONT)[1] < screen_of(q, [0.0, 0.0, 50.0])[1]);
    }

    /// The stage transition morphs the 2D drawing into the face-on model, so their sizes and
    /// centres must agree (see `stage_transition::ORBIT_MATCH_RATIO` / `ORBIT_BODY_CY`).
    #[test]
    fn face_on_model_size_matches_the_flat_stage() {
        use crate::ui::stage_transition::{ORBIT_BODY_CY, ORBIT_H, ORBIT_MATCH_RATIO};
        // 2D body extents per unit of flat stage height (912×582 CAD units at 0.325 logical
        // units each, on the 228-unit-high logical canvas).
        const FLAT_BODY_W: f32 = 1.301;
        const FLAT_BODY_H: f32 = 0.830;
        let (w, h) = ((ORBIT_H * 1.6) as u32, ORBIT_H as u32);
        let pose = Pose {
            orientation: face_on_orientation(),
            ..Pose::default()
        };
        let img = Renderer::new().render(&pose, w, h, 1);
        let (x0, y0, x1, y1) = opaque_bbox(&img, w);
        let flat_h = ORBIT_H * ORBIT_MATCH_RATIO;
        let ratio_w = (x1 - x0) as f32 / (FLAT_BODY_W * flat_h);
        let ratio_h = (y1 - y0) as f32 / (FLAT_BODY_H * flat_h);
        assert!((0.9..1.1).contains(&ratio_w), "width ratio {ratio_w}");
        assert!((0.9..1.1).contains(&ratio_h), "height ratio {ratio_h}");
        let cx = (x0 + x1) as f32 * 0.5;
        let cy = (y0 + y1) as f32 * 0.5;
        assert!(
            (cx - w as f32 * 0.5).abs() < 3.0,
            "centred horizontally: {cx}"
        );
        assert!(
            (cy - ORBIT_BODY_CY * ORBIT_H).abs() < 3.0,
            "body centre {cy}"
        );
    }

    #[test]
    fn downsample_averages_premultiplied() {
        let src = [
            [255, 0, 0, 255],
            [0, 0, 0, 0],
            [255, 0, 0, 255],
            [0, 0, 0, 0],
        ];
        let out = downsample(&src, 2, 2, 2);
        assert_eq!(out, vec![255, 0, 0, 127]);
    }

    /// Writes preview PNGs for eyeballing: `DSM_GYRO_PNG_DIR=/tmp/x cargo test -- --ignored gyro_png`.
    #[test]
    #[ignore]
    fn gyro_png_previews() {
        let Some(dir) = std::env::var_os("DSM_GYRO_PNG_DIR") else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        let mut r = Renderer::new();
        let poses: [(&str, f32, f32, f32, [u8; 2], u8); 6] = [
            ("level", 0.0, 0.0, 0.0, [128, 128], 0),
            ("nose_up_30", 0.0, 30.0, 0.0, [128, 128], 0),
            ("roll_right_up_35", 0.0, 0.0, 35.0, [128, 128], 0),
            ("yaw_left_40", 40.0, 0.0, 0.0, [128, 128], 0),
            ("mixed_sticks_l2", -35.0, 20.0, -25.0, [255, 0], 255),
            ("upside_down", 0.0, 0.0, 180.0, [128, 128], 0),
        ];
        for (name, y, p, ro, ls, l2) in poses {
            let pose = Pose {
                orientation: Quat::from_ypr(y * DEG, p * DEG, ro * DEG),
                left_stick: ls,
                l2,
                buttons: DualSenseButtons::CIRCLE,
                lightbar: Some([0.23, 0.51, 0.96]),
                ..Pose::default()
            };
            let t = std::time::Instant::now();
            let img = r.render(&pose, 640, 480, 2);
            eprintln!("{name}: {:?}", t.elapsed());
            // Composite over the UI well colour, premultiplied for tiny-skia.
            let bg = [0x15u32, 0x17, 0x1A];
            let mut px = Vec::with_capacity(img.len());
            for c in img.chunks_exact(4) {
                let a = c[3] as u32;
                for k in 0..3 {
                    px.push(((c[k] as u32 * a + bg[k] * (255 - a)) / 255) as u8);
                }
                px.push(255);
            }
            let pm =
                tiny_skia::Pixmap::from_vec(px, tiny_skia::IntSize::from_wh(640, 480).unwrap())
                    .unwrap();
            pm.save_png(dir.join(format!("gyro3d_{name}.png"))).unwrap();
        }
    }
}
