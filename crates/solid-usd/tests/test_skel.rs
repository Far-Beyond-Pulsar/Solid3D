//! Skinned USD: skeletons, weights and joint animations.

use glam::{Mat4, Vec3};
use solid_rs::scene::{AnimationTarget, Scene};
use solid_rs::traits::Loader;
use solid_usd::UsdLoader;

fn try_load(bytes: &[u8]) -> Result<Scene, solid_rs::SolidError> {
    UsdLoader.load(&mut std::io::Cursor::new(bytes), &Default::default())
}

/// Two joints a metre apart, and a triangle that `Tip` moves at one corner.
/// The mesh is bound a metre along X from where its points are written.
const ARM: &str = r#"#usda 1.0
(
    timeCodesPerSecond = 10
)
def SkelRoot "Rig" {
    rel skel:skeleton = </Rig/Bones>
    def Skeleton "Bones" {
        uniform token[] joints = ["Base", "Base/Tip"]
        uniform matrix4d[] bindTransforms = [
            ((1,0,0,0), (0,1,0,0), (0,0,1,0), (0,0,0,1)),
            ((1,0,0,0), (0,1,0,0), (0,0,1,0), (0,1,0,1))]
        uniform matrix4d[] restTransforms = [
            ((1,0,0,0), (0,1,0,0), (0,0,1,0), (0,0,0,1)),
            ((1,0,0,0), (0,1,0,0), (0,0,1,0), (0,1,0,1))]
        rel skel:animationSource = </Rig/Bones/Wave>
        def SkelAnimation "Wave" {
            uniform token[] joints = ["Base/Tip"]
            float3[] translations = [(0, 1, 0)]
            quatf[] rotations.timeSamples = {
                11: [(0, 0, 0, 1)],
                1: [(1, 0, 0, 0)],
            }
            half3[] scales = [(1, 1, 1)]
        }
    }
    def Mesh "Body" {
        int[] faceVertexCounts = [3]
        int[] faceVertexIndices = [0, 1, 2]
        point3f[] points = [(0, 0, 0), (1, 0, 0), (0, 1, 0)]
        int[] primvars:skel:jointIndices = [0, 1, 0, 1, 0, 1] (
            elementSize = 2
            interpolation = "vertex"
        )
        float[] primvars:skel:jointWeights = [1, 0, 1, 0, 1, 3] (
            elementSize = 2
            interpolation = "vertex"
        )
        matrix4d primvars:skel:geomBindTransform = ((1,0,0,0), (0,1,0,0), (0,0,1,0), (1,0,0,1))
    }
}
"#;

#[test]
fn a_skinned_mesh_has_its_joints_weights_and_animation() {
    let scene = try_load(ARM.as_bytes()).unwrap();
    let [skin] = scene.skins.as_slice() else {
        panic!("{} skins", scene.skins.len());
    };
    let names: Vec<&str> = skin
        .joints
        .iter()
        .map(|&j| scene.node(j).unwrap().name.as_str())
        .collect();
    assert_eq!(names, ["Base", "Tip"]);
    assert_eq!(
        scene.node(skin.joints[0]).unwrap().children,
        [skin.joints[1]]
    );
    assert_eq!(
        skin.inverse_bind_matrix(1),
        Mat4::from_translation(Vec3::new(0.0, -1.0, 0.0))
    );
    assert_eq!(
        scene.node(skin.joints[1]).unwrap().transform.translation,
        Vec3::Y
    );

    let node = scene.nodes.iter().find(|n| n.skin == Some(0)).unwrap();
    assert_eq!(node.name, "Body");
    let mesh = &scene.meshes[node.mesh.unwrap()];
    assert_eq!(mesh.vertices[1].position, Vec3::new(2.0, 0.0, 0.0));
    let weights = mesh.vertices[2].skin_weights.as_ref().unwrap();
    // Strongest first, and summing to one.
    assert_eq!(weights.joints[..2], [1, 0]);
    assert_eq!(weights.weights, [0.75, 0.25, 0.0, 0.0]);

    let [clip] = scene.animations.as_slice() else {
        panic!("{} clips", scene.animations.len());
    };
    assert_eq!(clip.name, "Wave");
    let turn = clip
        .channels
        .iter()
        .find(|c| c.target == AnimationTarget::Rotation(skin.joints[1]))
        .unwrap();
    // Time codes 1 and 11 at ten a second, from the first; (w, x, y, z) in the
    // file, (x, y, z, w) here.
    assert_eq!(turn.times, [0.0, 1.0]);
    assert_eq!(turn.values, [0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0]);
    assert_eq!(clip.channels.len(), 3);
    assert!(!scene.metadata.extra.contains_key("usd.warnings"));
}

#[test]
fn one_set_of_weights_can_serve_every_point() {
    let source = ARM
        .replace("[0, 1, 0, 1, 0, 1]", "[1]")
        .replace("[1, 0, 1, 0, 1, 3]", "[1]")
        .replace("elementSize = 2", "elementSize = 1")
        .replace("interpolation = \"vertex\"", "interpolation = \"constant\"");
    let scene = try_load(source.as_bytes()).unwrap();
    for v in &scene.meshes[0].vertices {
        assert_eq!(v.skin_weights.as_ref().unwrap().joints[0], 1);
    }
}

#[test]
fn two_referenced_characters_get_a_skin_each() {
    let source = format!("{ARM}def Xform \"Left\" (prepend references = </Rig>) {{}}\n");
    let scene = try_load(source.as_bytes()).unwrap();
    assert_eq!(scene.skins.len(), 2);
    assert_ne!(scene.skins[0].joints, scene.skins[1].joints);
    assert_eq!(scene.animations.len(), 1);
    assert_eq!(scene.animations[0].channels.len(), 6);
}

#[test]
fn a_mesh_without_weights_stays_static() {
    let source = ARM.replace("primvars:skel:jointIndices", "primvars:unused");
    let scene = try_load(source.as_bytes()).unwrap();
    assert!(scene.skins.is_empty() && scene.animations.is_empty());
    assert_eq!(scene.meshes[0].vertices[1].position, Vec3::X);
    assert!(scene.meshes[0].vertices[1].skin_weights.is_none());
}

#[test]
fn blend_shapes_are_reported() {
    let source = ARM.replace(
        "def Mesh \"Body\" {",
        "def Mesh \"Body\" {\n        rel skel:blendShapeTargets = </Rig/Smile>",
    );
    let scene = try_load(source.as_bytes()).unwrap();
    let solid_rs::value::Value::String(warnings) = &scene.metadata.extra["usd.warnings"] else {
        panic!("no warnings");
    };
    assert!(warnings.contains("blend shapes"), "{warnings}");
}

#[test]
fn damaged_rigs_are_errors() {
    for (from, to) in [
        ("[0, 1, 0, 1, 0, 1]", "[0, 1, 0, 1, 0]"),
        ("[0, 1, 0, 1, 0, 1]", "[0, 1, 0, 1, 0, 9]"),
        ("[0, 1, 0, 1, 0, 1]", "[0, 1, 0, 1, 0, -1]"),
        ("elementSize = 2", "elementSize = -2"),
        ("[\"Base\", \"Base/Tip\"]", "[\"Base\", \"Base\"]"),
        ("[\"Base\", \"Base/Tip\"]", "[\"Base\"]"),
        ("bindTransforms", "otherTransforms"),
        ("11: [(0, 0, 0, 1)]", "11: [(0, 0, 0, 1), (0, 0, 0, 1)]"),
        ("[(0, 1, 0)]", "[]"),
    ] {
        let source = ARM.replace(from, to);
        assert_ne!(source, ARM, "{from}");
        let loaded = try_load(source.as_bytes());
        assert!(loaded.is_err(), "{from} -> {to} loaded");
    }
}

const BLENDER: [&[u8]; 2] = [
    include_bytes!("fixtures/blender_arm.usda"),
    include_bytes!("fixtures/blender_arm.usdc"),
];

#[test]
fn a_blender_export_reads_the_same_as_text_and_as_crate() {
    let [text, binary] = BLENDER.map(|bytes| try_load(bytes).unwrap());
    for scene in [&text, &binary] {
        assert_eq!(scene.skins.len(), 1);
        assert_eq!(scene.skins[0].joint_count(), 2);
        assert_eq!(scene.animations.len(), 1);
        assert!(scene.animations[0].duration() > 0.0);
        assert!(scene.meshes[0]
            .vertices
            .iter()
            .all(|v| v.skin_weights.is_some()));
    }
    let keys = |scene: &Scene| -> Vec<(Vec<f32>, Vec<f32>)> {
        scene.animations[0]
            .channels
            .iter()
            .map(|c| (c.times.clone(), c.values.clone()))
            .collect()
    };
    let (a, b) = (keys(&text), keys(&binary));
    assert_eq!(a.len(), b.len());
    for ((at, av), (bt, bv)) in a.iter().zip(&b) {
        assert_eq!(at, bt);
        assert!(av.iter().zip(bv).all(|(x, y)| (x - y).abs() < 1e-5));
    }
}

#[test]
fn damaged_crate_files_are_errors_not_panics() {
    let sound = BLENDER[1];
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut random = |below: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % below as u64) as usize
    };
    for _ in 0..3_000 {
        let mut bytes = sound.to_vec();
        for _ in 0..1 + random(8) {
            let at = random(bytes.len());
            bytes[at] = random(256) as u8;
        }
        // Loading or refusing are both fine.
        let _ = try_load(&bytes);
    }
    for length in (0..sound.len()).step_by(97) {
        let _ = try_load(&sound[..length]);
    }
}
