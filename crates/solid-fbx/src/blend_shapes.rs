//! Blend shapes: a geometry's `BlendShape` deformers, their channels and the
//! `Shape` geometries those move it to, as morph targets.
//!
//! A channel is one morph target. A channel with in-between shapes keeps only
//! its last one, the shape at full weight.

use std::collections::HashMap;

use glam::Vec3;
use solid_rs::scene::MorphTarget;

use crate::document::{FbxNode, FbxProperty};

/// A `Shape` geometry: how far it moves some of its base's control points.
struct Shape {
    indexes: Vec<i32>,
    positions: Vec<Vec3>,
    /// Empty where the file has none: some exporters write zeros instead.
    normals: Vec<Vec3>,
}

struct Channel {
    name: String,
    /// In percent, as the file has it.
    weight: f32,
    /// What percentage each of its shapes is complete at.
    full_weights: Vec<f64>,
}

/// The blend shape objects of a file, by their ids.
#[derive(Default)]
pub(crate) struct BlendShapes {
    deformers: HashMap<i64, String>,
    channels: HashMap<i64, Channel>,
    shapes: HashMap<i64, Shape>,
}

/// One channel of a geometry.
struct GeometryChannel<'s> {
    id: i64,
    name: String,
    /// The channel's weight when its shape is complete.
    full: f32,
    weight: f32,
    shape: &'s Shape,
}

/// The morph targets of one geometry.
#[derive(Default)]
pub(crate) struct GeometryTargets {
    pub targets: Vec<MorphTarget>,
    pub weights: Vec<f32>,
    /// Of each target, the channel it is from and that channel's full weight.
    pub channels: Vec<(i64, f32)>,
}

fn f64_array(node: &FbxNode, child: &str) -> Vec<f64> {
    let values = node.child(child).map(FbxNode::as_f64_vec);
    values.unwrap_or_default()
}

fn vectors(node: &FbxNode, child: &str) -> Vec<Vec3> {
    let flat = f64_array(node, child);
    flat.chunks_exact(3)
        .map(|v| Vec3::new(v[0] as f32, v[1] as f32, v[2] as f32))
        .collect()
}

/// An object's name without the class ASCII files put before it.
fn plain_name(node: &FbxNode) -> String {
    let name = node.object_name().unwrap_or("");
    let name = name.split('\0').next().unwrap_or("");
    name.rsplit("::").next().unwrap_or(name).to_owned()
}

impl BlendShapes {
    pub(crate) fn read_shape(&mut self, node: &FbxNode) {
        let mut normals = vectors(node, "Normals");
        if normals.iter().all(|n| *n == Vec3::ZERO) {
            normals.clear();
        }
        let indexes = node.child("Indexes").and_then(FbxNode::as_i32_slice);
        let shape = Shape {
            indexes: indexes.unwrap_or_default().to_vec(),
            positions: vectors(node, "Vertices"),
            normals,
        };
        self.shapes.insert(node.id().unwrap_or(0), shape);
    }

    pub(crate) fn read_deformer(&mut self, node: &FbxNode) {
        self.deformers
            .insert(node.id().unwrap_or(0), plain_name(node));
    }

    pub(crate) fn read_channel(&mut self, node: &FbxNode) {
        let property = || {
            let mut all = node.child("Properties70")?.children_named("P");
            let named = |p: &&FbxNode| {
                p.properties.first().and_then(FbxProperty::as_str) == Some("DeformPercent")
            };
            all.find(named)?.properties.get(4)?.as_f64()
        };
        let weight = node.child("DeformPercent").and_then(FbxNode::as_f64);
        let channel = Channel {
            name: plain_name(node),
            weight: weight.or_else(property).unwrap_or(0.0) as f32,
            full_weights: f64_array(node, "FullWeights"),
        };
        self.channels.insert(node.id().unwrap_or(0), channel);
    }

    pub(crate) fn is_channel(&self, id: i64) -> bool {
        self.channels.contains_key(&id)
    }

    /// The channels of geometry `id`, in the file's order.
    fn of_geometry(&self, id: i64, connections: &[(i64, i64)]) -> Vec<GeometryChannel<'_>> {
        let sources = |target: i64| {
            let to = connections.iter().filter(move |(_, dst)| *dst == target);
            to.map(|(src, _)| *src)
        };
        let deformers =
            sources(id).filter_map(|deformer| Some((deformer, self.deformers.get(&deformer)?)));
        let channel = |deformer_name: &str, id: i64| {
            let channel = self.channels.get(&id)?;
            let shapes = sources(id).filter_map(|shape| self.shapes.get(&shape));
            let full = |at: usize| channel.full_weights.get(at).copied().unwrap_or(100.0) as f32;
            let last = shapes
                .enumerate()
                .map(|(at, shape)| (full(at), shape))
                .max_by(|a, b| a.0.total_cmp(&b.0));
            let (full, shape) = last.filter(|(full, _)| *full > 0.0)?;
            // Maya puts the deformer's name before the channel's.
            let own = channel.name.strip_prefix(deformer_name);
            let own = own.and_then(|name| name.strip_prefix(['.', '_']));
            let name = own.filter(|name| !name.is_empty()).unwrap_or(&channel.name);
            Some(GeometryChannel {
                id,
                name: name.to_owned(),
                full,
                weight: channel.weight / full,
                shape,
            })
        };
        deformers
            .flat_map(|(deformer, name)| sources(deformer).filter_map(|id| channel(name, id)))
            .collect()
    }

    /// The morph targets of geometry `id`, whose vertices are the control
    /// points `vertex_points` of its `points`.
    pub(crate) fn targets(
        &self,
        id: i64,
        points: usize,
        vertex_points: &[usize],
        connections: &[(i64, i64)],
    ) -> GeometryTargets {
        let mut read = GeometryTargets::default();
        if self.channels.is_empty() {
            return read;
        }
        for channel in self.of_geometry(id, connections) {
            let shape = channel.shape;
            let spread = |deltas: &[Vec3]| -> Vec<Vec3> {
                if deltas.is_empty() {
                    return Vec::new();
                }
                let mut of_point = vec![Vec3::ZERO; points];
                for (&point, delta) in shape.indexes.iter().zip(deltas) {
                    let point = usize::try_from(point).ok();
                    if let Some(at) = point.and_then(|point| of_point.get_mut(point)) {
                        *at = *delta;
                    }
                }
                let of_vertex = |&point: &usize| of_point.get(point).copied().unwrap_or_default();
                vertex_points.iter().map(of_vertex).collect()
            };
            read.targets.push(MorphTarget {
                name: channel.name,
                position_deltas: spread(&shape.positions),
                normal_deltas: spread(&shape.normals),
                tangent_deltas: Vec::new(),
            });
            read.weights.push(channel.weight);
            read.channels.push((channel.id, channel.full));
        }
        read
    }
}
