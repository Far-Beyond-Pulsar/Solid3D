//! [`Scene`] → [`UsdDoc`], for the USDA writer: `def Xform` / `def Mesh` /
//! `def Material` prims and `UsdPreviewSurface` shaders. Loading is in
//! [`crate::import`].

use std::collections::HashMap;

use glam::{Vec2, Vec3};

use solid_rs::{
    scene::{ImageSource, Material, Mesh, Scene},
    SolidError,
};

use crate::document::{Attribute, Prim, Relationship, Specifier, StageMeta, UsdDoc, UsdValue};

// ── scene → doc ───────────────────────────────────────────────────────────────

/// Convert a SolidRS [`Scene`] into a [`UsdDoc`].
pub fn scene_to_doc(scene: &Scene) -> Result<UsdDoc, SolidError> {
    let mut doc = UsdDoc::new();

    // Stage metadata
    doc.meta = StageMeta {
        time_codes_per_second: None,
        up_axis: Some("Y".into()),
        meters_per_unit: Some(1.0),
        default_prim: if scene.name.is_empty() {
            Some("Root".into())
        } else {
            Some(scene.name.clone())
        },
        doc: None,
        sub_layers: Vec::new(),
        extra: HashMap::new(),
    };

    // ── Materials ────────────────────────────────────────────────────────
    let mut mat_prims: Vec<Prim> = Vec::new();
    for (i, mat) in scene.materials.iter().enumerate() {
        mat_prims.push(build_material_prim(mat, i, scene));
    }

    // ── Scene-graph prim ─────────────────────────────────────────────────
    let root_name = if scene.name.is_empty() {
        "Root"
    } else {
        &scene.name
    };
    let mut root_prim = Prim::new(Specifier::Def, "Xform", root_name);

    // Embed materials under root
    for mp in mat_prims {
        root_prim.children.push(mp);
    }

    // Meshes and hierarchy
    for &root_id in &scene.roots {
        if let Some(node) = scene.node(root_id) {
            let child = build_node_prim(node, scene);
            root_prim.children.push(child);
        }
    }

    doc.root_prims.push(root_prim);
    Ok(doc)
}

fn build_material_prim(mat: &Material, idx: usize, scene: &Scene) -> Prim {
    let mat_name = sanitise_name(if mat.name.is_empty() {
        format!("Material{idx}")
    } else {
        mat.name.clone()
    });

    let mut mat_prim = Prim::new(Specifier::Def, "Material", &mat_name);

    // UsdPreviewSurface shader
    let shader_name = format!("{mat_name}_Shader");
    let mut shader = Prim::new(Specifier::Def, "Shader", &shader_name);

    shader.attributes.push(
        Attribute::new(
            "info:id",
            "token",
            UsdValue::Token("UsdPreviewSurface".into()),
        )
        .uniform(),
    );

    let [r, g, b, _] = mat.base_color_factor.to_array();
    shader.attributes.push(Attribute::new(
        "inputs:diffuseColor",
        "color3f",
        UsdValue::Vec3f([r as f64, g as f64, b as f64]),
    ));

    let [er, eg, eb] = mat.emissive_factor.to_array();
    shader.attributes.push(Attribute::new(
        "inputs:emissiveColor",
        "color3f",
        UsdValue::Vec3f([er as f64, eg as f64, eb as f64]),
    ));

    shader.attributes.push(Attribute::new(
        "inputs:roughness",
        "float",
        UsdValue::Float(mat.roughness_factor as f64),
    ));
    shader.attributes.push(Attribute::new(
        "inputs:metallic",
        "float",
        UsdValue::Float(mat.metallic_factor as f64),
    ));

    // Texture
    if let Some(tex_ref) = &mat.base_color_texture {
        if let Some(tex) = scene.textures.get(tex_ref.texture_index) {
            if let Some(img) = scene.images.get(tex.image_index) {
                let uri = match &img.source {
                    ImageSource::Uri(u) => u.clone(),
                    ImageSource::Embedded { .. } => format!("{}_{}.png", mat_name, tex.image_index),
                };
                let tex_shader_name = format!("{mat_name}_DiffuseTex");
                let mut tex_shader = Prim::new(Specifier::Def, "Shader", &tex_shader_name);
                tex_shader.attributes.push(
                    Attribute::new("info:id", "token", UsdValue::Token("UsdUVTexture".into()))
                        .uniform(),
                );
                tex_shader.attributes.push(Attribute::new(
                    "inputs:file",
                    "asset",
                    UsdValue::Asset(uri),
                ));
                mat_prim.children.push(tex_shader);
            }
        }
    }

    mat_prim.children.push(shader);

    // surface output
    mat_prim.relationships.push(Relationship::new(
        "outputs:surface",
        vec![format!("/Root/{mat_name}/{shader_name}.outputs:surface")],
    ));

    mat_prim
}

fn build_node_prim(node: &solid_rs::scene::Node, scene: &Scene) -> Prim {
    let node_name = sanitise_name(if node.name.is_empty() {
        format!("Node{}", node.id.0)
    } else {
        node.name.clone()
    });

    let prim_type = if node.mesh.is_some() { "Mesh" } else { "Xform" };
    let mut prim = Prim::new(Specifier::Def, prim_type, &node_name);

    // Transform
    let tf = &node.transform;
    if !tf.is_identity() {
        prim.attributes.push(Attribute::new(
            "xformOp:translate",
            "double3",
            UsdValue::Vec3f([
                tf.translation.x as f64,
                tf.translation.y as f64,
                tf.translation.z as f64,
            ]),
        ));
        let (ax, ay, az) = tf.rotation.to_euler(glam::EulerRot::XYZ);
        prim.attributes.push(Attribute::new(
            "xformOp:rotateXYZ",
            "float3",
            UsdValue::Vec3f([
                ax.to_degrees() as f64,
                ay.to_degrees() as f64,
                az.to_degrees() as f64,
            ]),
        ));
        prim.attributes.push(Attribute::new(
            "xformOp:scale",
            "float3",
            UsdValue::Vec3f([tf.scale.x as f64, tf.scale.y as f64, tf.scale.z as f64]),
        ));
        prim.attributes.push(Attribute::new(
            "xformOpOrder",
            "token[]",
            UsdValue::TokenArray(vec![
                "xformOp:translate".into(),
                "xformOp:rotateXYZ".into(),
                "xformOp:scale".into(),
            ]),
        ));
    }

    // Mesh data
    if let Some(mesh_idx) = node.mesh {
        if let Some(mesh) = scene.meshes.get(mesh_idx) {
            write_mesh_attrs(&mut prim, mesh, scene);
        }
    }

    // Children
    for &child_id in &node.children {
        if let Some(child) = scene.node(child_id) {
            prim.children.push(build_node_prim(child, scene));
        }
    }

    prim
}

fn write_mesh_attrs(prim: &mut Prim, mesh: &Mesh, scene: &Scene) {
    // Points
    let points: Vec<[f64; 3]> = mesh
        .vertices
        .iter()
        .map(|v| {
            [
                v.position.x as f64,
                v.position.y as f64,
                v.position.z as f64,
            ]
        })
        .collect();
    prim.attributes.push(Attribute::new(
        "points",
        "point3f[]",
        UsdValue::Vec3fArray(points),
    ));

    // Normals
    let has_normals = mesh.vertices.iter().any(|v| v.normal.is_some());
    if has_normals {
        let normals: Vec<[f64; 3]> = mesh
            .vertices
            .iter()
            .map(|v| {
                let n = v.normal.unwrap_or(Vec3::Y);
                [n.x as f64, n.y as f64, n.z as f64]
            })
            .collect();
        prim.attributes.push(Attribute::new(
            "normals",
            "normal3f[]",
            UsdValue::Vec3fArray(normals),
        ));
    }

    // UVs
    let has_uvs = mesh.vertices.iter().any(|v| v.uvs[0].is_some());
    if has_uvs {
        let uvs: Vec<[f64; 3]> = mesh
            .vertices
            .iter()
            .map(|v| {
                let uv = v.uvs[0].unwrap_or(Vec2::ZERO);
                [uv.x as f64, uv.y as f64, 0.0]
            })
            .collect();
        prim.attributes.push(Attribute::new(
            "primvars:st",
            "texCoord2f[]",
            UsdValue::Vec3fArray(uvs),
        ));
    }

    // Face topology — reconstruct from flat index buffer
    let (face_counts, face_indices, mat_rel) = mesh_to_faces(mesh);
    prim.attributes.push(Attribute::new(
        "faceVertexCounts",
        "int[]",
        UsdValue::IntArray(face_counts),
    ));
    prim.attributes.push(Attribute::new(
        "faceVertexIndices",
        "int[]",
        UsdValue::IntArray(face_indices),
    ));
    prim.attributes.push(Attribute::new(
        "subdivisionScheme",
        "token",
        UsdValue::Token("none".into()),
    ));

    // Double-sidedness is a mesh property in USD.
    let double_sided = mesh
        .primitives
        .iter()
        .filter_map(|p| p.material_index.and_then(|i| scene.materials.get(i)))
        .any(|m| m.double_sided);
    if double_sided {
        prim.attributes
            .push(Attribute::new("doubleSided", "bool", UsdValue::Bool(true)).uniform());
    }

    // Material binding
    if let Some(mat_idx) = mat_rel {
        if let Some(mat) = scene.materials.get(mat_idx) {
            let mat_name = sanitise_name(if mat.name.is_empty() {
                format!("Material{mat_idx}")
            } else {
                mat.name.clone()
            });
            let root_name = if scene.name.is_empty() {
                "Root"
            } else {
                &scene.name
            };
            prim.relationships.push(Relationship::new(
                "material:binding",
                vec![format!("/{root_name}/{mat_name}")],
            ));
        }
    }
}

/// Reconstruct face topology from a flat triangle list.
/// Returns (faceVertexCounts, faceVertexIndices, optional_material_index).
fn mesh_to_faces(mesh: &Mesh) -> (Vec<i64>, Vec<i64>, Option<usize>) {
    let mut face_counts = Vec::new();
    let mut face_indices = Vec::new();
    let mut mat_idx = None;

    for prim in &mesh.primitives {
        if mat_idx.is_none() {
            mat_idx = prim.material_index;
        }
        // Each group of 3 indices → one triangle face
        let mut i = 0;
        while i + 2 < prim.indices.len() {
            face_counts.push(3);
            face_indices.push(prim.indices[i] as i64);
            face_indices.push(prim.indices[i + 1] as i64);
            face_indices.push(prim.indices[i + 2] as i64);
            i += 3;
        }
    }

    (face_counts, face_indices, mat_idx)
}

/// Replace characters that are invalid in USD prim names.
fn sanitise_name(s: String) -> String {
    s.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}
