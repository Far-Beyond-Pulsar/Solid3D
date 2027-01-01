//! Wavefront OBJ / MTL parser internals.
//!
//! Produces an [`ObjData`] document that [`crate::convert`] then maps to a
//! `solid_rs::Scene`.

use std::collections::HashMap;

use solid_rs::SolidError;

// ── Document ──────────────────────────────────────────────────────────────────

/// Top-level result of parsing a `.obj` file.
#[derive(Debug, Default)]
pub(crate) struct ObjData {
    /// Source positions   (`v`)
    pub positions: Vec<[f32; 3]>,
    /// The colour each position carries (`v x y z r g b`), as long as
    /// `positions`; empty when no position has one.
    pub colors: Vec<Option<[f32; 3]>>,
    /// Source normals      (`vn`)
    pub normals: Vec<[f32; 3]>,
    /// Source UV coords    (`vt`)
    pub uvs: Vec<[f32; 2]>,
    /// Groups / objects, each becoming one mesh in the scene
    pub groups: Vec<ObjGroup>,
    /// `mtllib` lines (relative file names)
    pub mtllibs: Vec<String>,
}

/// A named object / group inside an OBJ file.
#[derive(Debug)]
pub(crate) struct ObjGroup {
    pub name: String,
    /// Ordered list of face runs; each run may switch material mid-group
    pub face_runs: Vec<FaceRun>,
}

/// A contiguous block of faces that all use the same material.
#[derive(Debug)]
pub(crate) struct FaceRun {
    /// Material name from `usemtl` (empty string = no material)
    pub material: String,
    pub faces: Vec<ObjFace>,
}

/// A single polygon (3-or-more vertex references).
#[derive(Debug)]
pub(crate) struct ObjFace {
    /// Each element is `(pos_index, uv_index, normal_index)`.
    /// Indices are already 0-based and are `None` where the attribute was
    /// omitted in the face definition.
    pub refs: Vec<(usize, Option<usize>, Option<usize>)>,
    /// Smoothing group at the time this face was defined. 0 = off.
    pub smoothing_group: u32,
}

// ── MTL document ─────────────────────────────────────────────────────────────

/// Parsed contents of a `.mtl` material library.
#[derive(Debug, Default)]
pub(crate) struct MtlData {
    pub materials: HashMap<String, MtlMaterial>,
}

#[derive(Debug, Clone)]
pub(crate) struct MtlMaterial {
    pub name: String,
    /// Ambient colour (`Ka`)
    pub ka: [f32; 3],
    /// Diffuse colour (`Kd`) — mapped to `base_color_factor`
    pub kd: [f32; 3],
    /// Specular colour (`Ks`)
    pub ks: [f32; 3],
    /// Emissive colour (`Ke`)
    pub ke: [f32; 3],
    /// Dissolve / opacity (`d`) — 1.0 = fully opaque
    pub dissolve: f32,
    /// Specular exponent (`Ns`) — 0 … 1000
    pub ns: f32,
    /// PBR roughness scalar (`Pr`)
    pub pr: Option<f32>,
    /// PBR metallic scalar (`Pm`)
    pub pm: Option<f32>,
    /// Diffuse texture (`map_Kd`)
    pub map_kd: Option<String>,
    /// Specular texture (`map_Ks`)
    pub map_ks: Option<String>,
    /// Normal / bump map (`map_bump`, `bump`, `norm`)
    pub map_bump: Option<String>,
    /// Roughness map (`map_Ns` or `map_Pr`)
    pub map_roughness: Option<String>,
    /// Metallic texture (`map_Pm`)
    pub map_pm: Option<String>,
    /// Emissive texture (`map_Ke`)
    pub map_ke: Option<String>,
}

impl Default for MtlMaterial {
    fn default() -> Self {
        Self {
            name: String::new(),
            ka: [0.2; 3],
            kd: [0.8; 3],
            ks: [0.0; 3],
            ke: [0.0; 3],
            dissolve: 1.0,
            ns: 32.0,
            pr: None,
            pm: None,
            map_kd: None,
            map_ks: None,
            map_bump: None,
            map_roughness: None,
            map_pm: None,
            map_ke: None,
        }
    }
}

// ── OBJ Parser ────────────────────────────────────────────────────────────────

/// Parse a Wavefront OBJ text string into [`ObjData`].
pub(crate) fn parse_obj(src: &str) -> Result<ObjData, SolidError> {
    let mut data = ObjData::default();
    let mut current_group = ObjGroup {
        name: String::from("default"),
        face_runs: Vec::new(),
    };
    let mut current_material = String::new();
    let mut current_faces: Vec<ObjFace> = Vec::new();
    let mut current_smoothing_group: u32 = 0;

    for raw_line in src.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        let mut tokens = line.splitn(2, |c: char| c.is_whitespace());
        let keyword = tokens.next().unwrap_or("").to_ascii_lowercase();
        let rest = tokens.next().unwrap_or("").trim();

        match keyword.as_str() {
            "v" => {
                if let Some(p) = parse_vec3(rest) {
                    let color = parse_vertex_color(rest);
                    if color.is_some() || !data.colors.is_empty() {
                        data.colors.resize(data.positions.len(), None);
                        data.colors.push(color);
                    }
                    data.positions.push(p);
                }
            }
            "vn" => {
                if let Some(n) = parse_vec3(rest) {
                    data.normals.push(n);
                }
            }
            "vt" => {
                if let Some(uv) = parse_vec2(rest) {
                    data.uvs.push(uv);
                }
            }
            "f" => {
                current_faces.push(parse_face(rest, &data, current_smoothing_group)?);
            }
            "s" => {
                current_smoothing_group = if rest == "off" || rest == "0" {
                    0
                } else {
                    rest.parse().unwrap_or(0)
                };
            }
            "usemtl" => {
                if !current_faces.is_empty() {
                    current_group.face_runs.push(FaceRun {
                        material: current_material.clone(),
                        faces: std::mem::take(&mut current_faces),
                    });
                }
                current_material = rest.to_owned();
            }
            "g" | "o" => {
                // Flush current faces before switching group
                if !current_faces.is_empty() {
                    current_group.face_runs.push(FaceRun {
                        material: current_material.clone(),
                        faces: std::mem::take(&mut current_faces),
                    });
                }
                if !current_group.face_runs.is_empty() {
                    data.groups.push(current_group);
                }
                let name = if rest.is_empty() {
                    "group".to_owned()
                } else {
                    rest.to_owned()
                };
                current_group = ObjGroup {
                    name,
                    face_runs: Vec::new(),
                };
            }
            "mtllib" => {
                for lib in rest.split_whitespace() {
                    data.mtllibs.push(lib.to_owned());
                }
            }
            _ => {}
        }
    }

    // Flush final group
    if !current_faces.is_empty() {
        current_group.face_runs.push(FaceRun {
            material: current_material,
            faces: current_faces,
        });
    }
    if !current_group.face_runs.is_empty() || data.groups.is_empty() {
        data.groups.push(current_group);
    }

    Ok(data)
}

// ── MTL Parser ────────────────────────────────────────────────────────────────

/// Parse a Wavefront MTL text string into [`MtlData`].
pub(crate) fn parse_mtl(src: &str) -> MtlData {
    let mut out = MtlData::default();
    let mut cur: Option<MtlMaterial> = None;

    for raw_line in src.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        let mut tokens = line.splitn(2, |c: char| c.is_whitespace());
        let keyword = tokens.next().unwrap_or("").to_ascii_lowercase();
        let rest = tokens.next().unwrap_or("").trim();

        match keyword.as_str() {
            "newmtl" => {
                if let Some(m) = cur.take() {
                    out.materials.insert(m.name.clone(), m);
                }
                let mut m = MtlMaterial::default();
                m.name = rest.to_owned();
                cur = Some(m);
            }
            _ if cur.is_none() => {}
            "ka" => {
                if let Some(v) = parse_vec3(rest) {
                    cur.as_mut().unwrap().ka = v;
                }
            }
            "kd" => {
                if let Some(v) = parse_vec3(rest) {
                    cur.as_mut().unwrap().kd = v;
                }
            }
            "ks" => {
                if let Some(v) = parse_vec3(rest) {
                    cur.as_mut().unwrap().ks = v;
                }
            }
            "ke" => {
                if let Some(v) = parse_vec3(rest) {
                    cur.as_mut().unwrap().ke = v;
                }
            }
            "d" => {
                if let Ok(v) = rest.parse::<f32>() {
                    cur.as_mut().unwrap().dissolve = v;
                }
            }
            "tr" => {
                // Tr = 1 - d
                if let Ok(v) = rest.parse::<f32>() {
                    cur.as_mut().unwrap().dissolve = 1.0 - v;
                }
            }
            "ns" => {
                if let Ok(v) = rest.parse::<f32>() {
                    cur.as_mut().unwrap().ns = v;
                }
            }
            "map_kd" => {
                cur.as_mut().unwrap().map_kd = Some(strip_options(rest).to_owned());
            }
            "map_ks" => {
                cur.as_mut().unwrap().map_ks = Some(strip_options(rest).to_owned());
            }
            "map_bump" | "bump" => {
                // Skip `-bm` and other option flags
                let path = strip_options(rest);
                if !path.is_empty() {
                    cur.as_mut().unwrap().map_bump = Some(path.to_owned());
                }
            }
            "norm" => {
                let path = strip_options(rest);
                if !path.is_empty() {
                    cur.as_mut().unwrap().map_bump = Some(path.to_owned());
                }
            }
            "map_ns" | "map_pr" => {
                cur.as_mut().unwrap().map_roughness = Some(strip_options(rest).to_owned());
            }
            "pr" => {
                if let Ok(v) = rest.parse::<f32>() {
                    cur.as_mut().unwrap().pr = Some(v);
                }
            }
            "pm" => {
                if let Ok(v) = rest.parse::<f32>() {
                    cur.as_mut().unwrap().pm = Some(v);
                }
            }
            "map_pm" => {
                cur.as_mut().unwrap().map_pm = Some(strip_options(rest).to_owned());
            }
            "map_ke" => {
                cur.as_mut().unwrap().map_ke = Some(strip_options(rest).to_owned());
            }
            _ => {}
        }
    }
    if let Some(m) = cur {
        out.materials.insert(m.name.clone(), m);
    }
    out
}

// ── Helpers ───────────────────────────────────────────────────────────────────

fn parse_vec3(s: &str) -> Option<[f32; 3]> {
    let mut it = s.split_whitespace();
    let x = it.next()?.parse().ok()?;
    let y = it.next()?.parse().ok()?;
    let z = it.next()?.parse().ok()?;
    Some([x, y, z])
}

/// The colour of a `v` line: the widespread `v x y z r g b` extension. Four
/// numbers are a position and its weight.
fn parse_vertex_color(s: &str) -> Option<[f32; 3]> {
    let mut it = s.split_whitespace().skip(3).map(str::parse::<f32>);
    let mut next = || it.next()?.ok();
    Some([next()?, next()?, next()?])
}

fn parse_vec2(s: &str) -> Option<[f32; 2]> {
    let mut it = s.split_whitespace();
    let x = it.next()?.parse().ok()?;
    let y = it.next().and_then(|v| v.parse().ok()).unwrap_or(0.0);
    Some([x, y])
}

/// Resolve a 1-based OBJ index (may be negative) to a 0-based index.
fn resolve_idx(raw: i64, len: usize) -> Option<usize> {
    if raw == 0 {
        return None;
    }
    let idx = if raw < 0 {
        (len as i64 + raw) as usize
    } else {
        (raw - 1) as usize
    };
    if idx < len {
        Some(idx)
    } else {
        None
    }
}

/// Parse an OBJ face line like `1/2/3 4//5 6`.
///
/// Returns an error instead of silently dropping faces that reference
/// out-of-range vertices (or have too few corners).
fn parse_face(rest: &str, data: &ObjData, smoothing_group: u32) -> Result<ObjFace, SolidError> {
    let mut refs = Vec::new();
    for token in rest.split_whitespace() {
        let mut parts = token.splitn(3, '/');
        let vi_raw: i64 = parts
            .next()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| SolidError::parse(format!("bad OBJ face vertex '{token}'")))?;
        let vt_raw: Option<i64> =
            parts
                .next()
                .and_then(|s| if s.is_empty() { None } else { s.parse().ok() });
        let vn_raw: Option<i64> =
            parts
                .next()
                .and_then(|s| if s.is_empty() { None } else { s.parse().ok() });

        let vi = resolve_idx(vi_raw, data.positions.len()).ok_or_else(|| {
            SolidError::parse(format!(
                "OBJ face vertex index {vi_raw} out of range ({} vertices)",
                data.positions.len()
            ))
        })?;
        let vt = match vt_raw {
            Some(i) => Some(resolve_idx(i, data.uvs.len()).ok_or_else(|| {
                SolidError::parse(format!(
                    "OBJ face uv index {i} out of range ({} uvs)",
                    data.uvs.len()
                ))
            })?),
            None => None,
        };
        let vn = match vn_raw {
            Some(i) => Some(resolve_idx(i, data.normals.len()).ok_or_else(|| {
                SolidError::parse(format!(
                    "OBJ face normal index {i} out of range ({} normals)",
                    data.normals.len()
                ))
            })?),
            None => None,
        };

        refs.push((vi, vt, vn));
    }
    if refs.len() < 3 {
        return Err(SolidError::parse(format!(
            "OBJ face has {} corners (needs at least 3)",
            refs.len()
        )));
    }
    Ok(ObjFace {
        refs,
        smoothing_group,
    })
}

/// The file a texture statement names: what follows its options. A file's name
/// can hold spaces, so it is the rest of the line as written.
fn strip_options(s: &str) -> &str {
    let mut rest = s.trim();
    while rest.starts_with('-') {
        let (flag, after) = split_word(rest);
        // `-o`, `-s` and `-t` take one to three numbers; `-mm` takes two.
        let (least, most) = match flag {
            "-o" | "-s" | "-t" => (1, 3),
            "-mm" => (2, 2),
            _ => (1, 1),
        };
        rest = after;
        for taken in 0..most {
            let (value, after) = split_word(rest);
            // The last word is the file, whatever it looks like.
            if after.is_empty() || (taken >= least && value.parse::<f64>().is_err()) {
                break;
            }
            rest = after;
        }
    }
    rest
}

/// The first word of `s` and what follows it.
fn split_word(s: &str) -> (&str, &str) {
    match s.split_once(char::is_whitespace) {
        Some((word, rest)) => (word, rest.trim_start()),
        None => (s, ""),
    }
}

#[cfg(test)]
mod texture_path_tests {
    use super::strip_options;

    #[test]
    fn a_file_name_keeps_its_spaces_after_the_options() {
        for (line, file) in [
            ("check er.png", "check er.png"),
            ("-bm 0.5 normal map.png", "normal map.png"),
            ("-s 2 2 1 -o 0.5 brick wall.png", "brick wall.png"),
            ("-mm 0 1 -clamp on 2.png", "2.png"),
            ("-s 2 7", "7"),
        ] {
            assert_eq!(strip_options(line), file, "{line}");
        }
    }
}
