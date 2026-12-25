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
    pub ds4: bool,
    pub touch: [crate::protocol::input::TouchPoint; 2],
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
    /// Accent glow RGB in 0..=255 used for held inputs and highlighted zones.
    pub glow_rgb: [f32; 3],
    /// Whether the UI canvas behind the controller is dark (tunes rim & ambient contrast).
    pub is_dark: bool,
}

impl Default for Pose {
    fn default() -> Self {
        Self {
            ds4: false,
            touch: Default::default(),
            orientation: Quat::IDENTITY,
            left_stick: [128, 128],
            right_stick: [128, 128],
            l2: 0,
            r2: 0,
            buttons: DualSenseButtons::empty(),
            dpad: DPad::Center,
            zone: HighlightZone::None,
            lightbar: Some([0.23, 0.51, 0.96]),
            glow_rgb: [56.0, 178.0, 166.0],
            is_dark: true,
        }
    }
}

const CAM_DISTANCE: f32 = 420.0;
const CAM_ELEVATION_DEG: f32 = 42.0;
const CAM_TARGET: [f32; 3] = [0.0, -8.0, 4.0];

const STICK_TILT_DEG: f32 = 20.0;
const TRIGGER_TRAVEL_DEG: f32 = 24.0;
const BUTTON_TRAVEL_MM: f32 = 1.6;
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
const KEY_DIR: [f32; 3] = [-0.58, 0.70, 0.42];
const FILL_DIR: [f32; 3] = [0.78, 0.22, 0.30];
const AMBIENT_DARK: f32 = 0.14;
const AMBIENT_LIGHT: f32 = 0.11;
const KEY_DARK: f32 = 1.05;
const KEY_LIGHT: f32 = 1.00;
const FILL: f32 = 0.22;
/// Soft bounce from below so undersides never go fully black.
const BOUNCE: f32 = 0.09;
const SHININESS: i32 = 48;
/// Subtle warm key / cool fill tint for natural plastic separation.
const KEY_TINT: [f32; 3] = [1.03, 1.00, 0.95];
const FILL_TINT: [f32; 3] = [0.92, 0.96, 1.05];
/// Theme-aware rim light (stronger cool rim on dark canvas, gentle neutral rim on light).
const RIM_RGB_DARK: [f32; 3] = [0.58, 0.74, 1.0];
const RIM_STRENGTH_DARK: f32 = 0.28;
const RIM_RGB_LIGHT: [f32; 3] = [0.85, 0.87, 0.90];
const RIM_STRENGTH_LIGHT: f32 = 0.10;

/// Linear → sRGB tone-map LUT domain (covers HDR highlights up to 2.5 before soft roll-off).
const LIN_LUT_LEN: usize = 4096;
const LIN_LUT_MAX: f32 = 2.5;
const LIN_LUT_SCALE: f32 = (LIN_LUT_LEN - 1) as f32 / LIN_LUT_MAX;

fn srgb_to_linear_scalar(s: f32) -> f32 {
    if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb_scalar(l: f32) -> f32 {
    let l = l.clamp(0.0, 1.0);
    if l <= 0.0031308 {
        l * 12.92
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    }
}

struct ColorLuts {
    to_lin: [f32; 256],
    to_srgb: [u8; LIN_LUT_LEN],
}

fn color_luts() -> &'static ColorLuts {
    static LUTS: std::sync::OnceLock<ColorLuts> = std::sync::OnceLock::new();
    LUTS.get_or_init(|| {
        let mut to_lin = [0.0f32; 256];
        for (i, slot) in to_lin.iter_mut().enumerate() {
            *slot = srgb_to_linear_scalar(i as f32 * (1.0 / 255.0));
        }
        let mut to_srgb = [0u8; LIN_LUT_LEN];
        // Slight filmic white-point roll-off so lit white plastic reads bright without clipping.
        const WHITE_POINT_SQ: f32 = 2.2 * 2.2;
        for (i, slot) in to_srgb.iter_mut().enumerate() {
            let x = (i as f32 / LIN_LUT_SCALE) * 1.10;
            let mapped = x * (1.0 + x / WHITE_POINT_SQ) / (1.0 + x);
            *slot = (linear_to_srgb_scalar(mapped) * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
        }
        ColorLuts { to_lin, to_srgb }
    })
}

#[inline(always)]
fn encode_srgb(luts: &ColorLuts, v: f32) -> u8 {
    let idx = (v * LIN_LUT_SCALE).clamp(0.0, (LIN_LUT_LEN - 1) as f32) as usize;
    luts.to_srgb[idx]
}

#[derive(Clone, Copy)]
struct LightingParams {
    key: [f32; 3],
    fill: [f32; 3],
    rim_rgb: [f32; 3],
}

impl LightingParams {
    fn for_pose(pose: &Pose) -> Self {
        if pose.ds4 {
            // A softer neutral rim keeps the black shell from picking up a blue cast.
            return Self { key: [1.; 3], fill: [1.; 3], rim_rgb: [0.32; 3] };
        }
        Self {
            key: KEY_TINT,
            fill: FILL_TINT,
            rim_rgb: if pose.is_dark { RIM_RGB_DARK } else { RIM_RGB_LIGHT },
        }
    }
}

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
        Btn::Touchpad => DualSenseButtons::TOUCHPAD,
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
    /// `1 / depth` (`0.0` marks a vertex behind the near plane).
    iw: f32,
    /// Pre-multiplied texture coordinates `(u * iw, v * iw)`.
    uw: f32,
    vw: f32,
    /// Shading terms in linear space: key diffuse, fill/ambient/bounce diffuse, specular, rim, accent glow.
    diff_k: f32,
    diff_f: f32,
    spec: f32,
    rim: f32,
    glow: f32,
}

/// 3×3 rotation matrix built from a unit quaternion (row-major).
#[derive(Clone, Copy)]
struct Mat3([[f32; 3]; 3]);

impl Mat3 {
    #[inline]
    fn from_quat(q: Quat) -> Self {
        let (w, x, y, z) = (q.w, q.x, q.y, q.z);
        let (xx, yy, zz) = (x * x, y * y, z * z);
        let (xy, xz, yz) = (x * y, x * z, y * z);
        let (wx, wy, wz) = (w * x, w * y, w * z);
        Self([
            [1.0 - 2.0 * (yy + zz), 2.0 * (xy - wz), 2.0 * (xz + wy)],
            [2.0 * (xy + wz), 1.0 - 2.0 * (xx + zz), 2.0 * (yz - wx)],
            [2.0 * (xz - wy), 2.0 * (yz + wx), 1.0 - 2.0 * (xx + yy)],
        ])
    }

    #[inline]
    fn mul_vec(&self, v: [f32; 3]) -> [f32; 3] {
        let m = &self.0;
        [
            m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
            m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
            m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
        ]
    }
}

/// Precomputed affine transform for an animated part: `rot * p + shift`.
#[derive(Clone, Copy)]
struct PartXfMat {
    rot: Mat3,
    shift: [f32; 3],
}

impl PartXfMat {
    #[inline]
    fn from_local(xf: LocalXf) -> Self {
        let rot = Mat3::from_quat(xf.rot);
        let rp = rot.mul_vec(xf.pivot);
        Self {
            rot,
            shift: [
                xf.pivot[0] + xf.offset[0] - rp[0],
                xf.pivot[1] + xf.offset[1] - rp[1],
                xf.pivot[2] + xf.offset[2] - rp[2],
            ],
        }
    }
}

/// Screen-space inclusive dirty rectangle in supersampled buffer coordinates.
#[derive(Clone, Copy)]
struct DirtyRect {
    min_x: u32,
    min_y: u32,
    max_x: u32,
    max_y: u32,
}

impl DirtyRect {
    const EMPTY: Self = Self {
        min_x: u32::MAX,
        min_y: u32::MAX,
        max_x: 0,
        max_y: 0,
    };

    #[inline]
    fn is_empty(self) -> bool {
        self.min_x > self.max_x || self.min_y > self.max_y
    }

    #[inline]
    fn include(&mut self, x0: u32, y0: u32, x1: u32, y1: u32) {
        self.min_x = self.min_x.min(x0);
        self.min_y = self.min_y.min(y0);
        self.max_x = self.max_x.max(x1);
        self.max_y = self.max_y.max(y1);
    }
}

/// Compact pre-sorted render triangle with per-triangle emission flag.
#[derive(Clone, Copy)]
struct RenderTri {
    v: [u32; 3],
    mat: u16,
    has_emit: bool,
}

/// Conservatively checks whether any texel inside a triangle's bilinear-padded UV bbox has
/// a non-zero emission mask. Computed once when loading the model.
fn tri_uv_has_emit(verts: &[super::mesh::Vertex], v: [u32; 3], tex: &Texture) -> bool {
    let w = tex.w as usize;
    let h = tex.h as usize;
    if w == 0 || h == 0 || tex.texels.len() < w * h {
        return false;
    }
    let u0 = verts[v[0] as usize].uv[0];
    let u1 = verts[v[1] as usize].uv[0];
    let u2 = verts[v[2] as usize].uv[0];
    let v0 = verts[v[0] as usize].uv[1];
    let v1 = verts[v[1] as usize].uv[1];
    let v2 = verts[v[2] as usize].uv[1];

    let max_x = (w - 1) as i32;
    let max_y = (h - 1) as i32;
    let x0 = ((u0.min(u1).min(u2) - 0.5).floor() as i32 - 1).clamp(0, max_x) as usize;
    let x1 = ((u0.max(u1).max(u2) - 0.5).ceil() as i32 + 1).clamp(0, max_x) as usize;
    let y0 = ((v0.min(v1).min(v2) - 0.5).floor() as i32 - 1).clamp(0, max_y) as usize;
    let y1 = ((v0.max(v1).max(v2) - 0.5).ceil() as i32 + 1).clamp(0, max_y) as usize;

    for y in y0..=y1 {
        let row = y * w;
        for x in x0..=x1 {
            if tex.texels[row + x][3] != 0 {
                return true;
            }
        }
    }
    false
}

/// The controller model with its textures (~16 MB decoded) and per-vertex part table.
struct Model {
    ds4: bool,
    mesh: Mesh,
    textures: Vec<Texture>,
    render_tris: Vec<RenderTri>,
    /// Index into `mesh.parts`, or `u8::MAX` for static body vertices.
    part_of_vert: Vec<u8>,
}

/// Flat and motion views share each decoded model until the last renderer releases it.
static MODELS: [Mutex<Weak<Model>>; 2] = [const { Mutex::new(Weak::new()) }; 2];

fn shared_model(ds4: bool) -> Arc<Model> {
    let mut slot = MODELS[ds4 as usize].lock().unwrap_or_else(|e| e.into_inner());
    if let Some(model) = slot.upgrade() {
        return model;
    }
    // The bundled scanned model; the procedural one only if the asset ever fails to parse.
    let (mesh, textures) = super::model::load(ds4)
        .unwrap_or_else(|| (build_dualsense(), vec![paint_top(), paint_bottom()]));
    let tex_has_emit: Vec<bool> = textures.iter().map(Texture::has_emission).collect();
    let mut render_tris: Vec<RenderTri> = mesh
        .tris
        .iter()
        .map(|t| {
            let mat = mesh.materials[t.mat as usize];
            let has_emit = match mat.albedo {
                Albedo::Tex(k) if tex_has_emit[k as usize] => {
                    tri_uv_has_emit(&mesh.verts, t.v, &textures[k as usize])
                }
                _ => false,
            };
            RenderTri {
                v: t.v,
                mat: t.mat,
                has_emit,
            }
        })
        .collect();
    // Batch by (material, has_emit) for texture cache locality and predictable branch dispatch.
    render_tris.sort_by_key(|t| (t.mat, t.has_emit));

    let mut part_of_vert = vec![u8::MAX; mesh.verts.len()];
    for (pi, p) in mesh.parts.iter().enumerate() {
        if let Ok(idx) = u8::try_from(pi) {
            for vi in p.verts.clone() {
                if let Some(slot) = part_of_vert.get_mut(vi as usize) {
                    *slot = idx;
                }
            }
        }
    }
    let model = Arc::new(Model {
        ds4,
        mesh,
        textures,
        render_tris,
        part_of_vert,
    });
    *slot = Arc::downgrade(&model);
    model
}

/// Maximum number of horizontal bands rasterized in parallel on multi-core CPUs.
const MAX_RASTER_BANDS: usize = 4;

/// Surviving triangle binned into a horizontal screen band.
#[derive(Clone, Copy)]
struct BinnedTri {
    tri_idx: u32,
    area: f32,
    min_x: i16,
    max_x: i16,
    min_y: i16,
    max_y: i16,
}

pub struct Renderer {
    model: Option<Arc<Model>>,
    screen: Vec<ScreenVert>,
    part_state: Vec<(Option<PartXfMat>, f32)>,
    bins: [Vec<BinnedTri>; MAX_RASTER_BANDS],
    num_bands: usize,
    color: Vec<[u8; 4]>,
    depth: Vec<f32>,
    buf_dims: (u32, u32),
    prev_dirty: DirtyRect,
}

impl Default for Renderer {
    fn default() -> Self {
        Self::new()
    }
}

impl Renderer {
    pub fn new() -> Self {
        let num_bands = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .clamp(1, MAX_RASTER_BANDS);
        Self {
            model: None,
            screen: Vec::new(),
            part_state: Vec::new(),
            bins: std::array::from_fn(|_| Vec::new()),
            num_bands,
            color: Vec::new(),
            depth: Vec::new(),
            buf_dims: (0, 0),
            prev_dirty: DirtyRect::EMPTY,
        }
    }

    /// Renders a `width × height` straight-alpha RGBA frame, supersampled `ss × ss`.
    #[cfg(test)]
    pub fn render(&mut self, pose: &Pose, width: u32, height: u32, ss: u32) -> Vec<u8> {
        self.frame::<false>(pose, width, height, ss)
    }

    /// Render directly in GPUI sprite order.
    pub fn render_bgra(&mut self, pose: &Pose, width: u32, height: u32, ss: u32) -> Vec<u8> {
        self.frame::<true>(pose, width, height, ss)
    }

    fn frame<const BGRA: bool>(&mut self, pose: &Pose, width: u32, height: u32, ss: u32) -> Vec<u8> {
        let ss = ss.clamp(1, 4);
        let (w, h) = (width.max(1) * ss, height.max(1) * ss);
        let dirty = self.draw(pose, w, h);
        if pose.ds4 && pose.touch.iter().any(|p| p.active) {
            self.draw_contacts(pose, w, h);
        }
        downsample::<BGRA>(&self.color, w, h, ss, dirty)
    }

    fn draw_contacts(&mut self, pose: &Pose, w: u32, h: u32) {
        let cam = Camera::new(w as f32, h as f32);
        let q = pose.orientation.normalized();
        let [r, g, b] = pose.glow_rgb.map(|v| v as u8);
        for tp in pose.touch.iter().filter(|p| p.active) {
            // DS4 usable touch surface in model millimetres, inset by the marker radius.
            let x = (tp.x.min(1919) as f32 / 1919. - 0.5) * 49.;
            let z = -34. + tp.y.min(1079) as f32 / 1079. * 20.;
            let Some([cx, cy, iw]) = cam.project(q.rotate([x, 15., z])) else { continue };
            let radius = 2.6 * cam.focal * iw;
            for py in (cy - radius) as u32..=((cy + radius) as u32).min(h - 1) {
                for px in (cx - radius) as u32..=((cx + radius) as u32).min(w - 1) {
                    let i = (py * w + px) as usize;
                    let d2 = (px as f32 + 0.5 - cx).powi(2) + (py as f32 + 0.5 - cy).powi(2);
                    // Keep contacts behind occluding geometry when the pad rotates away.
                    if d2 <= radius * radius && self.depth[i] > 0. && self.depth[i] <= iw * 1.006 {
                        self.color[i] = if d2 < 0.56 * radius * radius { [r, g, b, 255] } else { [255; 4] };
                    }
                }
            }
        }
    }

    fn draw(&mut self, pose: &Pose, w: u32, h: u32) -> DirtyRect {
        let n = (w * h) as usize;
        if self.buf_dims != (w, h) || self.color.len() != n {
            self.color.clear();
            self.color.resize(n, [0; 4]);
            self.depth.clear();
            self.depth.resize(n, 0.0);
            self.buf_dims = (w, h);
        } else if !self.prev_dirty.is_empty() {
            // Only clear the region touched by the previous frame (~20% of the viewport).
            let x0 = self.prev_dirty.min_x as usize;
            let x1 = (self.prev_dirty.max_x as usize).min(w as usize - 1);
            let y0 = self.prev_dirty.min_y as usize;
            let y1 = (self.prev_dirty.max_y as usize).min(h as usize - 1);
            let w_usize = w as usize;
            for py in y0..=y1 {
                let start = py * w_usize + x0;
                let end = py * w_usize + x1 + 1;
                self.color[start..end].fill([0; 4]);
                self.depth[start..end].fill(0.0);
            }
        }

        let cam = Camera::new(w as f32, h as f32);
        let q = pose.orientation.normalized();
        // Rotate camera and studio lights into controller-local space once per frame so static
        // body vertices need zero quaternion rotations.
        let q_inv = Quat {
            w: q.w,
            x: -q.x,
            y: -q.y,
            z: -q.z,
        };
        let key_w = normalize(KEY_DIR);
        let fill_w = normalize(FILL_DIR);
        let cam_pos_l = q_inv.rotate(cam.pos);
        let cam_right_l = q_inv.rotate(cam.right);
        let cam_up_l = q_inv.rotate(cam.up);
        let cam_back_l = q_inv.rotate(cam.back);
        let key_l = q_inv.rotate(key_w);
        let fill_l = q_inv.rotate(fill_w);
        let bounce_l = q_inv.rotate([0.0, -1.0, 0.0]);
        let focal_right = [
            cam_right_l[0] * cam.focal,
            cam_right_l[1] * cam.focal,
            cam_right_l[2] * cam.focal,
        ];
        let focal_up = [
            cam_up_l[0] * cam.focal,
            cam_up_l[1] * cam.focal,
            cam_up_l[2] * cam.focal,
        ];

        if self.model.as_ref().is_none_or(|m| m.ds4 != pose.ds4) {
            self.model = Some(shared_model(pose.ds4));
        }
        let model = self.model.as_ref().unwrap();

        // Compute per-part local transforms & glow once for the ~18 animated parts.
        self.part_state.clear();
        for p in &model.mesh.parts {
            let xf = part_xf(p.kind, p.pivot, pose).map(PartXfMat::from_local);
            let glow = part_glow(p.kind, pose) * GLOW_MIX;
            self.part_state.push((xf, glow));
        }

        let nv = model.mesh.verts.len();
        self.screen.resize(nv, ScreenVert::default());
        let part_of_vert = &model.part_of_vert;
        let part_state = &self.part_state;
        let mut vert_min_y = f32::INFINITY;
        let mut vert_max_y = f32::NEG_INFINITY;

        let (ambient, key_strength, rim_strength) = if pose.is_dark {
            (AMBIENT_DARK, KEY_DARK, RIM_STRENGTH_DARK)
        } else {
            (AMBIENT_LIGHT, KEY_LIGHT, RIM_STRENGTH_LIGHT)
        };
        let luts = color_luts();
        let lighting = LightingParams::for_pose(pose);

        for (i, v) in model.mesh.verts.iter().enumerate() {
            let pi = part_of_vert[i];
            let (pos, nrm, glow) = if pi == u8::MAX {
                (v.pos, v.normal, 0.0)
            } else {
                let (xf, g) = part_state[pi as usize];
                match xf {
                    Some(m) => {
                        let r = m.rot.mul_vec(v.pos);
                        (
                            [r[0] + m.shift[0], r[1] + m.shift[1], r[2] + m.shift[2]],
                            m.rot.mul_vec(v.normal),
                            g,
                        )
                    }
                    None => (v.pos, v.normal, g),
                }
            };

            let dx = pos[0] - cam_pos_l[0];
            let dy = pos[1] - cam_pos_l[1];
            let dz = pos[2] - cam_pos_l[2];
            let depth = -(dx * cam_back_l[0] + dy * cam_back_l[1] + dz * cam_back_l[2]);
            if depth < 1.0 {
                self.screen[i] = ScreenVert::default();
                continue;
            }
            let iw = 1.0 / depth;
            let sx = cam.cx + (dx * focal_right[0] + dy * focal_right[1] + dz * focal_right[2]) * iw;
            let sy = cam.cy - (dx * focal_up[0] + dy * focal_up[1] + dz * focal_up[2]) * iw;
            if sy < vert_min_y {
                vert_min_y = sy;
            }
            if sy > vert_max_y {
                vert_max_y = sy;
            }

            let vlen_sq = dx * dx + dy * dy + dz * dz;
            let inv_vlen = if vlen_sq > 1e-24 {
                1.0 / vlen_sq.sqrt()
            } else {
                0.0
            };
            let vx = -dx * inv_vlen;
            let vy = -dy * inv_vlen;
            let vz = -dz * inv_vlen;

            let ndl = (nrm[0] * key_l[0] + nrm[1] * key_l[1] + nrm[2] * key_l[2]).max(0.0);
            let ndf = (nrm[0] * fill_l[0] + nrm[1] * fill_l[1] + nrm[2] * fill_l[2]).max(0.0);
            let ndb = (nrm[0] * bounce_l[0] + nrm[1] * bounce_l[1] + nrm[2] * bounce_l[2]).max(0.0);
            let diff_k = key_strength * ndl;
            let diff_f = ambient + FILL * ndf + BOUNCE * ndb;

            let spec = if ndl > 0.0 {
                let hx = key_l[0] + vx;
                let hy = key_l[1] + vy;
                let hz = key_l[2] + vz;
                let hlen_sq = hx * hx + hy * hy + hz * hz;
                let ndh = if hlen_sq > 1e-24 {
                    (nrm[0] * hx + nrm[1] * hy + nrm[2] * hz) / hlen_sq.sqrt()
                } else {
                    0.0
                };
                if ndh > 0.0 {
                    ndh.powi(SHININESS)
                } else {
                    0.0
                }
            } else {
                0.0
            };
            let ndv = (nrm[0] * vx + nrm[1] * vy + nrm[2] * vz).min(1.0).max(0.0);
            let om = 1.0 - ndv;
            let rim = (om * om * om) * rim_strength;

            self.screen[i] = ScreenVert {
                x: sx,
                y: sy,
                iw,
                uw: v.uv[0] * iw,
                vw: v.uv[1] * iw,
                diff_k,
                diff_f,
                spec,
                rim,
                glow,
            };
        }

        let lightbar_lin = pose.lightbar.map(|c| {
            [
                srgb_to_linear_scalar(c[0].clamp(0.0, 1.0)),
                srgb_to_linear_scalar(c[1].clamp(0.0, 1.0)),
                srgb_to_linear_scalar(c[2].clamp(0.0, 1.0)),
            ]
        });
        let glow_lin = [
            srgb_to_linear_scalar((pose.glow_rgb[0] * (1.0 / 255.0)).clamp(0.0, 1.0)),
            srgb_to_linear_scalar((pose.glow_rgb[1] * (1.0 / 255.0)).clamp(0.0, 1.0)),
            srgb_to_linear_scalar((pose.glow_rgb[2] * (1.0 / 255.0)).clamp(0.0, 1.0)),
        ];
        let w_max = w as f32 - 1.0;
        let h_max = h as f32 - 1.0;
        let mut dirty = DirtyRect::EMPTY;
        let screen = &self.screen;
        let materials = &model.mesh.materials;
        let textures = &model.textures;
        let render_tris = &model.render_tris;

        if !vert_min_y.is_finite() || !vert_max_y.is_finite() {
            self.prev_dirty = DirtyRect::EMPTY;
            return DirtyRect::EMPTY;
        }
        let y_top = (vert_min_y - 0.5).ceil().max(0.0) as i32;
        let y_bot = (vert_max_y - 0.5).floor().min(h_max) as i32;
        if y_top > y_bot {
            self.prev_dirty = DirtyRect::EMPTY;
            return DirtyRect::EMPTY;
        }
        let span_h = (y_bot - y_top + 1) as usize;
        let active_bands = if self.num_bands > 1 && n >= 200_000 && span_h >= 64 {
            self.num_bands
        } else {
            1
        };

        if active_bands == 1 {
            for t in render_tris {
                let [a, b, c] = t.v;
                let sa = screen[a as usize];
                let sb = screen[b as usize];
                let sc = screen[c as usize];
                if sa.iw == 0.0 || sb.iw == 0.0 || sc.iw == 0.0 {
                    continue;
                }
                let area = edge(sa.x, sa.y, sb.x, sb.y, sc.x, sc.y);
                if area >= -1e-6 {
                    continue;
                }
                let min_x = (sa.x.min(sb.x).min(sc.x) - 0.5).ceil().max(0.0) as i32;
                let max_x = (sa.x.max(sb.x).max(sc.x) - 0.5).floor().min(w_max) as i32;
                if min_x > max_x {
                    continue;
                }
                let min_y = (sa.y.min(sb.y).min(sc.y) - 0.5).ceil().max(0.0) as i32;
                let max_y = (sa.y.max(sb.y).max(sc.y) - 0.5).floor().min(h_max) as i32;
                if min_y > max_y {
                    continue;
                }
                dirty.include(min_x as u32, min_y as u32, max_x as u32, max_y as u32);
                dispatch_tri(
                    &mut self.color,
                    &mut self.depth,
                    w,
                    h,
                    0,
                    [sa, sb, sc],
                    area,
                    (min_x, max_x, min_y, max_y),
                    materials[t.mat as usize],
                    t.has_emit,
                    textures,
                    lightbar_lin,
                    glow_lin,
                    luts,
                    lighting,
                );
            }
            self.prev_dirty = dirty;
            return dirty;
        }

        // Parallel horizontal-band rasterization: bin surviving triangles into disjoint strips
        // covering the controller's active Y span so every worker gets balanced, lock-free work.
        let band_h = span_h.div_ceil(active_bands);
        for bin in &mut self.bins[..active_bands] {
            bin.clear();
        }
        for (ti, t) in render_tris.iter().enumerate() {
            let [a, b, c] = t.v;
            let sa = screen[a as usize];
            let sb = screen[b as usize];
            let sc = screen[c as usize];
            if sa.iw == 0.0 || sb.iw == 0.0 || sc.iw == 0.0 {
                continue;
            }
            let area = edge(sa.x, sa.y, sb.x, sb.y, sc.x, sc.y);
            if area >= -1e-6 {
                continue;
            }
            let min_x = (sa.x.min(sb.x).min(sc.x) - 0.5).ceil().max(0.0) as i32;
            let max_x = (sa.x.max(sb.x).max(sc.x) - 0.5).floor().min(w_max) as i32;
            if min_x > max_x {
                continue;
            }
            let min_y = (sa.y.min(sb.y).min(sc.y) - 0.5).ceil().max(y_top as f32) as i32;
            let max_y = (sa.y.max(sb.y).max(sc.y) - 0.5).floor().min(y_bot as f32) as i32;
            if min_y > max_y {
                continue;
            }
            dirty.include(min_x as u32, min_y as u32, max_x as u32, max_y as u32);
            let b0 = (((min_y - y_top) as usize) / band_h).min(active_bands - 1);
            let b1 = (((max_y - y_top) as usize) / band_h).min(active_bands - 1);
            for b in b0..=b1 {
                let by0 = y_top + (b * band_h) as i32;
                let by1 = (by0 + band_h as i32 - 1).min(y_bot);
                self.bins[b].push(BinnedTri {
                    tri_idx: ti as u32,
                    area,
                    min_x: min_x as i16,
                    max_x: max_x as i16,
                    min_y: min_y.max(by0) as i16,
                    max_y: max_y.min(by1) as i16,
                });
            }
        }

        if !dirty.is_empty() {
            let w_usize = w as usize;
            let active_start = y_top as usize * w_usize;
            let active_end = (y_bot as usize + 1) * w_usize;
            let color_active = &mut self.color[active_start..active_end];
            let depth_active = &mut self.depth[active_start..active_end];
            let bins = &self.bins[..active_bands];

            std::thread::scope(|s| {
                let mut c_rest = color_active;
                let mut d_rest = depth_active;
                for (b, bin) in bins.iter().enumerate() {
                    let y_offset = y_top + (b * band_h) as i32;
                    let rows_in_band = (y_bot + 1 - y_offset).min(band_h as i32).max(0) as u32;
                    let take = (rows_in_band as usize * w_usize).min(c_rest.len());
                    let (c_slice, c_next) = c_rest.split_at_mut(take);
                    let (d_slice, d_next) = d_rest.split_at_mut(take);
                    c_rest = c_next;
                    d_rest = d_next;

                    let mut work = move || {
                        for bt in bin {
                            let t = render_tris[bt.tri_idx as usize];
                            let [a, b_i, c_i] = t.v;
                            dispatch_tri(
                                c_slice,
                                d_slice,
                                w,
                                rows_in_band,
                                y_offset,
                                [
                                    screen[a as usize],
                                    screen[b_i as usize],
                                    screen[c_i as usize],
                                ],
                                bt.area,
                                (
                                    bt.min_x as i32,
                                    bt.max_x as i32,
                                    bt.min_y as i32,
                                    bt.max_y as i32,
                                ),
                                materials[t.mat as usize],
                                t.has_emit,
                                textures,
                                lightbar_lin,
                                glow_lin,
                                luts,
                                lighting,
                            );
                        }
                    };
                    if b + 1 == active_bands {
                        // Run the last band on the calling thread to avoid spawning an extra worker.
                        work();
                    } else {
                        s.spawn(work);
                    }
                }
            });
        }

        self.prev_dirty = dirty;
        dirty
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn dispatch_tri(
    color: &mut [[u8; 4]],
    depth: &mut [f32],
    w: u32,
    band_h: u32,
    y_offset: i32,
    v: [ScreenVert; 3],
    area: f32,
    bbox: (i32, i32, i32, i32),
    mat: super::mesh::Material,
    tri_has_emit: bool,
    textures: &[Texture],
    lightbar_lin: Option<[f32; 3]>,
    glow_lin: [f32; 3],
    luts: &ColorLuts,
    lighting: LightingParams,
) {
    let has_glow = v[0].glow != 0.0 || v[1].glow != 0.0 || v[2].glow != 0.0;
    match mat.albedo {
        Albedo::Tex(k) => {
            let tex = &textures[k as usize];
            let has_emit = tri_has_emit && lightbar_lin.is_some();
            match (has_emit, has_glow) {
                (false, false) => raster_tri_tex::<false, false>(
                    color, depth, w, band_h, y_offset, v, area, bbox, tex, mat.spec, lightbar_lin,
                    glow_lin, luts, lighting,
                ),
                (true, false) => raster_tri_tex::<true, false>(
                    color, depth, w, band_h, y_offset, v, area, bbox, tex, mat.spec, lightbar_lin,
                    glow_lin, luts, lighting,
                ),
                (false, true) => raster_tri_tex::<false, true>(
                    color, depth, w, band_h, y_offset, v, area, bbox, tex, mat.spec, lightbar_lin,
                    glow_lin, luts, lighting,
                ),
                (true, true) => raster_tri_tex::<true, true>(
                    color, depth, w, band_h, y_offset, v, area, bbox, tex, mat.spec, lightbar_lin,
                    glow_lin, luts, lighting,
                ),
            }
        }
        Albedo::Solid(c) => {
            let c_lin = [
                srgb_to_linear_scalar(c[0].clamp(0.0, 1.0)),
                srgb_to_linear_scalar(c[1].clamp(0.0, 1.0)),
                srgb_to_linear_scalar(c[2].clamp(0.0, 1.0)),
            ];
            if has_glow {
                raster_tri_solid::<true>(
                    color, depth, w, band_h, y_offset, v, area, bbox, c_lin, mat.spec, glow_lin,
                    luts, lighting,
                );
            } else {
                raster_tri_solid::<false>(
                    color, depth, w, band_h, y_offset, v, area, bbox, c_lin, mat.spec, glow_lin,
                    luts, lighting,
                );
            }
        }
    }
}

#[inline(always)]
fn edge(ax: f32, ay: f32, bx: f32, by: f32, px: f32, py: f32) -> f32 {
    (bx - ax) * (py - ay) - (by - ay) * (px - ax)
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn shade_tex_pixel<const HAS_EMIT: bool, const HAS_GLOW: bool>(
    v: &[ScreenVert; 3],
    b0: f32,
    b1: f32,
    iw: f32,
    tex: &Texture,
    mat_spec: f32,
    lightbar_lin: Option<[f32; 3]>,
    glow_lin: [f32; 3],
    luts: &ColorLuts,
    lighting: LightingParams,
) -> [u8; 4] {
    let diff_k = v[2].diff_k + b0 * (v[0].diff_k - v[2].diff_k) + b1 * (v[1].diff_k - v[2].diff_k);
    let diff_f = v[2].diff_f + b0 * (v[0].diff_f - v[2].diff_f) + b1 * (v[1].diff_f - v[2].diff_f);
    let spec = (v[2].spec + b0 * (v[0].spec - v[2].spec) + b1 * (v[1].spec - v[2].spec)) * mat_spec;
    let rim = v[2].rim + b0 * (v[0].rim - v[2].rim) + b1 * (v[1].rim - v[2].rim);
    let inv = 1.0 / iw;
    let u = (v[2].uw + b0 * (v[0].uw - v[2].uw) + b1 * (v[1].uw - v[2].uw)) * inv;
    let vv = (v[2].vw + b0 * (v[0].vw - v[2].vw) + b1 * (v[1].vw - v[2].vw)) * inv;

    let (sr, sg, sb, emit_u8) = if HAS_EMIT {
        let s = tex.sample(u, vv);
        (s[0], s[1], s[2], s[3])
    } else {
        let s = tex.sample_rgb(u, vv);
        (s[0], s[1], s[2], 0)
    };
    let ar = luts.to_lin[sr as usize];
    let ag = luts.to_lin[sg as usize];
    let ab = luts.to_lin[sb as usize];

    let mut r = ar * (diff_k * lighting.key[0] + diff_f * lighting.fill[0])
        + spec * lighting.key[0]
        + rim * lighting.rim_rgb[0];
    let mut g = ag * (diff_k * lighting.key[1] + diff_f * lighting.fill[1])
        + spec * lighting.key[1]
        + rim * lighting.rim_rgb[1];
    let mut b = ab * (diff_k * lighting.key[2] + diff_f * lighting.fill[2])
        + spec * lighting.key[2]
        + rim * lighting.rim_rgb[2];

    if HAS_EMIT && emit_u8 > 0 {
        if let Some(tint_lin) = lightbar_lin {
            let emit = emit_u8 as f32 * (1.0 / 255.0);
            let one_minus_e = 1.0 - emit;
            let d_scale = 0.85 + 0.25 * (diff_k + diff_f);
            let e_boost = 0.14 * emit * emit;
            r = r * one_minus_e + (tint_lin[0] * d_scale + e_boost) * emit;
            g = g * one_minus_e + (tint_lin[1] * d_scale + e_boost) * emit;
            b = b * one_minus_e + (tint_lin[2] * d_scale + e_boost) * emit;
        }
    }

    if HAS_GLOW {
        let gw = v[2].glow + b0 * (v[0].glow - v[2].glow) + b1 * (v[1].glow - v[2].glow);
        if gw > 0.0 {
            let gd = 0.55 + 0.35 * (diff_k + diff_f);
            r += (glow_lin[0] * gd - r) * gw;
            g += (glow_lin[1] * gd - g) * gw;
            b += (glow_lin[2] * gd - b) * gw;
        }
    }

    [
        encode_srgb(luts, r),
        encode_srgb(luts, g),
        encode_srgb(luts, b),
        255,
    ]
}

#[allow(clippy::too_many_arguments)]
fn raster_tri_tex<const HAS_EMIT: bool, const HAS_GLOW: bool>(
    color: &mut [[u8; 4]],
    depth: &mut [f32],
    w: u32,
    band_h: u32,
    y_offset: i32,
    v: [ScreenVert; 3],
    area: f32,
    bbox: (i32, i32, i32, i32),
    tex: &Texture,
    mat_spec: f32,
    lightbar_lin: Option<[f32; 3]>,
    glow_lin: [f32; 3],
    luts: &ColorLuts,
    lighting: LightingParams,
) {
    let (min_x, max_x, min_y, max_y) = bbox;
    let w_usize = w as usize;
    let total = w_usize * band_h as usize;
    debug_assert!(color.len() >= total && depth.len() >= total);
    debug_assert!(
        min_x >= 0
            && max_x < w as i32
            && min_y >= y_offset
            && max_y < y_offset + band_h as i32
    );
    if color.len() < total || depth.len() < total {
        return;
    }

    let (fx0, fy0) = (min_x as f32 + 0.5, min_y as f32 + 0.5);

    // Fast path for 1×1 micro-triangles (very common on dense scanned meshes):
    // test the single pixel without dividing by `area` or setting up edge gradients.
    if min_x == max_x && min_y == max_y {
        let e0 = edge(v[1].x, v[1].y, v[2].x, v[2].y, fx0, fy0);
        if e0 > 0.0 {
            return;
        }
        let e1 = edge(v[2].x, v[2].y, v[0].x, v[0].y, fx0, fy0);
        if e1 > 0.0 || (e0 + e1) < area {
            return;
        }
        let inv_area = 1.0 / area;
        let b0 = e0 * inv_area;
        let b1 = e1 * inv_area;
        let iw = v[2].iw + b0 * (v[0].iw - v[2].iw) + b1 * (v[1].iw - v[2].iw);
        let idx = (min_y - y_offset) as usize * w_usize + min_x as usize;
        // SAFETY: min_x < w, 0 <= min_y - y_offset < band_h, and color/depth len >= w * band_h.
        unsafe {
            let d_slot = depth.get_unchecked_mut(idx);
            if iw > *d_slot {
                *d_slot = iw;
                *color.get_unchecked_mut(idx) = shade_tex_pixel::<HAS_EMIT, HAS_GLOW>(
                    &v,
                    b0,
                    b1,
                    iw,
                    tex,
                    mat_spec,
                    lightbar_lin,
                    glow_lin,
                    luts,
                    lighting,
                );
            }
        }
        return;
    }

    let inv_area = 1.0 / area;
    let db0dx = -(v[2].y - v[1].y) * inv_area;
    let db0dy = (v[2].x - v[1].x) * inv_area;
    let db1dx = -(v[0].y - v[2].y) * inv_area;
    let db1dy = (v[0].x - v[2].x) * inv_area;
    let mut b0_row = edge(v[1].x, v[1].y, v[2].x, v[2].y, fx0, fy0) * inv_area;
    let mut b1_row = edge(v[2].x, v[2].y, v[0].x, v[0].y, fx0, fy0) * inv_area;

    let iw2 = v[2].iw;
    let diw0 = v[0].iw - iw2;
    let diw1 = v[1].iw - iw2;
    let diw_dx = db0dx * diw0 + db1dx * diw1;
    let diw_dy = db0dy * diw0 + db1dy * diw1;
    let mut iw_row = iw2 + b0_row * diw0 + b1_row * diw1;

    let y_end = max_y + 1;
    let x_end = max_x + 1;
    for py in min_y..y_end {
        let row = (py - y_offset) as usize * w_usize;
        let mut b0 = b0_row;
        let mut b1 = b1_row;
        let mut iw = iw_row;
        b0_row += db0dy;
        b1_row += db1dy;
        iw_row += diw_dy;

        let mut entered = false;
        for px in min_x..x_end {
            let b2 = 1.0 - b0 - b1;
            if b0 >= 0.0 && b1 >= 0.0 && b2 >= 0.0 {
                entered = true;
                let idx = row + px as usize;
                // SAFETY: 0 <= px < w, 0 <= py - y_offset < band_h, and buffer lens >= w * band_h.
                unsafe {
                    let d_slot = depth.get_unchecked_mut(idx);
                    if iw > *d_slot {
                        *d_slot = iw;
                        *color.get_unchecked_mut(idx) = shade_tex_pixel::<HAS_EMIT, HAS_GLOW>(
                            &v,
                            b0,
                            b1,
                            iw,
                            tex,
                            mat_spec,
                            lightbar_lin,
                            glow_lin,
                            luts,
                            lighting,
                        );
                    }
                }
            } else if entered {
                break;
            }
            b0 += db0dx;
            b1 += db1dx;
            iw += diw_dx;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn raster_tri_solid<const HAS_GLOW: bool>(
    color: &mut [[u8; 4]],
    depth: &mut [f32],
    w: u32,
    band_h: u32,
    y_offset: i32,
    v: [ScreenVert; 3],
    area: f32,
    bbox: (i32, i32, i32, i32),
    alb_lin: [f32; 3],
    mat_spec: f32,
    glow_lin: [f32; 3],
    luts: &ColorLuts,
    lighting: LightingParams,
) {
    let (min_x, max_x, min_y, max_y) = bbox;
    let w_usize = w as usize;
    let total = w_usize * band_h as usize;
    if color.len() < total || depth.len() < total {
        return;
    }

    let inv_area = 1.0 / area;
    let db0dx = -(v[2].y - v[1].y) * inv_area;
    let db0dy = (v[2].x - v[1].x) * inv_area;
    let db1dx = -(v[0].y - v[2].y) * inv_area;
    let db1dy = (v[0].x - v[2].x) * inv_area;
    let (fx0, fy0) = (min_x as f32 + 0.5, min_y as f32 + 0.5);
    let mut b0_row = edge(v[1].x, v[1].y, v[2].x, v[2].y, fx0, fy0) * inv_area;
    let mut b1_row = edge(v[2].x, v[2].y, v[0].x, v[0].y, fx0, fy0) * inv_area;

    let iw2 = v[2].iw;
    let diw0 = v[0].iw - iw2;
    let diw1 = v[1].iw - iw2;
    let diw_dx = db0dx * diw0 + db1dx * diw1;
    let diw_dy = db0dy * diw0 + db1dy * diw1;
    let mut iw_row = iw2 + b0_row * diw0 + b1_row * diw1;

    let y_end = max_y + 1;
    let x_end = max_x + 1;
    for py in min_y..y_end {
        let row = (py - y_offset) as usize * w_usize;
        let mut b0 = b0_row;
        let mut b1 = b1_row;
        let mut iw = iw_row;
        b0_row += db0dy;
        b1_row += db1dy;
        iw_row += diw_dy;

        let mut entered = false;
        for px in min_x..x_end {
            let b2 = 1.0 - b0 - b1;
            if b0 >= 0.0 && b1 >= 0.0 && b2 >= 0.0 {
                entered = true;
                let idx = row + px as usize;
                // SAFETY: 0 <= px < w, 0 <= py - y_offset < band_h, and buffer lens >= w * band_h.
                unsafe {
                    let d_slot = depth.get_unchecked_mut(idx);
                    if iw > *d_slot {
                        *d_slot = iw;
                        let diff_k = v[2].diff_k
                            + b0 * (v[0].diff_k - v[2].diff_k)
                            + b1 * (v[1].diff_k - v[2].diff_k);
                        let diff_f = v[2].diff_f
                            + b0 * (v[0].diff_f - v[2].diff_f)
                            + b1 * (v[1].diff_f - v[2].diff_f);
                        let spec = (v[2].spec
                            + b0 * (v[0].spec - v[2].spec)
                            + b1 * (v[1].spec - v[2].spec))
                            * mat_spec;
                        let rim =
                            v[2].rim + b0 * (v[0].rim - v[2].rim) + b1 * (v[1].rim - v[2].rim);
                        let mut r = alb_lin[0] * (diff_k * lighting.key[0] + diff_f * lighting.fill[0])
                            + spec * lighting.key[0]
                            + rim * lighting.rim_rgb[0];
                        let mut g = alb_lin[1] * (diff_k * lighting.key[1] + diff_f * lighting.fill[1])
                            + spec * lighting.key[1]
                            + rim * lighting.rim_rgb[1];
                        let mut b = alb_lin[2] * (diff_k * lighting.key[2] + diff_f * lighting.fill[2])
                            + spec * lighting.key[2]
                            + rim * lighting.rim_rgb[2];
                        if HAS_GLOW {
                            let gw = v[2].glow
                                + b0 * (v[0].glow - v[2].glow)
                                + b1 * (v[1].glow - v[2].glow);
                            if gw > 0.0 {
                                let gd = 0.55 + 0.35 * (diff_k + diff_f);
                                r += (glow_lin[0] * gd - r) * gw;
                                g += (glow_lin[1] * gd - g) * gw;
                                b += (glow_lin[2] * gd - b) * gw;
                            }
                        }
                        *color.get_unchecked_mut(idx) = [
                            encode_srgb(luts, r),
                            encode_srgb(luts, g),
                            encode_srgb(luts, b),
                            255,
                        ];
                    }
                }
            } else if entered {
                break;
            }
            b0 += db0dx;
            b1 += db1dx;
            iw += diw_dx;
        }
    }
}

/// Box-filters `ss × ss` blocks into straight-alpha RGBA (or BGRA when `BGRA == true`) bytes,
/// restricting work to the non-empty `dirty` region of `src`.
fn downsample<const BGRA: bool>(
    src: &[[u8; 4]],
    w: u32,
    h: u32,
    ss: u32,
    dirty: DirtyRect,
) -> Vec<u8> {
    let ss_u = ss as usize;
    let w_u = w as usize;
    let (ow, oh) = (w_u / ss_u, h as usize / ss_u);
    let mut out = vec![0u8; ow * oh * 4];
    if dirty.is_empty() || ow == 0 || oh == 0 {
        return out;
    }

    let ox0 = (dirty.min_x as usize / ss_u).min(ow - 1);
    let ox1 = (dirty.max_x as usize / ss_u).min(ow - 1);
    let oy0 = (dirty.min_y as usize / ss_u).min(oh - 1);
    let oy1 = (dirty.max_y as usize / ss_u).min(oh - 1);

    if ss_u == 1 {
        for oy in oy0..=oy1 {
            let src_row = &src[oy * w_u + ox0..=oy * w_u + ox1];
            let dst_row = &mut out[(oy * ow + ox0) * 4..(oy * ow + ox1 + 1) * 4];
            for (p, dst) in src_row.iter().zip(dst_row.chunks_exact_mut(4)) {
                if p[3] != 0 {
                    if BGRA {
                        dst[0] = p[2];
                        dst[1] = p[1];
                        dst[2] = p[0];
                        dst[3] = p[3];
                    } else {
                        dst.copy_from_slice(p);
                    }
                }
            }
        }
        return out;
    }

    if ss_u == 2 {
        for oy in oy0..=oy1 {
            let r0 = (oy * 2) * w_u;
            let r1 = r0 + w_u;
            let out_row = oy * ow;
            for ox in ox0..=ox1 {
                let sx = ox * 2;
                let p0 = src[r0 + sx];
                let p1 = src[r0 + sx + 1];
                let p2 = src[r1 + sx];
                let p3 = src[r1 + sx + 1];
                let a0 = p0[3] as u32;
                let a1 = p1[3] as u32;
                let a2 = p2[3] as u32;
                let a3 = p3[3] as u32;
                let a_sum = a0 + a1 + a2 + a3;
                if a_sum == 0 {
                    continue;
                }
                let o = (out_row + ox) * 4;
                if a_sum == 1020 {
                    // Fast path: all 4 samples fully opaque — shift instead of dividing.
                    let r = ((p0[0] as u32 + p1[0] as u32 + p2[0] as u32 + p3[0] as u32) >> 2) as u8;
                    let g = ((p0[1] as u32 + p1[1] as u32 + p2[1] as u32 + p3[1] as u32) >> 2) as u8;
                    let b = ((p0[2] as u32 + p1[2] as u32 + p2[2] as u32 + p3[2] as u32) >> 2) as u8;
                    if BGRA {
                        out[o] = b;
                        out[o + 1] = g;
                        out[o + 2] = r;
                        out[o + 3] = 255;
                    } else {
                        out[o] = r;
                        out[o + 1] = g;
                        out[o + 2] = b;
                        out[o + 3] = 255;
                    }
                } else {
                    let r = ((p0[0] as u32 * a0 + p1[0] as u32 * a1 + p2[0] as u32 * a2 + p3[0] as u32 * a3) / a_sum) as u8;
                    let g = ((p0[1] as u32 * a0 + p1[1] as u32 * a1 + p2[1] as u32 * a2 + p3[1] as u32 * a3) / a_sum) as u8;
                    let b = ((p0[2] as u32 * a0 + p1[2] as u32 * a1 + p2[2] as u32 * a2 + p3[2] as u32 * a3) / a_sum) as u8;
                    let a = (a_sum >> 2) as u8;
                    if BGRA {
                        out[o] = b;
                        out[o + 1] = g;
                        out[o + 2] = r;
                        out[o + 3] = a;
                    } else {
                        out[o] = r;
                        out[o + 1] = g;
                        out[o + 2] = b;
                        out[o + 3] = a;
                    }
                }
            }
        }
        return out;
    }

    let n = (ss * ss) as u32;
    let full_a = 255 * n;
    for oy in oy0..=oy1 {
        let out_row = oy * ow;
        for ox in ox0..=ox1 {
            let mut a_sum = 0u32;
            let mut r_raw = 0u32;
            let mut g_raw = 0u32;
            let mut b_raw = 0u32;
            for sy in 0..ss_u {
                let row = (oy * ss_u + sy) * w_u + ox * ss_u;
                for sx in 0..ss_u {
                    let p = src[row + sx];
                    let a = p[3] as u32;
                    if a != 0 {
                        a_sum += a;
                        r_raw += p[0] as u32;
                        g_raw += p[1] as u32;
                        b_raw += p[2] as u32;
                    }
                }
            }
            if a_sum == 0 {
                continue;
            }
            let o = (out_row + ox) * 4;
            let (r, g, b, a) = if a_sum == full_a {
                ((r_raw / n) as u8, (g_raw / n) as u8, (b_raw / n) as u8, 255)
            } else if a_sum % 255 == 0 {
                // All samples are either 0 or 255 (always true for rasterized buffers).
                let k = a_sum / 255;
                ((r_raw / k) as u8, (g_raw / k) as u8, (b_raw / k) as u8, (a_sum / n) as u8)
            } else {
                let mut acc = [0u32; 3];
                for sy in 0..ss_u {
                    let row = (oy * ss_u + sy) * w_u + ox * ss_u;
                    for sx in 0..ss_u {
                        let p = src[row + sx];
                        let a = p[3] as u32;
                        acc[0] += p[0] as u32 * a;
                        acc[1] += p[1] as u32 * a;
                        acc[2] += p[2] as u32 * a;
                    }
                }
                (
                    (acc[0] / a_sum) as u8,
                    (acc[1] / a_sum) as u8,
                    (acc[2] / a_sum) as u8,
                    (a_sum / n) as u8,
                )
            };
            if BGRA {
                out[o] = b;
                out[o + 1] = g;
                out[o + 2] = r;
                out[o + 3] = a;
            } else {
                out[o] = r;
                out[o + 1] = g;
                out[o + 2] = b;
                out[o + 3] = a;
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
    fn switching_to_ds4_replaces_geometry_and_tracks_lightbar_and_controls() {
        let mut r = Renderer::new();
        let mut pose = Pose {
            orientation: face_on_orientation(),
            lightbar: Some([0., 1., 0.]),
            ..Default::default()
        };
        let ds5 = r.render(&pose, 420, 320, 1);
        pose.ds4 = true;
        let ds4 = r.render(&pose, 420, 320, 1);
        assert!(ds5 != ds4);
        assert!(coverage(&ds4) > 0.15);
        assert!(tinted(&ds4) > 20);
        pose.touch[0].active = true;
        assert!(r.render(&pose, 420, 320, 1) != ds4);
        pose.touch = Default::default();
        pose.buttons = DualSenseButtons::TOUCHPAD;
        assert!(r.render(&pose, 420, 320, 1) != ds4);
        pose.ds4 = false;
        pose.buttons = DualSenseButtons::empty();
        assert!(r.render(&pose, 420, 320, 1) == ds5);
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
        let full = DirtyRect {
            min_x: 0,
            min_y: 0,
            max_x: 1,
            max_y: 1,
        };
        let out = downsample::<false>(&src, 2, 2, 2, full);
        assert_eq!(out, vec![255, 0, 0, 127]);
        let bgra = downsample::<true>(&src, 2, 2, 2, full);
        assert_eq!(bgra, vec![0, 0, 255, 127]);
    }

    #[test]
    fn render_bgra_matches_rgba_channel_swap() {
        let mut r = Renderer::new();
        let pose = Pose {
            orientation: Quat::from_ypr(-20.0 * DEG, 15.0 * DEG, -10.0 * DEG),
            left_stick: [200, 50],
            l2: 180,
            buttons: DualSenseButtons::CROSS,
            lightbar: Some([0.23, 0.51, 0.96]),
            ..Pose::default()
        };
        for ss in [1u32, 2, 3] {
            let mut rgba = r.render(&pose, 160, 120, ss);
            for px in rgba.chunks_exact_mut(4) {
                px.swap(0, 2);
            }
            let bgra = r.render_bgra(&pose, 160, 120, ss);
            assert_eq!(rgba, bgra, "render_bgra mismatch at ss={ss}");
        }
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
        let ds4 = std::env::var_os("DSM_GYRO_DS4").is_some();
        if ds4 {
            // Front view shared by the remapping diagram and the small notification icon.
            let pose = Pose {
                ds4,
                orientation: face_on_orientation(),
                lightbar: None,
                ..Pose::default()
            };
            let frame = r.render(&pose, 960, 900, 2);
            let (x, y, right, bottom) = opaque_bbox(&frame, 960);
            let image = image::RgbaImage::from_raw(960, 900, frame).unwrap();
            image::imageops::crop_imm(&image, x, y, right - x + 1, bottom - y + 1)
                .to_image()
                .save(dir.join("dualshock4.png"))
                .unwrap();
        }
        let poses: [(&str, f32, f32, f32, [u8; 2], u8); 7] = [
            ("face", 0.0, 48.0, 0.0, [128, 128], 0),
            ("level", 0.0, 0.0, 0.0, [128, 128], 0),
            ("nose_up_30", 0.0, 30.0, 0.0, [128, 128], 0),
            ("roll_right_up_35", 0.0, 0.0, 35.0, [128, 128], 0),
            ("yaw_left_40", 40.0, 0.0, 0.0, [128, 128], 0),
            ("mixed_sticks_l2", -35.0, 20.0, -25.0, [255, 0], 255),
            ("upside_down", 0.0, 0.0, 180.0, [128, 128], 0),
        ];
        for (name, y, p, ro, ls, l2) in poses {
            let pose = Pose {
                ds4,
                orientation: Quat::from_ypr(y * DEG, p * DEG, ro * DEG),
                left_stick: ls,
                l2,
                buttons: if name == "face" { DualSenseButtons::empty() } else { DualSenseButtons::CIRCLE },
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
