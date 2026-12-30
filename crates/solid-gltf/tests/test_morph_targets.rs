//! Morph targets: names, deltas laid out like the vertices, and weight
//! animation as one channel for each target.

use base64::Engine;
use glam::Vec3;
use serde_json::{json, Value};
use solid_gltf::{GltfLoader, GltfSaver};
use solid_rs::prelude::*;
use std::io::Cursor;

/// Buffer views and float accessors over one buffer.
#[derive(Default)]
struct Data {
    bytes: Vec<u8>,
    views: Vec<Value>,
    accessors: Vec<Value>,
}

impl Data {
    fn view(&mut self, bytes: &[u8]) -> usize {
        self.views.push(
            json!({ "buffer": 0, "byteOffset": self.bytes.len(), "byteLength": bytes.len() }),
        );
        self.bytes.extend_from_slice(bytes);
        self.views.len() - 1
    }

    fn floats(&mut self, kind: &str, width: usize, values: &[f32]) -> usize {
        let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        let view = self.view(&bytes);
        self.accessors.push(json!({
            "bufferView": view, "componentType": 5126, "type": kind, "count": values.len() / width,
        }));
        self.accessors.len() - 1
    }

    /// Three vectors, of which only `index` is not zero: a sparse accessor
    /// without a buffer view, as exporters write morph targets.
    fn sparse(&mut self, index: u16, value: [f32; 3]) -> usize {
        let mut indices = index.to_le_bytes().to_vec();
        indices.extend([0, 0]);
        let indices = self.view(&indices);
        let values: Vec<u8> = value.iter().flat_map(|v| v.to_le_bytes()).collect();
        let values = self.view(&values);
        self.accessors.push(json!({
            "componentType": 5126, "type": "VEC3", "count": 3,
            "sparse": {
                "count": 1,
                "indices": { "bufferView": indices, "componentType": 5123 },
                "values": { "bufferView": values },
            },
        }));
        self.accessors.len() - 1
    }
}

/// Two triangles as two primitives. The first has both targets, the second
/// only the second one. `weights` are the values of a `weights` sampler with
/// keys at 0 and 1.
fn face(interpolation: &str, weights: &[f32]) -> Vec<u8> {
    let mut data = Data::default();
    let corners = [0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    let first = data.floats("VEC3", 3, &corners);
    let second = data.floats("VEC3", 3, &corners);
    let smile = data.sparse(1, [0.0, 0.5, 0.0]);
    let blink = data.sparse(2, [0.0, -0.25, 0.0]);
    let normals = data.sparse(2, [0.0, 0.0, 1.0]);
    let still = data.sparse(0, [0.0; 3]);
    let blink_second = data.sparse(0, [0.0, 0.0, 2.0]);
    let times = data.floats("SCALAR", 1, &[0.0, 1.0]);
    let weights = data.floats("SCALAR", 1, weights);
    let buffer = base64::engine::general_purpose::STANDARD.encode(&data.bytes);
    let file = json!({
        "asset": { "version": "2.0" },
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "name": "Face", "mesh": 0, "weights": [0.25, 0.75] }],
        "meshes": [{
            "name": "Face",
            "weights": [0.0, 0.0],
            "extras": { "targetNames": ["smile", "blink"] },
            "primitives": [
                {
                    "attributes": { "POSITION": first },
                    "targets": [{ "POSITION": smile }, { "POSITION": blink, "NORMAL": normals }],
                },
                {
                    "attributes": { "POSITION": second },
                    "targets": [{ "POSITION": still }, { "POSITION": blink_second }],
                },
            ],
        }],
        "animations": [{
            "name": "Talk",
            "samplers": [{ "input": times, "output": weights, "interpolation": interpolation }],
            "channels": [{ "sampler": 0, "target": { "node": 0, "path": "weights" } }],
        }],
        "accessors": data.accessors,
        "bufferViews": data.views,
        "buffers": [{
            "byteLength": data.bytes.len(),
            "uri": format!("data:application/octet-stream;base64,{buffer}"),
        }],
    });
    serde_json::to_vec(&file).unwrap()
}

fn load(bytes: &[u8]) -> solid_rs::Result<Scene> {
    GltfLoader.load(&mut Cursor::new(bytes), &LoadOptions::default())
}

fn save_and_load(scene: &Scene) -> Scene {
    let mut bytes = Vec::new();
    GltfSaver
        .save(scene, &mut bytes, &SaveOptions::default())
        .unwrap();
    load(&bytes).unwrap()
}

fn weight_channels(scene: &Scene) -> Vec<(usize, Interpolation, Vec<f32>, Vec<f32>)> {
    let channels = scene.animations[0].channels.iter();
    channels
        .map(|c| match c.target {
            AnimationTarget::MorphWeight { target_index, .. } => (
                target_index,
                c.interpolation,
                c.times.clone(),
                c.values.clone(),
            ),
            ref other => panic!("{other:?}"),
        })
        .collect()
}

#[test]
fn targets_have_their_names_and_line_up_with_the_vertices() {
    let scene = load(&face("LINEAR", &[0.0, 1.0, 0.5, 0.0])).unwrap();
    let mesh = &scene.meshes[0];
    let names: Vec<&str> = mesh.morph_targets.iter().map(|t| &*t.name).collect();
    assert_eq!(names, ["smile", "blink"]);
    assert_eq!(
        mesh.morph_weights,
        [0.25, 0.75],
        "the node's, not the mesh's"
    );

    let (smile, blink) = (&mesh.morph_targets[0], &mesh.morph_targets[1]);
    let mut expected = vec![Vec3::ZERO; 6];
    expected[1] = Vec3::Y * 0.5;
    assert_eq!(smile.position_deltas, expected);
    assert!(smile.normal_deltas.is_empty());
    let mut expected = vec![Vec3::ZERO; 6];
    expected[2] = Vec3::Y * -0.25;
    expected[3] = Vec3::Z * 2.0;
    assert_eq!(blink.position_deltas, expected);
    let mut expected = vec![Vec3::ZERO; 6];
    expected[2] = Vec3::Z;
    assert_eq!(
        blink.normal_deltas, expected,
        "the second primitive's are zeros"
    );
}

#[test]
fn every_target_has_its_own_weight_channel() {
    let scene = load(&face("LINEAR", &[0.0, 1.0, 0.5, 0.0])).unwrap();
    let expected = vec![
        (0, Interpolation::Linear, vec![0.0, 1.0], vec![0.0, 0.5]),
        (1, Interpolation::Linear, vec![0.0, 1.0], vec![1.0, 0.0]),
    ];
    assert_eq!(weight_channels(&scene), expected);
    let saved = save_and_load(&scene);
    assert_eq!(weight_channels(&saved), expected);
    let names: Vec<&str> = saved.meshes[0]
        .morph_targets
        .iter()
        .map(|t| &*t.name)
        .collect();
    assert_eq!(names, ["smile", "blink"]);
}

#[test]
fn cubic_weights_keep_their_tangents() {
    // For each key: in tangents, values, out tangents, each for both targets.
    let keys: Vec<f32> = (0..12).map(|i| i as f32).collect();
    let scene = load(&face("CUBICSPLINE", &keys)).unwrap();
    let cubic = Interpolation::CubicSpline;
    let expected = vec![
        (
            0,
            cubic,
            vec![0.0, 1.0],
            vec![0.0, 2.0, 4.0, 6.0, 8.0, 10.0],
        ),
        (
            1,
            cubic,
            vec![0.0, 1.0],
            vec![1.0, 3.0, 5.0, 7.0, 9.0, 11.0],
        ),
    ];
    assert_eq!(weight_channels(&scene), expected);
    assert_eq!(weight_channels(&save_and_load(&scene)), expected);
}

#[test]
fn channels_with_other_keys_are_joined() {
    let mut scene = load(&face("LINEAR", &[0.0, 1.0, 0.5, 0.0])).unwrap();
    let blink = &mut scene.animations[0].channels[1];
    blink.times = vec![0.0, 0.5];
    blink.values = vec![1.0, 0.0];
    let linear = Interpolation::Linear;
    let times = vec![0.0, 0.5, 1.0];
    assert_eq!(
        weight_channels(&save_and_load(&scene)),
        [
            (0, linear, times.clone(), vec![0.0, 0.25, 0.5]),
            (1, linear, times, vec![1.0, 0.0, 0.0]),
        ]
    );
}

#[test]
fn a_weight_nothing_animates_keeps_the_meshs() {
    let mut scene = load(&face("LINEAR", &[0.0, 1.0, 0.5, 0.0])).unwrap();
    scene.animations[0].channels.remove(1);
    let saved = weight_channels(&save_and_load(&scene));
    assert_eq!(saved[1].3, [0.75, 0.75]);
}

#[test]
fn a_wrong_number_of_weights_is_an_error() {
    let error = load(&face("LINEAR", &[0.0, 1.0, 0.5])).unwrap_err();
    assert!(error.to_string().contains("morph weights"), "{error}");
}
