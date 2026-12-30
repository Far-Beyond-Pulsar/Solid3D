//! Morph targets: their deltas, names and weight animation.
//!
//! glTF animates every weight of a node in one channel, all targets for each
//! key. A [`AnimationTarget::MorphWeight`] channel animates one target, so a
//! channel is split when it is read and joined when it is written.

use glam::Vec3;
use solid_rs::scene::{
    Animation, AnimationChannel, AnimationTarget, Interpolation, Mesh, MorphTarget, NodeId, Scene,
};
use solid_rs::Result;

use crate::buffer;
use crate::document::{GltfMesh, GltfRoot};

/// Morph targets of a mesh: its primitives should agree, the most any has counts.
pub(crate) fn target_count(mesh: &GltfMesh) -> usize {
    let counts = mesh.primitives.iter().map(|p| p.targets.len());
    counts.max().unwrap_or(0)
}

/// `extras.targetNames` of the mesh, or of the first primitive that has them.
fn names(mesh: &GltfMesh) -> Vec<Option<String>> {
    let on_primitives = mesh.primitives.iter().map(|p| &p.extras);
    let names = std::iter::once(&mesh.extras)
        .chain(on_primitives)
        .flatten()
        .find_map(|extras| extras.get("targetNames")?.as_array());
    let name = |v: &serde_json::Value| {
        let name = v.as_str()?.trim();
        (!name.is_empty()).then(|| name.to_owned())
    };
    names.into_iter().flatten().map(name).collect()
}

/// The morph targets of `mesh`, their deltas laid out like its vertices (every
/// primitive's after the one before). A primitive that lacks a target, or a
/// channel another has, does not move.
pub(crate) fn read_targets(
    root: &GltfRoot,
    buffers: &[Vec<u8>],
    mesh: &GltfMesh,
) -> Result<Vec<MorphTarget>> {
    let names = names(mesh);
    let mut targets: Vec<MorphTarget> = (0..target_count(mesh))
        .map(|i| MorphTarget {
            name: names
                .get(i)
                .cloned()
                .flatten()
                .unwrap_or_else(|| format!("target_{i}")),
            ..Default::default()
        })
        .collect();
    if targets.is_empty() {
        return Ok(targets);
    }
    let mut first = 0;
    for prim in &mesh.primitives {
        let position = prim.attributes.get("POSITION");
        let count = position
            .and_then(|&at| root.accessors.get(at))
            .map_or(0, |accessor| accessor.count);
        for (target, attributes) in targets.iter_mut().zip(&prim.targets) {
            let channels = [
                ("POSITION", &mut target.position_deltas),
                ("NORMAL", &mut target.normal_deltas),
                ("TANGENT", &mut target.tangent_deltas),
            ];
            for (name, deltas) in channels {
                if let Some(&accessor) = attributes.get(name) {
                    let flat = buffer::read_f32(root, buffers, accessor)?;
                    deltas.resize(first, Vec3::ZERO);
                    let read = flat.chunks_exact(3).take(count);
                    deltas.extend(read.map(Vec3::from_slice));
                }
            }
        }
        first += count;
    }
    for target in &mut targets {
        for deltas in [
            &mut target.position_deltas,
            &mut target.normal_deltas,
            &mut target.tangent_deltas,
        ] {
            if !deltas.is_empty() {
                deltas.resize(first, Vec3::ZERO);
            }
        }
    }
    Ok(targets)
}

/// The values a key has for each target: one, or a cubic spline's three.
fn parts(interpolation: Interpolation) -> usize {
    if interpolation == Interpolation::CubicSpline {
        3
    } else {
        1
    }
}

/// One channel for each of a node's `targets`; `None` where `values` does not
/// hold what they need.
pub(crate) fn split_weights(
    node_id: NodeId,
    targets: usize,
    interpolation: Interpolation,
    times: Vec<f32>,
    values: Vec<f32>,
) -> Option<Vec<AnimationChannel>> {
    let parts = parts(interpolation);
    if values.len() != times.len() * targets * parts {
        return None;
    }
    let channel = |target_index| AnimationChannel {
        target: AnimationTarget::MorphWeight {
            node_id,
            target_index,
        },
        interpolation,
        times: times.clone(),
        // A key holds every target's in tangent, then every value, then
        // every out tangent.
        values: (0..times.len() * parts)
            .map(|row| values[row * targets + target_index])
            .collect(),
    };
    Some((0..targets).map(channel).collect())
}

/// The names of `mesh`'s morph targets as its `extras`.
pub(crate) fn target_names(mesh: &Mesh) -> Option<serde_json::Value> {
    let names: Vec<&str> = mesh.morph_targets.iter().map(|t| &*t.name).collect();
    (!names.is_empty()).then(|| serde_json::json!({ "targetNames": names }))
}

/// The value of a linear or stepped weight channel at `time`.
fn weight_at(channel: &AnimationChannel, time: f32) -> f32 {
    let (times, parts) = (&channel.times, parts(channel.interpolation));
    let value = |key: usize| {
        let at = key * parts + parts / 2;
        channel.values.get(at).copied().unwrap_or(0.0)
    };
    let after = times.partition_point(|t| *t <= time);
    if after == 0 {
        return value(0);
    }
    if after == times.len() || channel.interpolation == Interpolation::Step {
        return value(after - 1);
    }
    let (a, b) = (times[after - 1], times[after]);
    value(after - 1) + (value(after) - value(after - 1)) * (time - a) / (b - a)
}

/// The weight channels of `animation` as glTF has them: one for each node, its
/// values every target's for each key. Channels with other keys than each
/// other are given keys at every time any has one, with straight lines between.
pub(crate) fn merge_weights(scene: &Scene, animation: &Animation) -> Vec<AnimationChannel> {
    let mut nodes: Vec<(NodeId, Vec<(usize, &AnimationChannel)>)> = Vec::new();
    for channel in &animation.channels {
        if let AnimationTarget::MorphWeight {
            node_id,
            target_index,
        } = channel.target
        {
            match nodes.iter_mut().find(|(node, _)| *node == node_id) {
                Some((_, channels)) => channels.push((target_index, channel)),
                None => nodes.push((node_id, vec![(target_index, channel)])),
            }
        }
    }
    let merge = |(node_id, channels): (NodeId, Vec<(usize, &AnimationChannel)>)| {
        let mesh = scene.node(node_id).and_then(|node| node.mesh);
        let mesh = mesh.and_then(|mesh| scene.meshes.get(mesh))?;
        let targets = mesh.morph_targets.len();
        let of = |target| channels.iter().find(|(t, _)| *t == target).map(|(_, c)| *c);
        let rest = |target: usize| mesh.morph_weights.get(target).copied().unwrap_or(0.0);
        let first = channels.first()?.1;
        let alike = channels
            .iter()
            .all(|(_, c)| c.interpolation == first.interpolation && c.times == first.times);
        let (interpolation, times) = if alike {
            (first.interpolation, first.times.clone())
        } else {
            let mut times: Vec<f32> = channels.iter().flat_map(|(_, c)| c.times.clone()).collect();
            times.sort_by(f32::total_cmp);
            times.dedup();
            let step = channels
                .iter()
                .all(|(_, c)| c.interpolation == Interpolation::Step);
            let straight = if step {
                Interpolation::Step
            } else {
                Interpolation::Linear
            };
            (straight, times)
        };
        let parts = parts(interpolation);
        let mut values = Vec::with_capacity(times.len() * targets * parts);
        for (key, time) in times.iter().enumerate() {
            for part in 0..parts {
                values.extend((0..targets).map(|target| match of(target) {
                    Some(c) if alike => c.values.get(key * parts + part).copied().unwrap_or(0.0),
                    Some(c) => weight_at(c, *time),
                    // Tangents of a weight nothing animates are zero.
                    None if part != parts / 2 => 0.0,
                    None => rest(target),
                }));
            }
        }
        Some(AnimationChannel {
            target: AnimationTarget::MorphWeight {
                node_id,
                target_index: 0,
            },
            interpolation,
            times,
            values,
        })
    };
    nodes.into_iter().filter_map(merge).collect()
}
