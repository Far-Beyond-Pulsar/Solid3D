//! `doubleSided` is a mesh property in USD (#67).

use std::io::Cursor;

use solid_rs::prelude::*;
use solid_usd::{UsdLoader, UsdSaver};

fn load(usda: &str) -> Scene {
    UsdLoader
        .load(&mut Cursor::new(usda.as_bytes()), &LoadOptions::default())
        .expect("USDA must load")
}

fn mesh(name: &str, extra: &str) -> String {
    format!(
        r#"    def Mesh "{name}" {{
        point3f[] points = [(0, 0, 0), (1, 0, 0), (1, 1, 0)]
        int[] faceVertexCounts = [3]
        int[] faceVertexIndices = [0, 1, 2]
        {extra}
    }}
"#
    )
}

fn stage(meshes: &[String]) -> String {
    format!(
        r#"#usda 1.0
def Xform "Root" {{
    def Material "Leaf" {{
        def Shader "S" {{
            color3f inputs:diffuseColor = (0.1, 0.8, 0.1)
        }}
    }}
{}}}
"#,
        meshes.concat()
    )
}

const BOUND: &str = "rel material:binding = </Root/Leaf>";

fn sided(scene: &Scene, name: &str) -> bool {
    let mesh = scene.meshes.iter().find(|m| m.name == name).unwrap();
    let material = mesh.primitives[0].material_index.expect("has a material");
    scene.materials[material].double_sided
}

#[test]
fn a_double_sided_mesh_reaches_its_material() {
    let scene = load(&stage(&[mesh(
        "A",
        &format!("uniform bool doubleSided = 1\n        {BOUND}"),
    )]));
    assert!(sided(&scene, "A"));
    assert_eq!(scene.materials.len(), 1, "no copy when nobody disagrees");
}

#[test]
fn meshes_that_disagree_get_their_own_material() {
    let scene = load(&stage(&[
        mesh("A", &format!("bool doubleSided = true\n        {BOUND}")),
        mesh("B", BOUND),
        mesh("C", &format!("bool doubleSided = true\n        {BOUND}")),
    ]));
    assert!(sided(&scene, "A"));
    assert!(!sided(&scene, "B"));
    assert!(sided(&scene, "C"));
    assert_eq!(scene.materials.len(), 2, "one copy, shared by A and C");
    assert_ne!(scene.materials[0].name, scene.materials[1].name);
}

#[test]
fn a_double_sided_mesh_without_a_material_keeps_the_setting() {
    let scene = load(&stage(&[mesh("A", "bool doubleSided = true")]));
    assert!(sided(&scene, "A"));
}

#[test]
fn double_sided_survives_a_round_trip_on_the_mesh() {
    let scene = load(&stage(&[
        mesh("A", &format!("bool doubleSided = true\n        {BOUND}")),
        mesh("B", BOUND),
    ]));
    let mut saved = Vec::new();
    UsdSaver
        .save(&scene, &mut saved, &SaveOptions::default())
        .unwrap();
    let text = String::from_utf8(saved).unwrap();
    assert!(text.contains("uniform bool doubleSided = true"), "{text}");
    assert!(!text.contains("inputs:doubleSided"), "{text}");
    let again = load(&text);
    assert!(sided(&again, "A"));
    assert!(!sided(&again, "B"));
}
