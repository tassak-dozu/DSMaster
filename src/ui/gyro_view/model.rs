//! Bundled DualSense and DualShock 4 models. See ATTRIBUTIONS.md.
//!
//! Each file is authored for this renderer: one glTF node per part (`Body`, `Stick_L`,
//! `Triangle`, `L2`, …) whose translation is the part's pivot, already in the IMU body frame
//! (`+X` right, `+Y` out of the face, `+Z` toward the player) in metres. Each glTF material
//! becomes one texture: base colour in RGB, the emissive map (the lightbar strips) in alpha.

use serde_json::Value;

use super::mesh::{Albedo, Btn, Material, Mesh, Part, PartKind, Tri, Vertex};
use super::texture::Texture;

const DS4_GLB: &[u8] = include_bytes!("../../../assets/dualshock4.glb");
const GLB: &[u8] = include_bytes!("../../../assets/dualsense.glb");
const SPEC: f32 = 0.35;
/// Moves the model's bounding-box centre onto the procedural mesh's (mm), so the face-on pose
/// lines up with the flat 2D stage during the page transition.
const OFFSET_MM: [f32; 3] = [0.0, -8.65, 2.75];

pub fn load(ds4: bool) -> Option<(Mesh, Vec<Texture>)> {
    parse(if ds4 { DS4_GLB } else { GLB })
}

fn parse(glb: &[u8]) -> Option<(Mesh, Vec<Texture>)> {
    let u32_at = |o: usize| Some(u32::from_le_bytes(glb.get(o..o + 4)?.try_into().ok()?) as usize);
    if glb.get(0..4)? != b"glTF" {
        return None;
    }
    let json_len = u32_at(12)?;
    let j: Value = serde_json::from_slice(glb.get(20..20 + json_len)?).ok()?;
    let bin = glb.get(20 + json_len + 8..)?;

    let mut textures = Vec::new();
    let mut mesh = Mesh::default();
    for (k, m) in j["materials"].as_array()?.iter().enumerate() {
        textures.push(texture(&j, bin, m)?);
        mesh.materials.push(Material {
            albedo: Albedo::Tex(k as u8),
            spec: SPEC,
        });
    }

    for node in j["nodes"].as_array()? {
        let Some(mi) = node["mesh"].as_u64() else {
            continue;
        };
        let t = node["translation"]
            .as_array()
            .map_or([0.0; 3], |a| std::array::from_fn(|i| a[i].as_f64().unwrap_or(0.0) as f32));
        let pivot: [f32; 3] = std::array::from_fn(|k| t[k] * 1000.0 + OFFSET_MM[k]);
        let start = mesh.verts.len() as u32;
        for p in j["meshes"][mi as usize]["primitives"].as_array()? {
            let a = &p["attributes"];
            let pos = floats::<3>(&j, bin, &a["POSITION"])?;
            let nrm = floats::<3>(&j, bin, &a["NORMAL"])?;
            let uv = floats::<2>(&j, bin, &a["TEXCOORD_0"])?;
            let mat = p["material"].as_u64()? as u16;
            let tex = &textures[mat as usize];
            let base = mesh.verts.len() as u32;
            for i in 0..pos.len() {
                mesh.verts.push(Vertex {
                    pos: std::array::from_fn(|k| (pos[i][k] + t[k]) * 1000.0 + OFFSET_MM[k]),
                    normal: nrm[i],
                    uv: [uv[i][0] * tex.w as f32, uv[i][1] * tex.h as f32],
                });
            }
            let idx = indices(&j, bin, &p["indices"])?;
            for tri in idx.chunks_exact(3) {
                mesh.tris.push(Tri {
                    v: [base + tri[0], base + tri[1], base + tri[2]],
                    mat,
                });
            }
        }
        let kind = match node["name"].as_str().unwrap_or("") {
            "Stick_L" => PartKind::Stick { right: false },
            "Stick_R" => PartKind::Stick { right: true },
            "Triangle" => PartKind::FaceButton(0),
            "Circle" => PartKind::FaceButton(1),
            "Cross" => PartKind::FaceButton(2),
            "Square" => PartKind::FaceButton(3),
            "L2" => PartKind::Trigger { right: false },
            "R2" => PartKind::Trigger { right: true },
            "Dpad_Up" => PartKind::Button(Btn::DpadUp),
            "Dpad_Right" => PartKind::Button(Btn::DpadRight),
            "Dpad_Down" => PartKind::Button(Btn::DpadDown),
            "Dpad_Left" => PartKind::Button(Btn::DpadLeft),
            "L1" => PartKind::Button(Btn::L1),
            "R1" => PartKind::Button(Btn::R1),
            "Create" => PartKind::Button(Btn::Create),
            "Options" => PartKind::Button(Btn::Options),
            "PS" => PartKind::Button(Btn::Ps),
            "Touchpad" => PartKind::Button(Btn::Touchpad),
            "Mute" => PartKind::Button(Btn::Mute),
            _ => PartKind::Static,
        };
        if kind != PartKind::Static {
            mesh.parts.push(Part {
                kind,
                verts: start..mesh.verts.len() as u32,
                pivot,
            });
        }
    }
    Some((mesh, textures))
}

/// The accessor's bytes from its first element on, and the distance between elements.
fn view<'a>(j: &Value, bin: &'a [u8], acc: &Value, elem: usize) -> Option<(&'a [u8], usize, usize)> {
    let a = &j["accessors"][acc.as_u64()? as usize];
    let bv = &j["bufferViews"][a["bufferView"].as_u64()? as usize];
    let start = (bv["byteOffset"].as_u64().unwrap_or(0) + a["byteOffset"].as_u64().unwrap_or(0)) as usize;
    let stride = bv["byteStride"].as_u64().map_or(elem, |s| s as usize);
    Some((bin.get(start..)?, stride, a["count"].as_u64()? as usize))
}

fn floats<const N: usize>(j: &Value, bin: &[u8], acc: &Value) -> Option<Vec<[f32; N]>> {
    if j["accessors"][acc.as_u64()? as usize]["componentType"] != 5126 {
        return None; // only plain f32 attributes (no quantization)
    }
    let (d, stride, count) = view(j, bin, acc, N * 4)?;
    (0..count)
        .map(|i| {
            let mut v = [0.0f32; N];
            for (k, x) in v.iter_mut().enumerate() {
                let o = i * stride + k * 4;
                *x = f32::from_le_bytes(d.get(o..o + 4)?.try_into().ok()?);
            }
            Some(v)
        })
        .collect()
}

fn indices(j: &Value, bin: &[u8], acc: &Value) -> Option<Vec<u32>> {
    let size = match j["accessors"][acc.as_u64()? as usize]["componentType"].as_u64()? {
        5121 => 1,
        5123 => 2,
        5125 => 4,
        _ => return None,
    };
    let (d, stride, count) = view(j, bin, acc, size)?;
    (0..count)
        .map(|i| {
            let b = d.get(i * stride..i * stride + size)?;
            Some(match size {
                1 => b[0] as u32,
                2 => u16::from_le_bytes([b[0], b[1]]) as u32,
                _ => u32::from_le_bytes(b.try_into().ok()?),
            })
        })
        .collect()
}

fn image(j: &Value, bin: &[u8], tex: &Value) -> Option<image::RgbaImage> {
    let src = j["textures"][tex["index"].as_u64()? as usize]["source"].as_u64()? as usize;
    let bv = &j["bufferViews"][j["images"][src]["bufferView"].as_u64()? as usize];
    let o = bv["byteOffset"].as_u64().unwrap_or(0) as usize;
    let n = bv["byteLength"].as_u64()? as usize;
    Some(image::load_from_memory(bin.get(o..o + n)?).ok()?.to_rgba8())
}

/// Base colour in RGB; the emissive map's brightest channel in alpha (the lightbar glow mask).
fn texture(j: &Value, bin: &[u8], m: &Value) -> Option<Texture> {
    let base = image(j, bin, &m["pbrMetallicRoughness"]["baseColorTexture"])?;
    let (w, h) = base.dimensions();
    let glow = image(j, bin, &m["emissiveTexture"]).filter(|g| g.dimensions() == (w, h));
    let texels = base
        .pixels()
        .enumerate()
        .map(|(i, p)| {
            let a = glow.as_ref().map_or(0, |g| {
                let q = &g.as_raw()[i * 4..i * 4 + 3];
                q[0].max(q[1]).max(q[2])
            });
            [p[0], p[1], p[2], a]
        })
        .collect();
    Some(Texture { w, h, texels })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ds4_has_independent_controls_and_emissive_lightbar() {
        let (m, tex) = load(true).unwrap();
        assert_eq!(tex.len(), m.materials.len());
        assert!(tex.iter().any(Texture::has_emission));
        assert!(m.tris.len() < 120_000);
        assert!(m.tris.iter().all(|t| t.v.iter().all(|&v| (v as usize) < m.verts.len())));
        let has = |kind| m.parts.iter().any(|part| part.kind == kind);
        for right in [false, true] {
            assert!(has(PartKind::Stick { right }));
            assert!(has(PartKind::Trigger { right }));
        }
        for i in 0..4 {
            assert!(has(PartKind::FaceButton(i)));
        }
        for b in [Btn::Create, Btn::Options, Btn::Ps, Btn::Touchpad, Btn::L1, Btn::R1,
                  Btn::DpadUp, Btn::DpadRight, Btn::DpadDown, Btn::DpadLeft] {
            assert!(has(PartKind::Button(b)));
        }
        assert!(!has(PartKind::Button(Btn::Mute)));
    }

    #[test]
    fn bundled_model_loads_with_every_animated_part() {
        let (m, tex) = load(false).expect("assets/dualsense.glb parses");
        assert_eq!(tex.len(), m.materials.len());
        assert!(m.tris.len() < 120_000, "keep the CPU raster cheap: {}", m.tris.len());
        assert!(m.tris.iter().all(|t| t.v.iter().all(|&v| (v as usize) < m.verts.len())));
        let count = |f: &dyn Fn(&PartKind) -> bool| m.parts.iter().filter(|p| f(&p.kind)).count();
        assert_eq!(count(&|k| matches!(k, PartKind::Stick { .. })), 2);
        assert_eq!(count(&|k| matches!(k, PartKind::FaceButton(_))), 4);
        assert_eq!(count(&|k| matches!(k, PartKind::Trigger { .. })), 2);
        assert_eq!(count(&|k| matches!(k, PartKind::Button(_))), 10);
        // Real-size controller: ~160 mm wide.
        let (lo, hi) = m.verts.iter().fold((f32::MAX, f32::MIN), |(lo, hi), v| (lo.min(v.pos[0]), hi.max(v.pos[0])));
        assert!((150.0..170.0).contains(&(hi - lo)), "width {}", hi - lo);
    }
}
