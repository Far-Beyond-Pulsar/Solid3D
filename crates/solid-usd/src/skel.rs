//! UsdSkel: skeletons, skin weights and joint animations.
//!
//! A `Skeleton` prim gets a child node for each of its joints, posed by
//! `restTransforms`. A mesh bound to it (`skel:skeleton`, authored on the prim
//! or above it) has its points moved to skeleton space by
//! `geomBindTransform`, carries the weights on its vertices and its node gets a
//! [`Skin`]. The `SkelAnimation` named by `skel:animationSource` becomes an
//! [`Animation`] of the joint nodes. Blend shapes are not read.

use std::collections::{BTreeMap, HashMap};

use glam::{Mat4, Quat, Vec3};

use solid_rs::{
    geometry::SkinWeights,
    scene::{Animation, AnimationChannel, AnimationTarget, Interpolation, NodeId, Scene, Skin},
    SolidError,
};

use crate::compose::Composed;
use crate::document::UsdValue;

/// Joint indices are 16 bits wide.
const MAX_JOINTS: usize = u16::MAX as usize;
const MAX_JOINT_DEPTH: usize = 256;
/// Most key values over all animation channels of a stage.
const MAX_KEY_VALUES: u64 = 64_000_000;

fn err(msg: impl Into<String>) -> SolidError {
    SolidError::parse(msg)
}

/// A prim: the layer stack that names it and its path there.
pub(crate) type PrimId = (usize, String);

/// USD writes row vectors by rows, which is column-major for column vectors.
pub(crate) fn matrix(m: &[[f64; 4]; 4]) -> Mat4 {
    let mut a = [0.0f32; 16];
    for (out, v) in a.iter_mut().zip(m.iter().flatten()) {
        *out = *v as f32;
    }
    Mat4::from_cols_array(&a)
}

fn tokens<'a>(prim: &'a Composed, name: &str) -> Option<&'a [String]> {
    match prim.value(name)? {
        UsdValue::TokenArray(v) | UsdValue::StringArray(v) => Some(v),
        _ => None,
    }
}

/// The joints of one `Skeleton` prim.
pub(crate) struct Joints {
    /// The joint paths, `Hips/Spine`.
    pub paths: Vec<String>,
    pub names: Vec<String>,
    /// The nearest listed ancestor of each joint.
    pub parents: Vec<Option<usize>>,
    /// Local rest transforms.
    pub rest: Vec<Mat4>,
    /// Bind transforms, in skeleton space.
    pub bind: Vec<Mat4>,
    /// How far each joint is below a root.
    pub depth: Vec<usize>,
}

impl Joints {
    pub fn read(path: &str, prim: &Composed) -> Result<Option<Self>, SolidError> {
        let Some(joints) = tokens(prim, "joints").filter(|j| !j.is_empty()) else {
            return Ok(None);
        };
        let count = joints.len();
        if count > MAX_JOINTS {
            return Err(err(format!("{path}: more than {MAX_JOINTS} joints")));
        }
        let matrices = |name: &str| match prim.value(name) {
            None => Ok(None),
            Some(UsdValue::Matrix4dArray(m)) if m.len() == count => {
                let m: Vec<Mat4> = m.iter().map(matrix).collect();
                if m.iter().all(|m| m.is_finite()) {
                    Ok(Some(m))
                } else {
                    Err(err(format!("{path}: {name} is not finite")))
                }
            }
            Some(_) => Err(err(format!("{path}: {name} is not one matrix per joint"))),
        };
        let bind =
            matrices("bindTransforms")?.ok_or_else(|| err(format!("{path}: no bindTransforms")))?;

        let mut at = HashMap::with_capacity(count);
        for (i, joint) in joints.iter().enumerate() {
            if at.insert(joint.as_str(), i).is_some() {
                return Err(err(format!("{path}: joint {joint} is listed twice")));
            }
        }
        let mut parents = Vec::with_capacity(count);
        for joint in joints {
            let mut above = joint.as_str();
            let mut parent = None;
            while let (None, Some((head, _))) = (parent, above.rsplit_once('/')) {
                parent = at.get(head).copied();
                above = head;
            }
            parents.push(parent);
        }
        // A parent's path is shorter than its child's, so there is no cycle.
        let mut depth = vec![0usize; count];
        let mut order: Vec<usize> = (0..count).collect();
        order.sort_by_key(|&i| joints[i].len());
        for &i in &order {
            if let Some(p) = parents[i] {
                depth[i] = depth[p] + 1;
                if depth[i] >= MAX_JOINT_DEPTH {
                    return Err(err(format!("{path}: the joints nest too deeply")));
                }
            }
        }

        let rest = match matrices("restTransforms")? {
            Some(rest) => rest,
            None => (0..count)
                .map(|i| match parents[i] {
                    Some(p) if bind[p].determinant() != 0.0 => bind[p].inverse() * bind[i],
                    _ => bind[i],
                })
                .collect(),
        };
        let names = joints
            .iter()
            .map(|j| j.rsplit('/').next().unwrap_or(j).to_string())
            .collect();
        Ok(Some(Self {
            paths: joints.to_vec(),
            names,
            parents,
            rest,
            bind,
            depth,
        }))
    }
}

/// The weights of a mesh's points.
pub(crate) struct Influences {
    /// Mesh space to skeleton space at bind time.
    pub geom_bind: Mat4,
    points: Vec<SkinWeights>,
}

impl Influences {
    /// `None` when the mesh has no weights.
    pub fn read(
        path: &str,
        prim: &Composed,
        skeleton: &Joints,
        point_count: usize,
    ) -> Result<Option<Self>, SolidError> {
        let (Some(UsdValue::IntArray(indices)), Some(UsdValue::FloatArray(weights))) = (
            prim.value("primvars:skel:jointIndices"),
            prim.value("primvars:skel:jointWeights"),
        ) else {
            return Ok(None);
        };
        let size = match prim.value("primvars:skel:jointIndices:elementSize") {
            Some(UsdValue::Int(n)) => usize::try_from(*n).ok().filter(|&n| n > 0),
            _ => Some(1),
        }
        .ok_or_else(|| err(format!("{path}: elementSize of the joint indices")))?;
        let constant = indices.len() == size
            && (point_count != 1
                || matches!(
                    prim.value("primvars:skel:jointIndices:interpolation"),
                    Some(UsdValue::Token(t)) if t == "constant"
                ));
        let wanted = if constant {
            Some(size)
        } else {
            size.checked_mul(point_count)
        };
        if wanted != Some(indices.len()) || weights.len() != indices.len() {
            return Err(err(format!(
                "{path}: the joint indices and weights do not match the points"
            )));
        }

        // The mesh's own joint order, if it names one.
        let order: Option<Vec<usize>> = match tokens(prim, "skel:joints") {
            None => None,
            Some(names) => {
                let at: HashMap<&str, usize> = skeleton
                    .paths
                    .iter()
                    .enumerate()
                    .map(|(i, p)| (p.as_str(), i))
                    .collect();
                let mapped = names.iter().map(|n| {
                    at.get(n.as_str())
                        .copied()
                        .ok_or_else(|| err(format!("{path}: skel:joints names unknown joint {n}")))
                });
                Some(mapped.collect::<Result<_, _>>()?)
            }
        };

        let weigh = |start: usize| -> Result<SkinWeights, SolidError> {
            let mut of: Vec<(u16, f32)> = Vec::with_capacity(size);
            for i in start..start + size {
                let weight = weights[i] as f32;
                if !(weight.is_finite() && weight > 0.0) {
                    continue;
                }
                let joint = usize::try_from(indices[i])
                    .ok()
                    .and_then(|j| match &order {
                        Some(order) => order.get(j).copied(),
                        None => (j < skeleton.paths.len()).then_some(j),
                    })
                    .ok_or_else(|| err(format!("{path}: joint index {}", indices[i])))?;
                of.push((joint as u16, weight));
            }
            // The four strongest.
            of.sort_by(|a, b| b.1.total_cmp(&a.1));
            of.truncate(4);
            let total: f32 = of.iter().map(|(_, w)| w).sum();
            let mut out = SkinWeights {
                joints: [0; 4],
                weights: [0.0; 4],
            };
            for (k, (joint, weight)) in of.into_iter().enumerate() {
                out.joints[k] = joint;
                out.weights[k] = weight / total;
            }
            if total <= 0.0 {
                out.weights[0] = 1.0;
            }
            Ok(out)
        };
        let points = if constant {
            vec![weigh(0)?; point_count]
        } else {
            (0..point_count)
                .map(|p| weigh(p * size))
                .collect::<Result<_, _>>()?
        };
        let geom_bind = match prim.value("primvars:skel:geomBindTransform") {
            Some(UsdValue::Matrix4d(m)) => matrix(m),
            _ => Mat4::IDENTITY,
        };
        if !geom_bind.is_finite() {
            return Err(err(format!("{path}: geomBindTransform is not finite")));
        }
        Ok(Some(Self { geom_bind, points }))
    }

    pub fn of(&self, point: usize) -> SkinWeights {
        self.points[point].clone()
    }
}

/// One `SkelAnimation`, in seconds.
pub(crate) struct Clip {
    pub name: String,
    joints: Vec<String>,
    translations: Keys,
    rotations: Keys,
    scales: Keys,
}

/// Times, and per time one value for each of the clip's joints.
struct Keys<const N: usize = 4> {
    times: Vec<f32>,
    values: Vec<Vec<[f32; N]>>,
}

impl Clip {
    pub fn read(
        path: &str,
        prim: &Composed,
        time_codes_per_second: f64,
    ) -> Result<Option<Self>, SolidError> {
        let Some(joints) = tokens(prim, "joints") else {
            return Ok(None);
        };
        let start = ["translations", "rotations", "scales"]
            .iter()
            .filter_map(|n| prim.samples(n).first().map(|(t, _)| *t))
            .min_by(f64::total_cmp)
            .unwrap_or(0.0);
        let keys = |name: &str| -> Result<Keys, SolidError> {
            let wrong = || err(format!("{path}: {name} is not one value per joint"));
            let convert = |value: &UsdValue| -> Result<Vec<[f32; 4]>, SolidError> {
                let out: Vec<[f32; 4]> = match value {
                    UsdValue::Vec3fArray(v) => v
                        .iter()
                        .map(|v| [v[0] as f32, v[1] as f32, v[2] as f32, 0.0])
                        .collect(),
                    UsdValue::Vec4fArray(v) => v.iter().map(|v| v.map(|c| c as f32)).collect(),
                    _ => return Err(wrong()),
                };
                if out.len() != joints.len() {
                    return Err(wrong());
                }
                if !out.iter().flatten().all(|c| c.is_finite()) {
                    return Err(err(format!("{path}: {name} is not finite")));
                }
                Ok(out)
            };
            let samples = prim.samples(name);
            let mut keys = Keys {
                times: Vec::with_capacity(samples.len()),
                values: Vec::with_capacity(samples.len()),
            };
            for (time, value) in samples {
                let seconds = ((time - start) / time_codes_per_second) as f32;
                if !seconds.is_finite() {
                    return Err(err(format!("{path}: a time of {name} is not finite")));
                }
                // Two samples at one time: the later one counts.
                if keys.times.last() == Some(&seconds) {
                    keys.times.pop();
                    keys.values.pop();
                }
                keys.times.push(seconds);
                keys.values.push(convert(value)?);
            }
            // A default alone is a pose held.
            if samples.is_empty() {
                if let Some(value) = prim.value(name) {
                    keys.times.push(0.0);
                    keys.values.push(convert(value)?);
                }
            }
            Ok(keys)
        };
        Ok(Some(Self {
            name: path.rsplit('/').next().unwrap_or_default().to_string(),
            translations: keys("translations")?,
            rotations: keys("rotations")?,
            scales: keys("scales")?,
            joints: joints.to_vec(),
        }))
    }
}

/// A `Skeleton` node of the built scene.
pub(crate) struct Placed {
    pub id: PrimId,
    pub node: NodeId,
    /// The nodes from the root down to this one.
    pub chain: Vec<NodeId>,
    pub world: Mat4,
    pub joints: std::rc::Rc<Joints>,
    pub clip: Option<std::rc::Rc<Clip>>,
    /// The node of each joint.
    pub joint_nodes: Vec<Option<NodeId>>,
}

/// A mesh node that a skeleton deforms.
pub(crate) struct Bound {
    pub skeleton: PrimId,
    pub node: NodeId,
    pub chain: Vec<NodeId>,
    pub parent_world: Mat4,
}

/// What the scene's skins and animations are made from.
#[derive(Default)]
pub(crate) struct Rigged {
    pub skeletons: Vec<Placed>,
    pub meshes: Vec<Bound>,
}

impl Rigged {
    /// Gives each bound mesh node its skin, and the joints their animations.
    pub fn apply(self, scene: &mut Scene) -> Result<(), SolidError> {
        let mut by_id: HashMap<&PrimId, Vec<usize>> = HashMap::new();
        for (i, s) in self.skeletons.iter().enumerate() {
            by_id.entry(&s.id).or_default().push(i);
        }
        let mut skins: BTreeMap<usize, usize> = BTreeMap::new();
        for mesh in &self.meshes {
            // Of an instanced skeleton, the copy nearest the mesh.
            let shared = |i: &&usize| {
                let chain = &self.skeletons[**i].chain;
                chain
                    .iter()
                    .zip(&mesh.chain)
                    .take_while(|(a, b)| a == b)
                    .count()
            };
            let Some(&at) = by_id
                .get(&mesh.skeleton)
                .and_then(|all| all.iter().max_by_key(shared))
            else {
                continue;
            };
            let skeleton = &self.skeletons[at];
            let skin = match skins.get(&at) {
                Some(&skin) => skin,
                None => {
                    let joints: Option<Vec<NodeId>> =
                        skeleton.joint_nodes.iter().copied().collect();
                    let joints = joints.ok_or_else(|| err("a joint has no node"))?;
                    let mut skin = Skin::new(skeleton.id.1.rsplit('/').next().unwrap_or_default());
                    skin.skeleton_root = Some(skeleton.node);
                    skin.joints = joints;
                    skin.inverse_bind_matrices = skeleton
                        .joints
                        .bind
                        .iter()
                        .map(|m| {
                            let inverse = m.inverse();
                            if inverse.is_finite() {
                                inverse
                            } else {
                                Mat4::IDENTITY
                            }
                        })
                        .collect();
                    scene.skins.push(skin);
                    skins.insert(at, scene.skins.len() - 1);
                    scene.skins.len() - 1
                }
            };
            // The points are in skeleton space now: the node stands where the
            // skeleton does.
            let local = mesh.parent_world.inverse() * skeleton.world;
            if let Some(node) = scene.node_mut(mesh.node) {
                node.skin = Some(skin);
                if local.is_finite() {
                    node.transform = crate::import::decompose(local);
                }
            }
        }

        // Characters that play a clip of one name share one animation.
        let mut clips: Vec<Animation> = Vec::new();
        let mut budget = MAX_KEY_VALUES;
        for &at in skins.keys() {
            let skeleton = &self.skeletons[at];
            let Some(clip) = &skeleton.clip else {
                continue;
            };
            let index = match clips.iter().position(|a| a.name == clip.name) {
                Some(index) => index,
                None => {
                    clips.push(Animation::new(clip.name.as_str()));
                    clips.len() - 1
                }
            };
            let animation = &mut clips[index];
            let joint_at: HashMap<&str, usize> = skeleton
                .joints
                .paths
                .iter()
                .enumerate()
                .map(|(i, p)| (p.as_str(), i))
                .collect();
            for (column, joint) in clip.joints.iter().enumerate() {
                let Some(node) = joint_at
                    .get(joint.as_str())
                    .and_then(|&j| skeleton.joint_nodes[j])
                else {
                    continue;
                };
                for (keys, target, width) in [
                    (&clip.translations, AnimationTarget::Translation(node), 3),
                    (&clip.rotations, AnimationTarget::Rotation(node), 4),
                    (&clip.scales, AnimationTarget::Scale(node), 3),
                ] {
                    if keys.times.is_empty() {
                        continue;
                    }
                    budget = budget
                        .checked_sub((keys.times.len() * (width + 1)) as u64)
                        .ok_or_else(|| err("the animations expand past the key limit"))?;
                    let mut values = Vec::with_capacity(keys.times.len() * width);
                    for sample in &keys.values {
                        let v = sample[column];
                        if width == 4 {
                            let q = Quat::from_array(v);
                            let q = if q.length() > 1e-6 {
                                q.normalize()
                            } else {
                                Quat::IDENTITY
                            };
                            values.extend(q.to_array());
                        } else {
                            values.extend(Vec3::new(v[0], v[1], v[2]).to_array());
                        }
                    }
                    animation.channels.push(AnimationChannel {
                        target,
                        interpolation: Interpolation::Linear,
                        times: keys.times.clone(),
                        values,
                    });
                }
            }
        }
        scene
            .animations
            .extend(clips.into_iter().filter(|a| !a.channels.is_empty()));
        Ok(())
    }
}
