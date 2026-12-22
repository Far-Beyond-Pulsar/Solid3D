//! Composition: references, payloads, `PointInstancer` and instancing (#66).

use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};

use glam::{Mat4, Vec3};
use solid_rs::prelude::*;
use solid_rs::scene::ImageSource;
use solid_usd::UsdLoader;

fn data(file: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(file)
}

fn load_path(path: &Path) -> Result<Scene, SolidError> {
    let mut registry = Registry::new();
    registry.register_loader(UsdLoader);
    registry.load_file(path)
}

/// Writes `files` below a fresh folder and returns it.
fn folder(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    for (file, text) in files {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    dir
}

/// The error of loading `root.usda` from a folder holding `files`.
fn error(name: &str, files: &[(&str, &str)]) -> String {
    let dir = folder(name, files);
    match load_path(&dir.join("root.usda")) {
        Ok(_) => panic!("{name} must not load"),
        Err(e) => e.to_string(),
    }
}

/// Every drawn mesh with its world matrix.
fn placements(scene: &Scene) -> Vec<(usize, Mat4)> {
    let mut out = Vec::new();
    let mut stack: Vec<_> = scene.roots.iter().map(|&r| (r, Mat4::IDENTITY)).collect();
    while let Some((id, parent)) = stack.pop() {
        let node = scene.node(id).unwrap();
        let t = &node.transform;
        let world =
            parent * Mat4::from_scale_rotation_translation(t.scale, t.rotation, t.translation);
        if let Some(mesh) = node.mesh {
            out.push((mesh, world));
        }
        stack.extend(node.children.iter().map(|&c| (c, world)));
    }
    out
}

fn expanded_triangles(scene: &Scene) -> usize {
    placements(scene)
        .iter()
        .map(|(m, _)| scene.meshes[*m].total_indices() / 3)
        .sum()
}

#[test]
fn instancers_and_references_share_meshes() {
    let scene = load_path(&data("plant/plant.usda")).unwrap();
    // The blade and the bark, however often they are used.
    assert_eq!(scene.meshes.len(), 2);
    // Leaf, leaf, twig with two buds, and the instanceable reference.
    assert_eq!(expanded_triangles(&scene), 1 + 1 + (2 + 2) + 1);
    assert_eq!(placements(&scene).len(), 6);
    assert!(!scene.metadata.extra.contains_key("usd.warnings"));

    // One material for every copy, double sided from the mesh, its texture
    // relative to the asset's folder.
    let blade = scene.meshes.iter().position(|m| m.name == "Blade").unwrap();
    let material = scene.meshes[blade].primitives[0].material_index.unwrap();
    assert_eq!(scene.materials.len(), 1);
    assert!(scene.materials[material].double_sided);
    let texture = scene.materials[material]
        .base_color_texture
        .as_ref()
        .unwrap();
    let image = &scene.images[scene.textures[texture.texture_index].image_index];
    assert!(
        matches!(&image.source, ImageSource::Uri(u) if u == "parts/textures/leaf.png"),
        "{:?}",
        image.source
    );
}

#[test]
fn instances_are_placed_by_position_orientation_and_scale() {
    let scene = load_path(&data("plant/plant.usda")).unwrap();
    let blade = scene.meshes.iter().position(|m| m.name == "Blade").unwrap();
    let corner: Vec<Vec3> = placements(&scene)
        .iter()
        .filter(|(m, _)| *m == blade)
        .map(|(_, world)| world.transform_point3(Vec3::X))
        .collect();
    for expected in [
        Vec3::new(1.0, 1.0, 0.0),
        // Twice the size, a quarter turn about Z, then moved.
        Vec3::new(1.0, 3.0, 0.0),
        // Buds sit on the twig's instance.
        Vec3::new(11.0, 0.0, 1.0),
        Vec3::new(11.0, 0.0, 2.0),
        // The instanceable reference.
        Vec3::new(6.0, 0.0, 0.0),
    ] {
        assert!(
            corner.iter().any(|c| c.distance(expected) < 1e-4),
            "no leaf corner at {expected}: {corner:?}"
        );
    }
    let bark = scene.meshes.iter().find(|m| m.name == "Bark").unwrap();
    assert!(bark.vertices.iter().all(|v| v.normal == Some(Vec3::Z)));
}

#[test]
fn a_local_override_makes_its_own_copy() {
    let root = r#"#usda 1.0
def "A" (references = @leaf.usda@) {}
def "B" (references = @leaf.usda@) {
    over "Blade" { bool doubleSided = 0 }
}
"#;
    let leaf = std::fs::read_to_string(data("plant/parts/leaf.usda")).unwrap();
    let dir = folder("override", &[("root.usda", root), ("leaf.usda", &leaf)]);
    let scene = load_path(&dir.join("root.usda")).unwrap();
    assert_eq!(scene.meshes.len(), 2);
    let sided: Vec<bool> = scene
        .meshes
        .iter()
        .map(|m| scene.materials[m.primitives[0].material_index.unwrap()].double_sided)
        .collect();
    assert_eq!(sided, [true, false]);
}

#[test]
fn sublayers_inherits_subsets_and_matrices() {
    let root = r#"#usda 1.0
( subLayers = [@base.usda@] )
over "M" {
    matrix4d xformOp:transform = ( (1,0,0,0), (0,1,0,0), (0,0,1,0), (5,6,7,1) )
    uniform token[] xformOpOrder = ["xformOp:transform"]
}
"#;
    let base = r#"#usda 1.0
class "Proto" {
    point3f[] points = [(0, 0, 0), (1, 0, 0), (1, 1, 0), (0, 1, 0)]
    int[] faceVertexCounts = [3, 3]
    int[] faceVertexIndices = [0, 1, 2, 0, 2, 3]
}
def Material "Bark" {}
def Material "Leaf" {}
def Mesh "M" (inherits = </Proto>) {
    def GeomSubset "a" {
        uniform token elementType = "face"
        int[] indices = [1]
        rel material:binding = </Leaf>
    }
    rel material:binding = </Bark>
}
"#;
    let dir = folder("sublayers", &[("root.usda", root), ("base.usda", base)]);
    let scene = load_path(&dir.join("root.usda")).unwrap();
    // The class itself is not drawn.
    assert_eq!(scene.nodes.iter().filter(|n| n.mesh.is_some()).count(), 1);
    let mesh = &scene.meshes[0];
    let bound: Vec<&str> = mesh
        .primitives
        .iter()
        .map(|p| scene.materials[p.material_index.unwrap()].name.as_str())
        .collect();
    assert_eq!(bound, ["Bark", "Leaf"]);
    assert_eq!(
        placements(&scene)[0].1.w_axis.truncate(),
        Vec3::new(5.0, 6.0, 7.0)
    );
}

#[test]
fn a_reference_cycle_is_an_error() {
    let e = error(
        "cycle",
        &[
            (
                "root.usda",
                "#usda 1.0\ndef \"A\" (references = @b.usda@</B>) {}",
            ),
            (
                "b.usda",
                "#usda 1.0\ndef \"B\" (references = @root.usda@</A>) {}",
            ),
        ],
    );
    assert!(e.contains("cycle"), "{e}");

    for (name, text) in [
        ("self", "#usda 1.0\ndef \"A\" (references = </A>) {}"),
        (
            "ancestor",
            "#usda 1.0\ndef \"A\" { def \"B\" (references = </A>) {} }",
        ),
        (
            "mutual",
            "#usda 1.0\ndef \"A\" { def \"x\" (references = </B>) {} }\n\
             def \"B\" { def \"y\" (references = </A>) {} }",
        ),
        (
            "instancer",
            "#usda 1.0\ndef PointInstancer \"P\" {\n rel prototypes = </P>\n \
             int[] protoIndices = [0]\n point3f[] positions = [(0,0,0)]\n}",
        ),
    ] {
        let e = error(name, &[("root.usda", text)]);
        assert!(e.contains("cycle") || e.contains("itself"), "{name}: {e}");
    }
}

#[test]
fn nothing_outside_the_folder_is_read() {
    let dir = folder(
        "outside",
        &[
            ("secret.usda", "#usda 1.0\ndef \"S\" {}"),
            ("asset/root.usda", "#usda 1.0\n"),
        ],
    );
    let absolute = dir.join("secret.usda").to_string_lossy().replace('\\', "/");
    for asset in ["../secret.usda", "sub/../../secret.usda", &absolute] {
        std::fs::write(
            dir.join("asset/root.usda"),
            format!("#usda 1.0\ndef \"A\" (references = @{asset}@</S>) {{}}"),
        )
        .unwrap();
        let e = load_path(&dir.join("asset/root.usda"))
            .unwrap_err()
            .to_string();
        assert!(e.contains("outside"), "{asset}: {e}");
    }
}

#[test]
fn what_cannot_be_resolved_is_an_error_not_a_gap() {
    let missing = error(
        "missing",
        &[(
            "root.usda",
            "#usda 1.0\ndef \"A\" (references = @no.usda@) {}",
        )],
    );
    assert!(missing.contains("not found"), "{missing}");

    let no_default = error(
        "no_default",
        &[
            (
                "root.usda",
                "#usda 1.0\ndef \"A\" (references = @b.usda@) {}",
            ),
            ("b.usda", "#usda 1.0\ndef \"B\" {}"),
        ],
    );
    assert!(no_default.contains("defaultPrim"), "{no_default}");

    let usda = "#usda 1.0\ndef \"A\" (references = @b.usda@) {}";
    let no_folder = UsdLoader
        .load(&mut Cursor::new(usda.as_bytes()), &LoadOptions::default())
        .unwrap_err()
        .to_string();
    assert!(no_folder.contains("base_dir"), "{no_folder}");
}

#[test]
fn too_many_instances_are_an_error_not_a_truncation() {
    let list = |v: &str| vec![v; 1500].join(", ");
    let (zeros, points) = (list("0"), list("(0, 0, 0)"));
    let instancer = |name: &str, target: &str| {
        format!(
            "def PointInstancer \"{name}\" {{\n rel prototypes = <{target}>\n \
             int[] protoIndices = [{zeros}]\n point3f[] positions = [{points}]\n}}\n"
        )
    };
    let text = format!(
        "#usda 1.0\n{}class \"C\" {{ {} }}\ndef \"L\" {{}}\n",
        instancer("Outer", "/C/Inner"),
        instancer("Inner", "/L"),
    );
    let e = error("many", &[("root.usda", &text)]);
    assert!(e.contains("nodes"), "{e}");
}

#[test]
fn variant_sets_are_reported() {
    let text = "#usda 1.0\ndef \"A\" (variantSets = \"v\") {\n variantSet \"v\" = { \"x\" {} }\n}";
    let dir = folder("variants", &[("root.usda", text)]);
    let scene = load_path(&dir.join("root.usda")).unwrap();
    let warnings = format!("{:?}", scene.metadata.extra.get("usd.warnings"));
    assert!(warnings.contains("variantSets"), "{warnings}");
}

#[test]
fn a_usdz_resolves_references_inside_the_archive() {
    let leaf = std::fs::read(data("plant/parts/leaf.usda")).unwrap();
    let mut bytes = Vec::new();
    let mut zip = zip::ZipWriter::new(Cursor::new(&mut bytes));
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file("root.usda", options).unwrap();
    zip.write_all(b"#usda 1.0\ndef \"A\" (references = @parts/leaf.usda@) {}")
        .unwrap();
    zip.start_file("parts/leaf.usda", options).unwrap();
    zip.write_all(&leaf).unwrap();
    zip.start_file("parts/textures/leaf.png", options).unwrap();
    zip.write_all(b"png").unwrap();
    zip.finish().unwrap();
    let scene = UsdLoader
        .load(&mut Cursor::new(bytes), &LoadOptions::default())
        .unwrap();
    assert_eq!(scene.meshes.len(), 1);
    assert!(matches!(
        &scene.images[0].source,
        ImageSource::Embedded { data, .. } if data == b"png"
    ));
}
