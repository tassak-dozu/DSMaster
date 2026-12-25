//! Procedural low-poly DualSense mesh.
//!
//! The silhouette and every surface feature come from the same orthographic vector artwork the
//! 2D controller stage uses (`dualsense_paths`), so the 3D model and the 2D preview always
//! agree. The shell is two height fields (top + bottom) over a grid clipped to `BODY_OUTER`
//! that meet at mid-height on the outline with an elliptical edge roll; the grips get thicker
//! and droop toward the player. Raised parts (sticks, face buttons, D-pad, bumpers, triggers)
//! are extrusions / cylinders sitting on that shell.
//!
//! Body coordinates are millimetres in the IMU frame (see `engine::imu`): `+X` right, `+Y` up
//! out of the face, `+Z` toward the player.

use crate::ui::dualsense_paths::{
    BODY_OUTER, BUMPER_L1, BUMPER_R1, CREATE_BTN, DPAD_DOWN, DPAD_LEFT, DPAD_RIGHT, DPAD_UP,
    OPTIONS_BTN, Seg, TRIGGER_L2, TRIGGER_R2,
};

/// Millimetres per artwork unit (the artwork is 912 units wide; a DualSense is ~160 mm).
pub const MM_PER_UNIT: f32 = 160.0 / 912.0;
/// Artwork point that maps to the body origin (rotation pivot).
pub const ORIGIN_X: f32 = 456.0;
pub const ORIGIN_Y: f32 = 400.0;

/// Body texture placement: texel = (artwork - TEX_ORIGIN) * TEX_SCALE.
pub const TEX_ORIGIN: [f32; 2] = [-8.0, 84.0];
pub const TEX_SCALE: f32 = 2.0;
pub const TEX_W: u32 = 1856;
pub const TEX_H: u32 = 1328;

pub const TEX_TOP: u8 = 0;
pub const TEX_BOTTOM: u8 = 1;

const GRID_STEP: f32 = 7.0;
const CURVE_STEPS: usize = 16;

pub const STICK_CENTERS: [[f32; 2]; 2] = [[295.5, 420.0], [616.5, 420.0]];
/// Triangle, Circle, Cross, Square (artwork coordinates).
pub const FACE_BUTTONS: [[f32; 2]; 4] = [
    [751.5, 234.5],
    [813.8, 293.7],
    [751.5, 352.6],
    [689.5, 293.7],
];
pub const FACE_BUTTON_RADIUS: f32 = 26.2;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Albedo {
    /// Sample a body texture at the vertex UVs.
    Tex(u8),
    Solid([f32; 3]),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Material {
    pub albedo: Albedo,
    pub spec: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    /// Texel coordinates into the body texture (only meaningful for textured materials).
    pub uv: [f32; 2],
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tri {
    pub v: [u32; 3],
    pub mat: u16,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PartKind {
    Static,
    Stick {
        right: bool,
    },
    /// Index into [`FACE_BUTTONS`].
    FaceButton(u8),
    Trigger {
        right: bool,
    },
    /// Any other button that presses in (scanned model only).
    Button(Btn),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Btn {
    DpadUp,
    DpadRight,
    DpadDown,
    DpadLeft,
    L1,
    R1,
    Create,
    Options,
    Ps,
    Touchpad,
    Mute,
}

/// A contiguous vertex range that moves rigidly with a live input (stick tilt, button press).
#[derive(Debug, Clone, PartialEq)]
pub struct Part {
    pub kind: PartKind,
    pub verts: std::ops::Range<u32>,
    pub pivot: [f32; 3],
}

#[derive(Debug, Default, Clone)]
pub struct Mesh {
    pub verts: Vec<Vertex>,
    pub tris: Vec<Tri>,
    pub materials: Vec<Material>,
    pub parts: Vec<Part>,
}

#[inline]
pub fn to_body(ax: f32, ay: f32) -> [f32; 2] {
    [(ax - ORIGIN_X) * MM_PER_UNIT, (ay - ORIGIN_Y) * MM_PER_UNIT]
}

#[inline]
pub fn tex_uv(ax: f32, ay: f32) -> [f32; 2] {
    [
        (ax - TEX_ORIGIN[0]) * TEX_SCALE,
        (ay - TEX_ORIGIN[1]) * TEX_SCALE,
    ]
}

#[inline]
fn body_to_art(x: f32, z: f32) -> [f32; 2] {
    [x / MM_PER_UNIT + ORIGIN_X, z / MM_PER_UNIT + ORIGIN_Y]
}

/// Flattens artwork segments into a closed polygon (artwork units, no repeated end point).
pub fn flatten(segs: &[Seg]) -> Vec<[f32; 2]> {
    let mut pts: Vec<[f32; 2]> = Vec::new();
    let mut cur = [0.0f32; 2];
    let push = |pts: &mut Vec<[f32; 2]>, p: [f32; 2]| {
        if pts
            .last()
            .is_none_or(|l| (l[0] - p[0]).hypot(l[1] - p[1]) > 0.4)
        {
            pts.push(p);
        }
    };
    for &seg in segs {
        match seg {
            Seg::M(x, y) | Seg::L(x, y) => {
                cur = [x, y];
                push(&mut pts, cur);
            }
            Seg::C(c1x, c1y, c2x, c2y, ex, ey) => {
                let p0 = cur;
                for i in 1..=CURVE_STEPS {
                    let t = i as f32 / CURVE_STEPS as f32;
                    let mt = 1.0 - t;
                    let a = mt * mt * mt;
                    let b = 3.0 * mt * mt * t;
                    let c = 3.0 * mt * t * t;
                    let d = t * t * t;
                    push(
                        &mut pts,
                        [
                            a * p0[0] + b * c1x + c * c2x + d * ex,
                            a * p0[1] + b * c1y + c * c2y + d * ey,
                        ],
                    );
                }
                cur = [ex, ey];
            }
            Seg::Z => {}
        }
    }
    while pts.len() > 2 {
        let (f, l) = (pts[0], pts[pts.len() - 1]);
        if (f[0] - l[0]).hypot(f[1] - l[1]) <= 0.4 {
            pts.pop();
        } else {
            break;
        }
    }
    pts
}

/// Twice the signed area (positive when the polygon turns from +x toward +y).
pub fn signed_area2(poly: &[[f32; 2]]) -> f32 {
    let mut a = 0.0;
    for i in 0..poly.len() {
        let p = poly[i];
        let q = poly[(i + 1) % poly.len()];
        a += p[0] * q[1] - q[0] * p[1];
    }
    a
}

pub fn point_in_polygon(poly: &[[f32; 2]], p: [f32; 2]) -> bool {
    let mut inside = false;
    let n = poly.len();
    let mut j = n - 1;
    for i in 0..n {
        let (a, b) = (poly[i], poly[j]);
        if (a[1] > p[1]) != (b[1] > p[1]) {
            let x = a[0] + (p[1] - a[1]) * (b[0] - a[0]) / (b[1] - a[1]);
            if p[0] < x {
                inside = !inside;
            }
        }
        j = i;
    }
    inside
}

/// Distance from `p` to the polygon outline and the closest outline point.
pub fn closest_on_outline(poly: &[[f32; 2]], p: [f32; 2]) -> (f32, [f32; 2]) {
    let mut best = (f32::INFINITY, p);
    for i in 0..poly.len() {
        let a = poly[i];
        let b = poly[(i + 1) % poly.len()];
        let ab = [b[0] - a[0], b[1] - a[1]];
        let len2 = ab[0] * ab[0] + ab[1] * ab[1];
        let t = if len2 > 0.0 {
            (((p[0] - a[0]) * ab[0] + (p[1] - a[1]) * ab[1]) / len2).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let c = [a[0] + ab[0] * t, a[1] + ab[1] * t];
        let d = (p[0] - c[0]).hypot(p[1] - c[1]);
        if d < best.0 {
            best = (d, c);
        }
    }
    best
}

#[inline]
fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Quarter-ellipse edge roll: 0 on the outline, 1 once `s >= 1`.
#[inline]
fn edge_roll(s: f32) -> f32 {
    let k = 1.0 - s.clamp(0.0, 1.0);
    (1.0 - k * k).max(0.0).sqrt()
}

/// Shell `(top, bottom)` heights (mm) at an artwork point lying `edge_mm` inside the outline.
pub fn shell_heights(ax: f32, ay: f32, edge_mm: f32) -> (f32, f32) {
    let xn = ((ax - ORIGIN_X) / 456.0).abs().min(1.0);
    // 0 on the main body, 1 toward the grip ends.
    let grip = smoothstep(440.0, 725.0, ay);
    let front = smoothstep(240.0, 150.0, ay);
    let lower_center = smoothstep(330.0, 510.0, ay) * (1.0 - grip);
    let mid = -27.0 * grip.powf(1.3) + 1.5 * front;
    let t_top =
        9.5 + 5.5 * grip + 3.0 * (1.0 - xn * xn) * (1.0 - grip) - 2.0 * front - 2.5 * lower_center;
    let t_bot = 10.5 + 8.0 * grip - 3.5 * front;
    let r_top = 7.0 + 9.0 * grip;
    let r_bot = 9.0 + 9.0 * grip;
    (
        mid + t_top * edge_roll(edge_mm / r_top),
        mid - t_bot * edge_roll(edge_mm / r_bot),
    )
}

/// Body outline plus a cheap height query for placing parts on the shell.
pub struct Shell {
    pub outline: Vec<[f32; 2]>,
}

/// The controller silhouette: `BODY_OUTER` with the touchpad notch closed (in the artwork the
/// touchpad is a separate piece set into a cut-out reaching the front edge).
pub fn body_outline() -> Vec<[f32; 2]> {
    flatten(BODY_OUTER)
        .into_iter()
        .filter(|p| !((250.0..656.0).contains(&p[0]) && (150.5..345.0).contains(&p[1])))
        .collect()
}

impl Shell {
    pub fn new() -> Self {
        Self {
            outline: body_outline(),
        }
    }

    pub fn top_at(&self, ax: f32, ay: f32) -> f32 {
        let (d, _) = closest_on_outline(&self.outline, [ax, ay]);
        let inside = point_in_polygon(&self.outline, [ax, ay]);
        shell_heights(ax, ay, if inside { d * MM_PER_UNIT } else { 0.0 }).0
    }
}

struct Builder {
    mesh: Mesh,
}

impl Builder {
    fn material(&mut self, albedo: Albedo, spec: f32) -> u16 {
        let m = Material { albedo, spec };
        if let Some(i) = self.mesh.materials.iter().position(|x| *x == m) {
            return i as u16;
        }
        self.mesh.materials.push(m);
        (self.mesh.materials.len() - 1) as u16
    }

    fn vert(&mut self, pos: [f32; 3], normal: [f32; 3]) -> u32 {
        let a = body_to_art(pos[0], pos[2]);
        self.mesh.verts.push(Vertex {
            pos,
            normal: normalize(normal),
            uv: tex_uv(a[0], a[1]),
        });
        (self.mesh.verts.len() - 1) as u32
    }

    /// Adds a triangle wound so its geometric normal points along `outward`.
    fn tri(&mut self, a: u32, b: u32, c: u32, outward: [f32; 3], mat: u16) {
        let pa = self.mesh.verts[a as usize].pos;
        let pb = self.mesh.verts[b as usize].pos;
        let pc = self.mesh.verts[c as usize].pos;
        let n = cross(sub(pb, pa), sub(pc, pa));
        if dot(n, n) < 1e-12 {
            return;
        }
        let v = if dot(n, outward) >= 0.0 {
            [a, b, c]
        } else {
            [a, c, b]
        };
        self.mesh.tris.push(Tri { v, mat });
    }

    fn begin_part(&self) -> u32 {
        self.mesh.verts.len() as u32
    }

    fn end_part(&mut self, start: u32, kind: PartKind, pivot: [f32; 3]) {
        self.mesh.parts.push(Part {
            kind,
            verts: start..self.mesh.verts.len() as u32,
            pivot,
        });
    }

    fn shell(&mut self, outline: &[[f32; 2]]) {
        let (x0, x1) = (-6.0f32, 920.0f32);
        let (y0, y1) = (86.0f32, 740.0f32);
        let nx = ((x1 - x0) / GRID_STEP).ceil() as usize + 1;
        let ny = ((y1 - y0) / GRID_STEP).ceil() as usize + 1;
        let idx = |i: usize, j: usize| j * nx + i;

        let mut inside = vec![false; nx * ny];
        for j in 0..ny {
            for i in 0..nx {
                let p = [x0 + i as f32 * GRID_STEP, y0 + j as f32 * GRID_STEP];
                inside[idx(i, j)] = point_in_polygon(outline, p);
            }
        }
        let cell_used = |i: usize, j: usize| {
            inside[idx(i, j)]
                || inside[idx(i + 1, j)]
                || inside[idx(i, j + 1)]
                || inside[idx(i + 1, j + 1)]
        };

        // Artwork position + inset distance (mm) for every grid point a used cell touches;
        // outside points snap onto the outline so the silhouette follows the artwork.
        let mut pts: Vec<Option<([f32; 2], f32)>> = vec![None; nx * ny];
        for j in 0..ny - 1 {
            for i in 0..nx - 1 {
                if !cell_used(i, j) {
                    continue;
                }
                for (ci, cj) in [(i, j), (i + 1, j), (i, j + 1), (i + 1, j + 1)] {
                    let k = idx(ci, cj);
                    if pts[k].is_some() {
                        continue;
                    }
                    let p = [x0 + ci as f32 * GRID_STEP, y0 + cj as f32 * GRID_STEP];
                    let (d, c) = closest_on_outline(outline, p);
                    pts[k] = Some(if inside[k] {
                        (p, d * MM_PER_UNIT)
                    } else {
                        (c, 0.0)
                    });
                }
            }
        }

        for (surface, tex, sign) in [(0usize, TEX_TOP, 1.0f32), (1, TEX_BOTTOM, -1.0)] {
            let mat = self.material(Albedo::Tex(tex), if surface == 0 { 0.35 } else { 0.2 });
            let base = self.mesh.verts.len() as u32;
            let mut vid = vec![u32::MAX; nx * ny];
            for (k, p) in pts.iter().enumerate() {
                if let Some((a, d)) = *p {
                    let (top, bot) = shell_heights(a[0], a[1], d);
                    let b = to_body(a[0], a[1]);
                    let y = if surface == 0 { top } else { bot };
                    vid[k] = self.vert([b[0], y, b[1]], [0.0, sign, 0.0]);
                }
            }
            let first_tri = self.mesh.tris.len();
            for j in 0..ny - 1 {
                for i in 0..nx - 1 {
                    if !cell_used(i, j) {
                        continue;
                    }
                    let c = [idx(i, j), idx(i + 1, j), idx(i + 1, j + 1), idx(i, j + 1)];
                    // Pick the shorter diagonal of the (possibly snapped) cell.
                    let p = |k: usize| pts[c[k]].unwrap().0;
                    let d02 = (p(0)[0] - p(2)[0]).hypot(p(0)[1] - p(2)[1]);
                    let d13 = (p(1)[0] - p(3)[0]).hypot(p(1)[1] - p(3)[1]);
                    let pairs = if d02 <= d13 {
                        [[0, 1, 2], [0, 2, 3]]
                    } else {
                        [[0, 1, 3], [1, 2, 3]]
                    };
                    for t in pairs {
                        let (a, b, cc) = (p(t[0]), p(t[1]), p(t[2]));
                        // Grid cells are wound +x then +y; snapping must not fold them over.
                        let area = (b[0] - a[0]) * (cc[1] - a[1]) - (cc[0] - a[0]) * (b[1] - a[1]);
                        if area <= 1e-3 {
                            continue;
                        }
                        let v = [vid[c[t[0]]], vid[c[t[1]]], vid[c[t[2]]]];
                        self.tri(v[0], v[1], v[2], [0.0, sign, 0.0], mat);
                    }
                }
            }
            self.smooth_normals(base, first_tri);
        }
    }

    /// Area-weighted vertex normals for vertices `base..` from triangles `first_tri..`.
    fn smooth_normals(&mut self, base: u32, first_tri: usize) {
        let mut acc = vec![[0.0f32; 3]; self.mesh.verts.len() - base as usize];
        for t in &self.mesh.tris[first_tri..] {
            let [a, b, c] = t.v.map(|i| self.mesh.verts[i as usize].pos);
            let n = cross(sub(b, a), sub(c, a));
            for &i in &t.v {
                let s = &mut acc[(i - base) as usize];
                *s = add(*s, n);
            }
        }
        for (k, n) in acc.into_iter().enumerate() {
            if dot(n, n) > 1e-12 {
                self.mesh.verts[base as usize + k].normal = normalize(n);
            }
        }
    }

    /// Vertical prism over an artwork polygon from `y0` to `y1` (mm).
    fn extrude(&mut self, poly: &[[f32; 2]], y0: f32, y1: f32, top: u16, side: u16, bottom: u16) {
        let body: Vec<[f32; 2]> = poly.iter().map(|p| to_body(p[0], p[1])).collect();
        let orient = signed_area2(&body).signum();
        for (y, up, mat) in [(y1, 1.0f32, top), (y0, -1.0, bottom)] {
            let base = self.mesh.verts.len() as u32;
            for p in &body {
                self.vert([p[0], y, p[1]], [0.0, up, 0.0]);
            }
            for [a, b, c] in ear_clip(&body) {
                self.tri(base + a, base + b, base + c, [0.0, up, 0.0], mat);
            }
        }
        for i in 0..body.len() {
            let a = body[i];
            let b = body[(i + 1) % body.len()];
            let (dx, dz) = (b[0] - a[0], b[1] - a[1]);
            // Outward edge normal in the XZ plane for either polygon orientation.
            let n = [dz * orient, 0.0, -dx * orient];
            let v0 = self.vert([a[0], y0, a[1]], n);
            let v1 = self.vert([b[0], y0, b[1]], n);
            let v2 = self.vert([b[0], y1, b[1]], n);
            let v3 = self.vert([a[0], y1, a[1]], n);
            self.tri(v0, v1, v2, n, side);
            self.tri(v0, v2, v3, n, side);
        }
    }

    /// Vertical cylinder centred on body `(cx, cz)`, optionally with a dished top.
    #[allow(clippy::too_many_arguments)]
    fn cylinder(
        &mut self,
        cx: f32,
        cz: f32,
        r: f32,
        y0: f32,
        y1: f32,
        side: u16,
        top: u16,
        dish: f32,
    ) {
        const SEG: usize = 28;
        let ring = |k: usize| {
            let a = k as f32 / SEG as f32 * std::f32::consts::TAU;
            (a.cos(), a.sin())
        };
        // Side
        let base = self.mesh.verts.len() as u32;
        for k in 0..SEG {
            let (c, s) = ring(k);
            self.vert([cx + r * c, y0, cz + r * s], [c, 0.0, s]);
            self.vert([cx + r * c, y1, cz + r * s], [c, 0.0, s]);
        }
        for k in 0..SEG as u32 {
            let k2 = (k + 1) % SEG as u32;
            let (a, b, c, d) = (
                base + 2 * k,
                base + 2 * k2,
                base + 2 * k2 + 1,
                base + 2 * k + 1,
            );
            let (cs, sn) = ring(k as usize);
            let out = [cs, 0.0, sn];
            self.tri(a, b, c, out, side);
            self.tri(a, c, d, out, side);
        }
        // Top: rim ring at y1, inner disc dropped by `dish`.
        let rim_in = if dish > 0.0 { r * 0.72 } else { 0.0 };
        let base = self.mesh.verts.len() as u32;
        let center = self.vert([cx, y1 - dish, cz], [0.0, 1.0, 0.0]);
        for k in 0..SEG {
            let (c, s) = ring(k);
            self.vert([cx + r * c, y1, cz + r * s], [0.0, 1.0, 0.0]);
            let tilt = if dish > 0.0 { 0.25 } else { 0.0 };
            self.vert(
                [cx + rim_in * c, y1 - dish, cz + rim_in * s],
                [-c * tilt, 1.0, -s * tilt],
            );
        }
        let up = [0.0, 1.0, 0.0];
        for k in 0..SEG as u32 {
            let k2 = (k + 1) % SEG as u32;
            let (o0, i0, o1, i1) = (
                base + 1 + 2 * k,
                base + 2 + 2 * k,
                base + 1 + 2 * k2,
                base + 2 + 2 * k2,
            );
            if dish > 0.0 {
                self.tri(o0, o1, i1, up, top);
                self.tri(o0, i1, i0, up, top);
            }
            self.tri(center, i0, i1, up, top);
        }
    }
}

#[inline]
fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
#[inline]
fn add(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
#[inline]
pub fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
#[inline]
pub fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
#[inline]
pub fn normalize(a: [f32; 3]) -> [f32; 3] {
    let n = dot(a, a).sqrt();
    if n > 1e-12 {
        [a[0] / n, a[1] / n, a[2] / n]
    } else {
        [0.0, 1.0, 0.0]
    }
}

/// Ear-clipping triangulation of a simple polygon (indices into `poly`).
pub fn ear_clip(poly: &[[f32; 2]]) -> Vec<[u32; 3]> {
    let n = poly.len();
    let mut out = Vec::with_capacity(n.saturating_sub(2));
    if n < 3 {
        return out;
    }
    let orient = signed_area2(poly).signum();
    let mut idx: Vec<usize> = (0..n).collect();
    let cross2 = |a: [f32; 2], b: [f32; 2], c: [f32; 2]| {
        (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
    };
    let mut guard = 0;
    while idx.len() > 3 && guard < n * n {
        guard += 1;
        let m = idx.len();
        let mut clipped = false;
        for k in 0..m {
            let (ia, ib, ic) = (idx[(k + m - 1) % m], idx[k], idx[(k + 1) % m]);
            let (a, b, c) = (poly[ia], poly[ib], poly[ic]);
            if cross2(a, b, c) * orient <= 1e-9 {
                continue; // reflex or degenerate
            }
            let contains = idx.iter().any(|&j| {
                if j == ia || j == ib || j == ic {
                    return false;
                }
                let p = poly[j];
                cross2(a, b, p) * orient >= 0.0
                    && cross2(b, c, p) * orient >= 0.0
                    && cross2(c, a, p) * orient >= 0.0
            });
            if contains {
                continue;
            }
            out.push([ia as u32, ib as u32, ic as u32]);
            idx.remove(k);
            clipped = true;
            break;
        }
        if !clipped {
            // Numerically stuck (nearly collinear run): drop the flattest vertex.
            let k = (0..idx.len())
                .min_by(|&x, &y| {
                    let m = idx.len();
                    let f = |k: usize| {
                        cross2(
                            poly[idx[(k + m - 1) % m]],
                            poly[idx[k]],
                            poly[idx[(k + 1) % m]],
                        )
                        .abs()
                    };
                    f(x).total_cmp(&f(y))
                })
                .unwrap_or(0);
            idx.remove(k);
        }
    }
    if idx.len() == 3 {
        out.push([idx[0] as u32, idx[1] as u32, idx[2] as u32]);
    }
    out
}

fn centroid(poly: &[[f32; 2]]) -> [f32; 2] {
    let n = poly.len().max(1) as f32;
    let s = poly
        .iter()
        .fold([0.0, 0.0], |acc, p| [acc[0] + p[0], acc[1] + p[1]]);
    [s[0] / n, s[1] / n]
}

/// Builds the complete controller mesh.
pub fn build_dualsense() -> Mesh {
    let shell = Shell::new();
    let mut b = Builder {
        mesh: Mesh::default(),
    };
    b.shell(&shell.outline);

    let dark = b.material(Albedo::Solid([0.13, 0.14, 0.16]), 0.45);
    let stick_side = b.material(Albedo::Solid([0.16, 0.17, 0.19]), 0.3);
    let stick_top = b.material(Albedo::Solid([0.20, 0.21, 0.24]), 0.25);
    let pearl_side = b.material(Albedo::Solid([0.74, 0.77, 0.82]), 0.5);
    let decal_top = b.material(Albedo::Tex(TEX_TOP), 0.6);
    let trigger = b.material(Albedo::Solid([0.15, 0.16, 0.18]), 0.55);

    // Bumpers sit on the front shoulders; L2/R2 hang lower and further forward.
    for (segs, right) in [(BUMPER_L1, false), (BUMPER_R1, true)] {
        let start = b.begin_part();
        b.extrude(
            &flatten(segs),
            -1.5,
            6.5,
            pearl_side,
            pearl_side,
            pearl_side,
        );
        let _ = right;
        b.end_part(start, PartKind::Static, [0.0; 3]);
    }
    for (segs, right) in [(TRIGGER_L2, false), (TRIGGER_R2, true)] {
        let poly = flatten(segs);
        let start = b.begin_part();
        b.extrude(&poly, -15.0, 1.5, trigger, trigger, trigger);
        // Hinge along the back (player-side) edge of the paddle.
        let back_y = poly.iter().map(|p| p[1]).fold(f32::MIN, f32::max);
        let c = centroid(&poly);
        let pivot2 = to_body(c[0], back_y);
        b.end_part(
            start,
            PartKind::Trigger { right },
            [pivot2[0], 1.5, pivot2[1]],
        );
    }

    // D-pad arms and the Create / Options pills: textured raised caps.
    for segs in [
        DPAD_UP,
        DPAD_DOWN,
        DPAD_LEFT,
        DPAD_RIGHT,
        CREATE_BTN,
        OPTIONS_BTN,
    ] {
        let poly = flatten(segs);
        let c = centroid(&poly);
        let h = shell.top_at(c[0], c[1]);
        let start = b.begin_part();
        b.extrude(&poly, h - 2.0, h + 1.4, decal_top, pearl_side, pearl_side);
        b.end_part(start, PartKind::Static, [0.0; 3]);
    }

    for (k, c) in FACE_BUTTONS.iter().enumerate() {
        let h = shell.top_at(c[0], c[1]);
        let p = to_body(c[0], c[1]);
        let start = b.begin_part();
        b.cylinder(
            p[0],
            p[1],
            FACE_BUTTON_RADIUS * MM_PER_UNIT,
            h - 2.0,
            h + 2.0,
            pearl_side,
            decal_top,
            0.0,
        );
        b.end_part(start, PartKind::FaceButton(k as u8), [p[0], h, p[1]]);
    }

    for (k, c) in STICK_CENTERS.iter().enumerate() {
        let h = shell.top_at(c[0], c[1]);
        let p = to_body(c[0], c[1]);
        let start = b.begin_part();
        // Rubber skirt, shaft, then the dished thumb cap.
        b.cylinder(p[0], p[1], 7.5, h - 3.0, h + 1.5, dark, dark, 0.0);
        b.cylinder(p[0], p[1], 3.4, h, h + 8.0, dark, dark, 0.0);
        b.cylinder(
            p[0],
            p[1],
            9.3,
            h + 8.0,
            h + 11.5,
            stick_side,
            stick_top,
            1.2,
        );
        b.end_part(
            start,
            PartKind::Stick { right: k == 1 },
            [p[0], h - 4.0, p[1]],
        );
    }

    b.mesh
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flatten_body_outline_is_closed_and_sized() {
        let poly = body_outline();
        assert!(poly.len() > 100);
        let (minx, maxx) = poly
            .iter()
            .fold((f32::MAX, f32::MIN), |(a, b), p| (a.min(p[0]), b.max(p[0])));
        assert!(minx < 5.0 && maxx > 905.0, "{minx}..{maxx}");
        assert!(point_in_polygon(&poly, [456.0, 300.0]), "center is inside");
        assert!(
            !point_in_polygon(&poly, [456.0, 650.0]),
            "gap between grips is outside"
        );
        assert!(
            point_in_polygon(&poly, [60.0, 650.0]),
            "left grip is inside"
        );
    }

    #[test]
    fn ear_clip_triangulates_concave_polygon() {
        // L-shape (concave), both orientations.
        let mut l = vec![
            [0.0, 0.0],
            [2.0, 0.0],
            [2.0, 1.0],
            [1.0, 1.0],
            [1.0, 2.0],
            [0.0, 2.0],
        ];
        for _ in 0..2 {
            let tris = ear_clip(&l);
            assert_eq!(tris.len(), 4);
            let area: f32 = tris
                .iter()
                .map(|t| {
                    signed_area2(&[l[t[0] as usize], l[t[1] as usize], l[t[2] as usize]]).abs()
                })
                .sum::<f32>()
                / 2.0;
            assert!((area - 3.0).abs() < 1e-4, "area {area}");
            l.reverse();
        }
    }

    #[test]
    fn shell_meets_at_outline_and_is_thicker_at_grips() {
        let (t, b) = shell_heights(456.0, 300.0, 0.0);
        assert_eq!(t, b, "top and bottom meet on the outline");
        let (ct, cb) = shell_heights(456.0, 300.0, 40.0);
        let (gt, gb) = shell_heights(60.0, 650.0, 40.0);
        assert!(ct > cb && gt > gb);
        assert!(gt - gb > ct - cb, "grips are thicker than the centre");
        assert!(gt < ct, "grips droop below the centre");
    }

    #[test]
    fn mesh_is_well_formed_with_outward_normals() {
        let m = build_dualsense();
        assert!(m.tris.len() > 4000, "tris {}", m.tris.len());
        assert!(m.tris.len() < 120_000, "keep the CPU raster cheap: {}", m.tris.len());
        let nv = m.verts.len() as u32;
        for t in &m.tris {
            assert!(t.v.iter().all(|&i| i < nv));
            assert!((t.mat as usize) < m.materials.len());
        }
        for v in &m.verts {
            assert!(v.pos.iter().chain(&v.normal).all(|c| c.is_finite()));
            assert!((dot(v.normal, v.normal) - 1.0).abs() < 1e-3);
        }
        // Body extents roughly match a real DualSense (160 × 66 × 106 mm).
        let ext = |k: usize| {
            m.verts.iter().fold((f32::MAX, f32::MIN), |(a, b), v| {
                (a.min(v.pos[k]), b.max(v.pos[k]))
            })
        };
        let (x0, x1) = ext(0);
        let (y0, y1) = ext(1);
        let (z0, z1) = ext(2);
        assert!((150.0..170.0).contains(&(x1 - x0)), "width {}", x1 - x0);
        assert!((45.0..80.0).contains(&(y1 - y0)), "height {}", y1 - y0);
        assert!((95.0..125.0).contains(&(z1 - z0)), "depth {}", z1 - z0);

        // Winding agrees with the shading normals (the renderer culls on winding).
        let mut outward = 0usize;
        let mut total = 0usize;
        for t in &m.tris {
            let [a, b, c] = t.v.map(|i| m.verts[i as usize].pos);
            let n = cross(sub(b, a), sub(c, a));
            let vn = m.verts[t.v[0] as usize].normal;
            total += 1;
            if dot(n, vn) > 0.0 {
                outward += 1;
            }
        }
        assert!(
            outward as f32 / total as f32 > 0.98,
            "{outward}/{total} agree with vertex normals"
        );
    }

    #[test]
    fn extrusion_side_normals_point_outward_for_both_windings() {
        let mut sq = vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]];
        for _ in 0..2 {
            let mut b = Builder {
                mesh: Mesh::default(),
            };
            let m0 = b.material(Albedo::Solid([1.0; 3]), 0.0);
            let art: Vec<[f32; 2]> = sq
                .iter()
                .map(|p| [p[0] / MM_PER_UNIT + ORIGIN_X, p[1] / MM_PER_UNIT + ORIGIN_Y])
                .collect();
            b.extrude(&art, 0.0, 5.0, m0, m0, m0);
            let c = [5.0, 2.5, 5.0];
            for t in &b.mesh.tris {
                let [p0, p1, p2] = t.v.map(|i| b.mesh.verts[i as usize].pos);
                let n = cross(sub(p1, p0), sub(p2, p0));
                let mid = [
                    (p0[0] + p1[0] + p2[0]) / 3.0,
                    (p0[1] + p1[1] + p2[1]) / 3.0,
                    (p0[2] + p1[2] + p2[2]) / 3.0,
                ];
                assert!(dot(n, sub(mid, c)) > 0.0, "inward face {:?}", t);
            }
            assert_eq!(b.mesh.tris.len(), 2 * 2 + 4 * 2);
            sq.reverse();
        }
    }

    #[test]
    fn parts_cover_live_controls() {
        let m = build_dualsense();
        let count = |f: &dyn Fn(PartKind) -> bool| m.parts.iter().filter(|p| f(p.kind)).count();
        assert_eq!(count(&|k| matches!(k, PartKind::Stick { .. })), 2);
        assert_eq!(count(&|k| matches!(k, PartKind::FaceButton(_))), 4);
        assert_eq!(count(&|k| matches!(k, PartKind::Trigger { .. })), 2);
        for p in &m.parts {
            assert!(p.verts.start < p.verts.end && p.verts.end <= m.verts.len() as u32);
        }
    }
}
