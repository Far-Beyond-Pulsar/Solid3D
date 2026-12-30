//! Blend shapes load as morph targets, and `DeformPercent` curves as the
//! animation of their weights.

use glam::Vec3;
use solid_fbx::FbxLoader;
use solid_rs::prelude::*;
use std::io::Cursor;

/// A quad with two channels: "smile" (with an in-between shape) of a Maya
/// deformer, and "blink", whose shape has all its normals zero.
const FACE: &str = r#"; FBX 7.4.0 project file
FBXHeaderExtension:  {
	FBXHeaderVersion: 1003
	FBXVersion: 7400
}
Objects:  {
	Geometry: 100, "Geometry::Face", "Mesh" {
		Vertices: *12 {
			a: 0,0,0,1,0,0,1,1,0,0,1,0
		}
		PolygonVertexIndex: *4 {
			a: 0,1,2,-4
		}
	}
	Geometry: 101, "Geometry::half", "Shape" {
		Indexes: *1 {
			a: 1
		}
		Vertices: *3 {
			a: 0,9,0
		}
	}
	Geometry: 102, "Geometry::smile", "Shape" {
		Indexes: *2 {
			a: 1,2
		}
		Vertices: *6 {
			a: 0,0.5,0,0,0.25,0
		}
		Normals: *6 {
			a: 0,0,1,0,0,0
		}
	}
	Geometry: 103, "Geometry::blink", "Shape" {
		Indexes: *1 {
			a: 3
		}
		Vertices: *3 {
			a: 0,-1,0
		}
		Normals: *3 {
			a: 0,0,0
		}
	}
	Model: 200, "Model::Face", "Mesh" {
	}
	Deformer: 300, "Deformer::blendShape1", "BlendShape" {
	}
	Deformer: 301, "SubDeformer::blendShape1.smile", "BlendShapeChannel" {
		DeformPercent: 50
		FullWeights: *2 {
			a: 50,100
		}
	}
	Deformer: 302, "SubDeformer::blink", "BlendShapeChannel" {
		DeformPercent: 0
		FullWeights: *1 {
			a: 100
		}
	}
	AnimationStack: 400, "AnimStack::Talk", "" {
	}
	AnimationLayer: 401, "AnimLayer::Base", "" {
	}
	AnimationCurveNode: 402, "AnimCurveNode::DeformPercent", "" {
	}
	AnimationCurve: 403, "AnimCurve::", "" {
		KeyTime: *2 {
			a: 0,46186158000
		}
		KeyValueFloat: *2 {
			a: 0,100
		}
	}
}
Connections:  {
	C: "OO",200,0
	C: "OO",100,200
	C: "OO",300,100
	C: "OO",301,300
	C: "OO",302,300
	C: "OO",101,301
	C: "OO",102,301
	C: "OO",103,302
	C: "OO",401,400
	C: "OO",402,401
	C: "OP",402,302,"DeformPercent"
	C: "OP",403,402,"d|DeformPercent"
}
"#;

#[test]
fn blend_shapes_are_morph_targets() {
    let scene = FbxLoader
        .load(&mut Cursor::new(FACE.as_bytes()), &LoadOptions::default())
        .unwrap();
    assert_eq!(scene.meshes.len(), 1, "shapes are not meshes");
    let mesh = &scene.meshes[0];
    let names: Vec<&str> = mesh.morph_targets.iter().map(|t| &*t.name).collect();
    assert_eq!(names, ["smile", "blink"]);
    assert_eq!(mesh.morph_weights, [0.5, 0.0]);

    let (smile, blink) = (&mesh.morph_targets[0], &mesh.morph_targets[1]);
    let expected = [Vec3::ZERO, Vec3::Y * 0.5, Vec3::Y * 0.25, Vec3::ZERO];
    assert_eq!(smile.position_deltas, expected);
    assert_eq!(smile.normal_deltas[1], Vec3::Z);
    assert_eq!(blink.position_deltas[3], Vec3::NEG_Y);
    assert!(blink.normal_deltas.is_empty(), "zeros say nothing");

    let channels = &scene.animations[0].channels;
    assert_eq!(channels.len(), 1);
    let node_id = scene.nodes.iter().find(|n| n.mesh.is_some()).unwrap().id;
    assert_eq!(
        channels[0].target,
        AnimationTarget::MorphWeight {
            node_id,
            target_index: 1
        }
    );
    assert_eq!(channels[0].times, [0.0, 1.0]);
    assert_eq!(channels[0].values, [0.0, 1.0]);
}
