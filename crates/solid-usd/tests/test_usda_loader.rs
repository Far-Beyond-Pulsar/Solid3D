//! Tests for the USDA loader (parse from hand-crafted USDA strings).

mod common;

use glam::Vec3;
use solid_rs::prelude::LoadOptions;
use solid_rs::traits::Loader;
use solid_usd::UsdLoader;
use std::io::Cursor;

fn load_usda(src: &str) -> solid_rs::scene::Scene {
    UsdLoader
        .load(&mut Cursor::new(src.as_bytes()), &LoadOptions::default())
        .expect("load failed")
}

// ── Stage metadata ────────────────────────────────────────────────────────────

#[test]
fn loader_reads_up_axis() {
    let src = r#"#usda 1.0
( upAxis = "Y" )
def Xform "Root" {}
"#;
    let scene = load_usda(src);
    let up = scene.metadata.extra.get("upAxis");
    assert!(up.is_some(), "upAxis should be in scene metadata");
}

#[test]
fn loader_reads_meters_per_unit_only_when_stated() {
    let read = |src: &str| {
        let scene = load_usda(src);
        scene
            .metadata
            .extra
            .get("metersPerUnit")
            .and_then(|value| value.as_float())
    };
    let stated = r#"#usda 1.0
( metersPerUnit = 0.01 )
def Xform "Root" {}
"#;
    assert_eq!(read(stated), Some(0.01));
    let silent = r#"#usda 1.0
def Xform "Root" {}
"#;
    assert_eq!(read(silent), None);
}

// ── Mesh geometry ─────────────────────────────────────────────────────────────

const TRIANGLE_USDA: &str = r#"#usda 1.0
(
    upAxis = "Y"
    defaultPrim = "Root"
)

def Xform "Root" {
    def Mesh "Triangle" {
        point3f[] points = [(0, 1, 0), (-1, -1, 0), (1, -1, 0)]
        int[] faceVertexCounts = [3]
        int[] faceVertexIndices = [0, 1, 2]
        normal3f[] normals = [(0, 0, 1), (0, 0, 1), (0, 0, 1)]
        uniform token subdivisionScheme = "none"
    }
}
"#;

#[test]
fn loader_triangle_vertex_count() {
    let scene = load_usda(TRIANGLE_USDA);
    assert!(!scene.meshes.is_empty(), "should have at least one mesh");
    assert_eq!(
        scene.meshes[0].vertices.len(),
        3,
        "triangle should have 3 vertices"
    );
}

#[test]
fn loader_triangle_positions() {
    let scene = load_usda(TRIANGLE_USDA);
    let positions: Vec<Vec3> = scene.meshes[0]
        .vertices
        .iter()
        .map(|v| v.position)
        .collect();
    assert!((positions[0] - Vec3::new(0.0, 1.0, 0.0)).length() < 1e-4);
    assert!((positions[1] - Vec3::new(-1.0, -1.0, 0.0)).length() < 1e-4);
    assert!((positions[2] - Vec3::new(1.0, -1.0, 0.0)).length() < 1e-4);
}

#[test]
fn loader_triangle_normals() {
    let scene = load_usda(TRIANGLE_USDA);
    for v in &scene.meshes[0].vertices {
        let n = v.normal.expect("normal should be present");
        assert!(
            (n - Vec3::Z).length() < 1e-4,
            "normal should be Vec3::Z, got {n:?}"
        );
    }
}

#[test]
fn loader_triangle_indices() {
    let scene = load_usda(TRIANGLE_USDA);
    assert_eq!(scene.meshes[0].primitives[0].indices.len(), 3);
}

// ── Material ──────────────────────────────────────────────────────────────────

const MATERIAL_USDA: &str = r#"#usda 1.0
( defaultPrim = "Root" )

def Xform "Root" {
    def Material "RedMat" {
        rel outputs:surface = </Root/RedMat/RedMat_Shader.outputs:surface>
        def Shader "RedMat_Shader" {
            uniform token info:id = "UsdPreviewSurface"
            color3f inputs:diffuseColor = (0.8, 0.1, 0.1)
            float inputs:roughness = 0.5
            float inputs:metallic = 0.1
        }
    }
    def Mesh "Cube" {
        point3f[] points = [(0, 0, 0), (1, 0, 0), (1, 1, 0)]
        int[] faceVertexCounts = [3]
        int[] faceVertexIndices = [0, 1, 2]
        rel material:binding = </Root/RedMat>
        uniform token subdivisionScheme = "none"
    }
}
"#;

#[test]
fn loader_material_count() {
    let scene = load_usda(MATERIAL_USDA);
    assert_eq!(scene.materials.len(), 1, "should have one material");
}

#[test]
fn loader_material_base_color() {
    let scene = load_usda(MATERIAL_USDA);
    let c = scene.materials[0].base_color_factor;
    assert!((c.x - 0.8).abs() < 1e-4, "R mismatch: {}", c.x);
    assert!((c.y - 0.1).abs() < 1e-4, "G mismatch: {}", c.y);
}

#[test]
fn loader_material_roughness() {
    let scene = load_usda(MATERIAL_USDA);
    let r = scene.materials[0].roughness_factor;
    assert!((r - 0.5).abs() < 1e-4, "roughness mismatch: {r}");
}

#[test]
fn loader_material_binding() {
    let scene = load_usda(MATERIAL_USDA);
    // Material binding resolved means the mesh primitive has a material index
    assert!(
        scene.meshes[0].primitives[0].material_index.is_some(),
        "mesh should have a material binding",
    );
}

// ── Quad face triangulation ───────────────────────────────────────────────────

const QUAD_USDA: &str = r#"#usda 1.0
def Xform "Root" {
    def Mesh "Quad" {
        point3f[] points = [(0,0,0), (1,0,0), (1,1,0), (0,1,0)]
        int[] faceVertexCounts = [4]
        int[] faceVertexIndices = [0, 1, 2, 3]
        uniform token subdivisionScheme = "none"
    }
}
"#;

#[test]
fn loader_quad_triangulated_to_6_indices() {
    let scene = load_usda(QUAD_USDA);
    assert!(!scene.meshes.is_empty());
    // One quad = 2 triangles = 6 indices
    assert_eq!(
        scene.meshes[0].primitives[0].indices.len(),
        6,
        "quad should be fan-triangulated into 6 indices"
    );
}

// ── Reject binary USD ─────────────────────────────────────────────────────────

#[test]
fn loader_rejects_binary_usdc() {
    let fake_usdc = b"PXR-USDC\x00\x00\x00\x00";
    let result = UsdLoader.load(
        &mut Cursor::new(fake_usdc.as_ref()),
        &LoadOptions::default(),
    );
    assert!(result.is_err(), "binary USDC should be rejected");
}

// ── Vertex colours ────────────────────────────────────────────────────────────

#[test]
fn loader_reads_display_colour_and_opacity() {
    let load = |primvars: &str| {
        let usda = format!(
            r#"#usda 1.0
def Mesh "Tri" {{
    point3f[] points = [(0, 0, 0), (1, 0, 0), (1, 1, 0)]
    int[] faceVertexCounts = [3]
    int[] faceVertexIndices = [0, 1, 2]
    {primvars}
}}
"#
        );
        let scene = UsdLoader
            .load(&mut Cursor::new(usda.as_bytes()), &LoadOptions::default())
            .expect("USDA must load");
        scene.meshes[0]
            .vertices
            .iter()
            .map(|v| v.colors[0])
            .collect::<Vec<_>>()
    };
    let a_vertex = load(
        "color3f[] primvars:displayColor = [(1, 0, 0), (0, 0.5, 0), (0, 0, 1)] (interpolation = \"vertex\")
    float[] primvars:displayOpacity = [0.5] (interpolation = \"constant\")",
    );
    assert_eq!(a_vertex[1], Some(glam::Vec4::new(0.0, 0.5, 0.0, 0.5)));
    assert_eq!(a_vertex[2], Some(glam::Vec4::new(0.0, 0.0, 1.0, 0.5)));
    let whole = load("color3f[] primvars:displayColor = [(0.25, 0.5, 1)]");
    assert_eq!(whole, [Some(glam::Vec4::new(0.25, 0.5, 1.0, 1.0)); 3]);
    assert_eq!(load(""), [None; 3]);
}

#[test]
fn a_skeleton_that_is_not_read_is_reported() {
    let source = "#usda 1.0\ndef SkelRoot \"Rig\" {\n    def Skeleton \"Bones\" {\n    }\n}\n";
    let scene = UsdLoader
        .load(
            &mut std::io::Cursor::new(source.as_bytes()),
            &Default::default(),
        )
        .unwrap();
    let solid_rs::value::Value::String(warnings) = &scene.metadata.extra["usd.warnings"] else {
        panic!("no warnings");
    };
    assert!(warnings.contains("skeletons"), "{warnings}");
}
