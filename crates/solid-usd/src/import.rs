//! Composed stage → [`Scene`].
//!
//! A mesh is converted once however often it is referenced or instanced; every
//! use is a node with its own transform pointing at the shared mesh. A
//! `PointInstancer` becomes one child node per instance, holding its
//! prototype's subtree.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use glam::{Mat4, Quat, Vec2, Vec3, Vec4};

use solid_rs::{
    builder::SceneBuilder,
    geometry::{Primitive, Transform, Vertex},
    scene::{
        AlphaMode, Camera, DirectionalLight, Hidden, Image, ImageSource, Light, LightBase,
        Material, Mesh, NodeId, OrthographicCamera, PerspectiveCamera, PointLight, Projection,
        Scene, SpotLight, Texture, TextureRef,
    },
    value::Value,
    SolidError,
};

use crate::compose::{join, Composed, Site, Stage};
use crate::document::{Specifier, UsdValue};
use crate::skel::{self, Clip, Influences, Joints, PrimId, Rigged};

/// Most nodes a stage may expand to. Instances are nodes; meshes are shared.
const MAX_NODES: usize = 2_000_000;
/// Most triangles held once over all meshes.
const MAX_TRIANGLES: u64 = 64_000_000;
const MAX_TREE_DEPTH: usize = 256;

fn err(msg: impl Into<String>) -> SolidError {
    SolidError::parse(msg)
}

/// The opinions a shared object is built from: equal keys build equal objects.
type Key = Vec<(usize, u32)>;

/// A node to be, shared by every instance of a prototype.
struct Tpl {
    name: String,
    transform: Transform,
    mesh: Option<usize>,
    camera: Option<usize>,
    light: Option<usize>,
    hidden: bool,
    children: Vec<Rc<Tpl>>,
    /// The skeleton this node is, with its animation.
    skeleton: Option<(PrimId, Rc<Joints>, Option<Rc<Clip>>)>,
    /// The joint of the skeleton above that this node is.
    joint: Option<usize>,
    /// The skeleton that deforms this node's mesh.
    skin: Option<PrimId>,
    /// Nodes in this subtree.
    nodes: usize,
}

impl Tpl {
    fn is_group(&self) -> bool {
        self.mesh.is_none()
            && self.camera.is_none()
            && self.light.is_none()
            && self.skeleton.is_none()
            && self.joint.is_none()
    }

    /// Takes the place of an only child that adds no transform of its own.
    fn collapse(&mut self) {
        if !self.is_group() {
            return;
        }
        let [only] = self.children.as_slice() else {
            return;
        };
        if !only.transform.is_identity()
            || only.hidden
            || only.skeleton.is_some()
            || only.joint.is_some()
        {
            return;
        }
        let only = only.clone();
        self.mesh = only.mesh;
        self.camera = only.camera;
        self.light = only.light;
        self.skin = only.skin.clone();
        self.children = only.children.clone();
    }

    fn count(children: &[Rc<Tpl>]) -> Result<usize, SolidError> {
        let nodes = children
            .iter()
            .fold(1usize, |n, c| n.saturating_add(c.nodes));
        if nodes > MAX_NODES {
            return Err(err(format!(
                "the stage expands to more than {MAX_NODES} nodes"
            )));
        }
        Ok(nodes)
    }
}

/// The `skel:` bindings a prim has, its own or from above.
#[derive(Clone, Default)]
struct SkelBinding {
    skeleton: Option<At>,
    animation: Option<At>,
}

/// A prim by the layer stack whose namespace names it, and its path there.
#[derive(Clone)]
struct At {
    stack: usize,
    path: String,
}

impl At {
    fn child(&self, name: &str) -> At {
        At {
            stack: self.stack,
            path: join(&self.path, name),
        }
    }
}

/// A mesh's opinions, its materials and the skeleton it is bound to.
type MeshKey = (Key, Vec<Option<usize>>, Option<PrimId>);

struct Importer {
    stage: Stage,
    builder: SceneBuilder,
    materials: HashMap<Key, usize>,
    images: HashMap<String, usize>,
    /// With whether the mesh is skinned.
    meshes: HashMap<MeshKey, (Option<usize>, bool)>,
    skeletons: HashMap<PrimId, Option<Rc<Joints>>>,
    clips: HashMap<PrimId, Option<Rc<Clip>>>,
    time_codes_per_second: f64,
    cameras: HashMap<Key, usize>,
    lights: HashMap<Key, usize>,
    prototypes: HashMap<(usize, String, Option<usize>), Rc<Tpl>>,
    /// Prototypes being built, to catch one that instances itself.
    building: HashSet<(usize, String)>,
    /// Meshes that author `doubleSided`, with its value.
    sided_meshes: Vec<(usize, bool)>,
    warnings: BTreeSet<String>,
    triangles: u64,
    /// Prims turned into templates so far.
    built: usize,
}

/// Converts a composed stage into a [`Scene`].
pub fn stage_to_scene(stage: Stage) -> Result<Scene, SolidError> {
    let meta = stage.root_meta().clone();
    let builder = match &meta.default_prim {
        Some(name) => SceneBuilder::named(name.as_str()),
        None => SceneBuilder::new(),
    };
    let mut importer = Importer {
        stage,
        builder,
        materials: HashMap::new(),
        images: HashMap::new(),
        meshes: HashMap::new(),
        skeletons: HashMap::new(),
        clips: HashMap::new(),
        time_codes_per_second: meta
            .time_codes_per_second
            .filter(|t| t.is_finite() && *t > 0.0)
            .unwrap_or(24.0),
        cameras: HashMap::new(),
        lights: HashMap::new(),
        prototypes: HashMap::new(),
        building: HashSet::new(),
        sided_meshes: Vec::new(),
        warnings: BTreeSet::new(),
        triangles: 0,
        built: 0,
    };
    let root = At {
        stack: 0,
        path: "/".into(),
    };
    importer.collect_materials(&root, 0)?;

    let mut roots = Vec::new();
    for name in importer.stage.prim(0, "/")?.child_names() {
        if let Some(tpl) =
            importer.build(&root.child(&name), None, &SkelBinding::default(), false, 0)?
        {
            roots.push(tpl);
        }
    }
    let total = roots.iter().fold(0usize, |n, t| n.saturating_add(t.nodes));
    if total > MAX_NODES {
        return Err(err(format!(
            "the stage expands to more than {MAX_NODES} nodes"
        )));
    }

    let mut out = Emitted::default();
    for tpl in &roots {
        emit(&mut importer.builder, tpl, None, Mat4::IDENTITY, &mut out);
    }

    let mut scene = importer.builder.build();
    for id in std::mem::take(&mut out.hidden) {
        if let Some(node) = scene.node_mut(id) {
            node.extensions.insert(Hidden);
        }
    }
    apply_double_sided(&mut scene, &importer.sided_meshes);
    out.rigged.apply(&mut scene)?;
    scene.metadata.source_format = Some("USDA 1.0".into());
    if let Some(axis) = &meta.up_axis {
        scene
            .metadata
            .extra
            .insert("upAxis".into(), Value::String(axis.clone()));
    }
    // The points stay in the stage's units; the caller applies this.
    if let Some(meters) = meta.meters_per_unit {
        scene
            .metadata
            .extra
            .insert("metersPerUnit".into(), Value::Float(meters));
    }
    importer.warnings.append(&mut importer.stage.warnings);
    if !importer.warnings.is_empty() {
        let text = importer.warnings.into_iter().collect::<Vec<_>>().join("; ");
        scene
            .metadata
            .extra
            .insert("usd.warnings".into(), Value::String(text));
    }
    Ok(scene)
}

/// What emitting the nodes finds, by the nodes made.
#[derive(Default)]
struct Emitted {
    hidden: Vec<NodeId>,
    rigged: Rigged,
    /// The nodes from the root down to the one being emitted.
    chain: Vec<NodeId>,
    /// The skeleton whose joints are being emitted.
    skeleton: Option<usize>,
}

fn emit(
    builder: &mut SceneBuilder,
    tpl: &Tpl,
    parent: Option<NodeId>,
    parent_world: Mat4,
    out: &mut Emitted,
) {
    let id = match parent {
        None => builder.add_root_node(tpl.name.clone()),
        Some(p) => builder.add_child_node(p, tpl.name.clone()),
    };
    builder.set_transform(id, tpl.transform.clone());
    if let Some(mesh) = tpl.mesh {
        builder.attach_mesh(id, mesh);
    }
    if let Some(camera) = tpl.camera {
        builder.attach_camera(id, camera);
    }
    if let Some(light) = tpl.light {
        builder.attach_light(id, light);
    }
    if tpl.hidden {
        out.hidden.push(id);
    }
    let t = &tpl.transform;
    let world =
        parent_world * Mat4::from_scale_rotation_translation(t.scale, t.rotation, t.translation);
    out.chain.push(id);
    if let (Some(joint), Some(skeleton)) = (tpl.joint, out.skeleton) {
        out.rigged.skeletons[skeleton].joint_nodes[joint] = Some(id);
    }
    if let Some(skeleton) = &tpl.skin {
        out.rigged.meshes.push(skel::Bound {
            skeleton: skeleton.clone(),
            node: id,
            chain: out.chain.clone(),
            parent_world,
        });
    }
    let outer = out.skeleton;
    if let Some((skeleton, joints, clip)) = &tpl.skeleton {
        out.skeleton = Some(out.rigged.skeletons.len());
        out.rigged.skeletons.push(skel::Placed {
            id: skeleton.clone(),
            node: id,
            chain: out.chain.clone(),
            world,
            joints: joints.clone(),
            clip: clip.clone(),
            joint_nodes: vec![None; joints.paths.len()],
        });
    }
    for child in &tpl.children {
        emit(builder, child, Some(id), world, out);
    }
    out.skeleton = outer;
    out.chain.pop();
}

/// A node for each joint, under their parents.
fn joint_nodes(joints: &Joints) -> Result<Vec<Rc<Tpl>>, SolidError> {
    let count = joints.paths.len();
    let mut below: Vec<Vec<Rc<Tpl>>> = vec![Vec::new(); count];
    let mut roots = Vec::new();
    // Deepest first, so a joint's children are made before it; backwards
    // within a depth, to be turned round again.
    let mut order: Vec<usize> = (0..count).collect();
    order.sort_by_key(|&i| (joints.depth[i], i));
    for &i in order.iter().rev() {
        let mut children = std::mem::take(&mut below[i]);
        children.reverse();
        let nodes = Tpl::count(&children)?;
        let tpl = Rc::new(Tpl {
            name: joints.names[i].clone(),
            transform: decompose(joints.rest[i]),
            mesh: None,
            camera: None,
            light: None,
            hidden: false,
            children,
            skeleton: None,
            joint: Some(i),
            skin: None,
            nodes,
        });
        match joints.parents[i] {
            Some(p) => below[p].push(tpl),
            None => roots.push(tpl),
        }
    }
    roots.reverse();
    Ok(roots)
}

impl Importer {
    /// Every `Material` of the stage, in namespace order.
    fn collect_materials(&mut self, at: &At, depth: usize) -> Result<(), SolidError> {
        let prim = self.stage.prim(at.stack, &at.path)?;
        if depth > 0 && (!prim.active() || prim.specifier() == Specifier::Class) {
            return Ok(());
        }
        if prim.type_name() == "Material" {
            self.material(at, &prim)?;
            return Ok(());
        }
        if depth >= MAX_TREE_DEPTH {
            return Err(err("the stage nests too deeply"));
        }
        for name in prim.child_names() {
            self.collect_materials(&at.child(&name), depth + 1)?;
        }
        Ok(())
    }

    /// The template of the prim at `at`, or `None` when it is not drawn.
    fn build(
        &mut self,
        at: &At,
        binding: Option<usize>,
        skel: &SkelBinding,
        prototype: bool,
        depth: usize,
    ) -> Result<Option<Rc<Tpl>>, SolidError> {
        if depth >= MAX_TREE_DEPTH {
            return Err(err("the stage nests too deeply"));
        }
        let prim = self.stage.prim(at.stack, &at.path)?;
        if !prim.exists() || !prim.active() {
            return Ok(None);
        }
        // Classes and pure overrides are not part of the stage; an instancer
        // may still name an `over` as its prototype.
        match prim.specifier() {
            Specifier::Def => {}
            Specifier::Over if prototype => {}
            _ => return Ok(None),
        }
        let kind = prim.type_name().to_string();
        if matches!(kind.as_str(), "Material" | "Shader" | "GeomSubset") {
            return Ok(None);
        }
        for arc in prim.unsupported() {
            self.warnings.insert(format!("{arc} are not composed"));
        }
        if kind == "BlendShape" || !prim.targets("skel:blendShapeTargets").is_empty() {
            self.warnings.insert("blend shapes are not read".into());
        }
        if token(&prim, "primvars:skel:skinningMethod").is_some_and(|m| m != "classicLinear") {
            self.warnings
                .insert("dual quaternion skinning is read as linear".into());
        }

        // Counted before the subtree, so a stage that multiplies itself
        // through references stops early.
        self.built += 1;
        if self.built > MAX_NODES {
            return Err(err(format!(
                "the stage expands to more than {MAX_NODES} nodes"
            )));
        }

        let name = at.path.rsplit('/').next().unwrap_or_default().to_string();
        let transform = self.local_transform(&prim);
        // A prototype's own visibility does not hide its instances.
        let hidden = !prototype
            && (token(&prim, "visibility") == Some("invisible")
                || token(&prim, "purpose") == Some("guide"));
        let binding = self.binding(&prim)?.or(binding);
        let mut skel = skel.clone();
        if let Some(found) = self.related(&prim, "skel:skeleton", "Skeleton")? {
            skel.skeleton = Some(found);
        }
        if let Some(found) = self.related(&prim, "skel:animationSource", "SkelAnimation")? {
            skel.animation = Some(found);
        }

        let mut mesh = None;
        let mut skin = None;
        let mut camera = None;
        let mut light = None;
        if kind == "Mesh" {
            let skeleton = match &skel.skeleton {
                Some(found) => self
                    .joints(found)?
                    .map(|joints| ((found.stack, found.path.clone()), joints)),
                None => None,
            };
            let (made, skinned) = self.mesh(at, &prim, binding, skeleton.as_ref())?;
            mesh = made;
            skin = skeleton.filter(|_| skinned).map(|(id, _)| id);
        } else if kind == "Camera" {
            let key = opinions(&prim);
            camera = Some(match self.cameras.get(&key) {
                Some(&i) => i,
                None => {
                    let i = self.builder.push_camera(build_camera(&name, &prim));
                    self.cameras.insert(key, i);
                    i
                }
            });
        } else if kind.ends_with("Light") {
            let key = opinions(&prim);
            light = Some(match self.lights.get(&key) {
                Some(&i) => i,
                None => {
                    let i = self.builder.push_light(build_light(&name, &prim));
                    self.lights.insert(key, i);
                    i
                }
            });
        }

        let mut skeleton = None;
        let mut joints = Vec::new();
        if kind == "Skeleton" {
            if let Some(found) = self.joints(at)? {
                let clip = match &skel.animation {
                    Some(animation) => self.clip(animation)?,
                    None => None,
                };
                joints = joint_nodes(&found)?;
                skeleton = Some(((at.stack, at.path.clone()), found, clip));
            }
        }

        let mut children = if kind == "PointInstancer" {
            // Prims below an instancer are only drawn as its instances.
            self.instances(at, &prim, binding, &skel, depth)?
        } else {
            let mut children = Vec::new();
            for child in prim.child_names() {
                if let Some(tpl) =
                    self.build(&at.child(&child), binding, &skel, false, depth + 1)?
                {
                    children.push(tpl);
                }
            }
            children
        };
        children.extend(joints);

        let mut tpl = Tpl {
            name,
            transform,
            mesh,
            camera,
            light,
            hidden,
            children,
            skeleton,
            joint: None,
            skin,
            nodes: 1,
        };
        // What is inside a prototype repeats once per instance, so nodes that
        // only group are not kept there.
        if !self.building.is_empty() {
            if tpl.is_group() && tpl.children.is_empty() && !prototype {
                return Ok(None);
            }
            tpl.collapse();
        }
        tpl.nodes = Tpl::count(&tpl.children)?;
        Ok(Some(Rc::new(tpl)))
    }

    // ── Skeletons ────────────────────────────────────────────────────────────

    /// What the relationship `name` points at, when it is a `kind`.
    fn related(
        &mut self,
        prim: &Composed,
        name: &str,
        kind: &str,
    ) -> Result<Option<At>, SolidError> {
        let Some(target) = prim.targets(name).into_iter().next() else {
            return Ok(None);
        };
        let (stack, path, found) = self.stage.target(&target)?;
        Ok((found.type_name() == kind).then_some(At { stack, path }))
    }

    fn joints(&mut self, at: &At) -> Result<Option<Rc<Joints>>, SolidError> {
        let key = (at.stack, at.path.clone());
        if let Some(found) = self.skeletons.get(&key) {
            return Ok(found.clone());
        }
        let prim = self.stage.prim(at.stack, &at.path)?;
        let joints = Joints::read(&at.path, &prim)?.map(Rc::new);
        self.skeletons.insert(key, joints.clone());
        Ok(joints)
    }

    fn clip(&mut self, at: &At) -> Result<Option<Rc<Clip>>, SolidError> {
        let key = (at.stack, at.path.clone());
        if let Some(found) = self.clips.get(&key) {
            return Ok(found.clone());
        }
        let prim = self.stage.prim(at.stack, &at.path)?;
        let clip = Clip::read(&at.path, &prim, self.time_codes_per_second)?.map(Rc::new);
        self.clips.insert(key, clip.clone());
        Ok(clip)
    }

    // ── Point instancer ──────────────────────────────────────────────────────

    fn instances(
        &mut self,
        at: &At,
        prim: &Composed,
        binding: Option<usize>,
        skel: &SkelBinding,
        depth: usize,
    ) -> Result<Vec<Rc<Tpl>>, SolidError> {
        let path = &at.path;
        let Some(UsdValue::IntArray(indices)) = prim.value("protoIndices") else {
            return Ok(Vec::new());
        };
        let count = indices.len();
        if count > MAX_NODES {
            return Err(err(format!("{path}: more than {MAX_NODES} instances")));
        }
        let wrong = |what: &str| {
            err(format!(
                "{path}: {what} does not have one entry per instance"
            ))
        };
        let positions = match prim.value("positions") {
            Some(UsdValue::Vec3fArray(v)) if v.len() == count => v,
            _ => return Err(wrong("positions")),
        };
        let orientations = match prim
            .value("orientations")
            .or_else(|| prim.value("orientationsf"))
        {
            Some(UsdValue::Vec4fArray(v)) if v.len() == count => Some(v),
            Some(UsdValue::Vec4fArray(v)) if v.is_empty() => None,
            None => None,
            _ => return Err(wrong("orientations")),
        };
        let scales = match prim.value("scales") {
            Some(UsdValue::Vec3fArray(v)) if v.len() == count => Some(v),
            Some(UsdValue::Vec3fArray(v)) if v.is_empty() => None,
            None => None,
            _ => return Err(wrong("scales")),
        };
        let ids = match prim.value("ids") {
            Some(UsdValue::IntArray(v)) if v.len() == count => Some(v),
            _ => None,
        };
        let invisible: HashSet<i64> = match prim.value("invisibleIds") {
            Some(UsdValue::IntArray(v)) => v.iter().copied().collect(),
            _ => HashSet::new(),
        };

        let targets = prim.targets("prototypes");
        let mut prototypes: Vec<Option<Option<Rc<Tpl>>>> = vec![None; targets.len()];
        let mut out = Vec::with_capacity(count);
        let mut nodes = 1usize;
        for (i, &index) in indices.iter().enumerate() {
            let id = ids.map_or(i as i64, |ids| ids[i]);
            if invisible.contains(&id) {
                continue;
            }
            let slot = usize::try_from(index)
                .ok()
                .filter(|&s| s < targets.len())
                .ok_or_else(|| err(format!("{path}: protoIndices names prototype {index}")))?;
            if prototypes[slot].is_none() {
                let (stack, target, found) = self.stage.target(&targets[slot])?;
                if !found.exists() {
                    return Err(err(format!("{path}: prototype {target} does not exist")));
                }
                let target = At {
                    stack,
                    path: target,
                };
                prototypes[slot] = Some(self.prototype(at, &target, binding, skel, depth)?);
            }
            let Some(Some(proto)) = &prototypes[slot] else {
                continue;
            };

            let p = positions[i];
            let instance = Transform {
                translation: vec3(p),
                rotation: orientations.map_or(Quat::IDENTITY, |o| quat(o[i])),
                scale: scales.map_or(Vec3::ONE, |s| vec3(s[i])),
            };
            let name = format!("{}_{i}", proto.name);
            // The prototype's own transform applies under the instance's.
            let tpl = if proto.transform.is_identity() {
                Tpl {
                    name,
                    transform: instance,
                    mesh: proto.mesh,
                    camera: proto.camera,
                    light: proto.light,
                    hidden: proto.hidden,
                    children: proto.children.clone(),
                    skeleton: proto.skeleton.clone(),
                    joint: None,
                    skin: proto.skin.clone(),
                    nodes: proto.nodes,
                }
            } else {
                Tpl {
                    name,
                    transform: instance,
                    mesh: None,
                    camera: None,
                    light: None,
                    hidden: false,
                    children: vec![proto.clone()],
                    skeleton: None,
                    joint: None,
                    skin: None,
                    nodes: proto.nodes.saturating_add(1),
                }
            };
            nodes = nodes.saturating_add(tpl.nodes);
            if nodes > MAX_NODES {
                return Err(err(format!(
                    "{path}: the instances expand to more than {MAX_NODES} nodes"
                )));
            }
            out.push(Rc::new(tpl));
        }
        Ok(out)
    }

    fn prototype(
        &mut self,
        instancer: &At,
        target: &At,
        binding: Option<usize>,
        skel: &SkelBinding,
        depth: usize,
    ) -> Result<Option<Rc<Tpl>>, SolidError> {
        let key = (target.stack, target.path.clone(), binding);
        if let Some(found) = self.prototypes.get(&key) {
            return Ok(Some(found.clone()));
        }
        let encloses = target.stack == instancer.stack
            && (instancer.path == target.path
                || instancer.path.starts_with(&format!("{}/", target.path)));
        let visiting = (target.stack, target.path.clone());
        if encloses || !self.building.insert(visiting.clone()) {
            return Err(err(format!(
                "{}: prototype {} contains the instancer itself",
                instancer.path, target.path
            )));
        }
        let tpl = self.build(target, binding, skel, true, depth + 1)?;
        self.building.remove(&visiting);
        if let Some(tpl) = &tpl {
            self.prototypes.insert(key, tpl.clone());
        }
        Ok(tpl)
    }

    // ── Transforms ───────────────────────────────────────────────────────────

    fn local_transform(&mut self, prim: &Composed) -> Transform {
        let order: &[String] = match prim.value("xformOpOrder") {
            Some(UsdValue::TokenArray(v) | UsdValue::StringArray(v)) => v,
            // Without an order, the common three still apply.
            _ => {
                return Transform {
                    translation: vector(prim, "xformOp:translate").unwrap_or(Vec3::ZERO),
                    rotation: vector(prim, "xformOp:rotateXYZ")
                        .map_or(Quat::IDENTITY, |v| euler("XYZ", v)),
                    scale: vector(prim, "xformOp:scale").unwrap_or(Vec3::ONE),
                }
            }
        };

        // Translate, rotate and scale in that order are a `Transform` exactly.
        let mut simple = Transform::IDENTITY;
        let mut stage = 0;
        let mut matrix = Mat4::IDENTITY;
        let mut exact = true;
        for op in order {
            if op == "!resetXformStack!" {
                self.warnings
                    .insert("!resetXformStack! is not applied".into());
                continue;
            }
            let (name, invert) = match op.strip_prefix("!invert!") {
                Some(name) => (name, true),
                None => (op.as_str(), false),
            };
            let Some(value) = prim.value(name) else {
                continue;
            };
            let kind = name.split(':').nth(1).unwrap_or("");
            let (step, order) = match (kind, value) {
                ("translate", UsdValue::Vec3f(v)) => {
                    simple.translation = vec3(*v);
                    (Mat4::from_translation(vec3(*v)), 1)
                }
                ("scale", UsdValue::Vec3f(v)) => {
                    simple.scale = vec3(*v);
                    (Mat4::from_scale(vec3(*v)), 3)
                }
                ("orient", UsdValue::Vec4f(v)) => {
                    simple.rotation = quat(*v);
                    (Mat4::from_quat(simple.rotation), 2)
                }
                ("transform", UsdValue::Matrix4d(m)) => {
                    // USD writes row vectors by rows, which is column-major
                    // for column vectors.
                    let mut a = [0.0f32; 16];
                    for (i, v) in m.iter().flatten().enumerate() {
                        a[i] = *v as f32;
                    }
                    (Mat4::from_cols_array(&a), 0)
                }
                (kind, value) => {
                    let Some(axes) = kind.strip_prefix("rotate") else {
                        self.warnings.insert(format!("{name} is not applied"));
                        continue;
                    };
                    let angles = match value {
                        UsdValue::Vec3f(v) => vec3(*v),
                        UsdValue::Float(f) => Vec3::splat(*f as f32),
                        UsdValue::Int(i) => Vec3::splat(*i as f32),
                        _ => continue,
                    };
                    simple.rotation = euler(axes, angles);
                    (Mat4::from_quat(simple.rotation), 2)
                }
            };
            exact &= !invert && order > stage;
            stage = order;
            matrix *= if invert { step.inverse() } else { step };
        }
        if exact {
            simple
        } else {
            decompose(matrix)
        }
    }

    // ── Materials ────────────────────────────────────────────────────────────

    /// The material a prim binds itself (not one it inherits).
    fn binding(&mut self, prim: &Composed) -> Result<Option<usize>, SolidError> {
        let Some(target) = prim.targets("material:binding").into_iter().next() else {
            return Ok(None);
        };
        let (stack, path, found) = self.stage.target(&target)?;
        if found.type_name() != "Material" {
            return Ok(None);
        }
        Ok(Some(self.material(&At { stack, path }, &found)?))
    }

    fn material(&mut self, at: &At, prim: &Composed) -> Result<usize, SolidError> {
        let key = opinions(prim);
        if let Some(&i) = self.materials.get(&key) {
            return Ok(i);
        }
        let name = at.path.rsplit('/').next().unwrap_or_default();
        let mut mat = Material::new(name);

        let mut shaders = Vec::new();
        for child in prim.child_names() {
            let shader = self.stage.prim(at.stack, &join(&at.path, &child))?;
            if shader.type_name() == "Shader" && shader.active() {
                shaders.push((child, shader));
            }
        }
        let surface = shaders
            .iter()
            .position(|(_, s)| token(s, "info:id") == Some("UsdPreviewSurface"))
            .or_else(|| {
                shaders
                    .iter()
                    .position(|(_, s)| s.value("inputs:file").is_none())
            });

        if let Some(surface) = surface {
            let shader = shaders[surface].1.clone();
            if let Some(UsdValue::Vec3f(c)) = shader.value("inputs:diffuseColor") {
                let c = vec3(*c);
                mat.base_color_factor = Vec4::new(c.x, c.y, c.z, 1.0);
            }
            if let Some(UsdValue::Vec3f(c)) = shader.value("inputs:emissiveColor") {
                mat.emissive_factor = vec3(*c);
            }
            if let Some(v) = number(&shader, "inputs:roughness") {
                mat.roughness_factor = v as f32;
            }
            if let Some(v) = number(&shader, "inputs:metallic") {
                mat.metallic_factor = v as f32;
            }
            if number(&shader, "inputs:opacity").is_some_and(|v| v < 1.0) {
                mat.alpha_mode = AlphaMode::Blend;
            }
            // Files written before `doubleSided` moved to the mesh.
            if let Some(v) = boolean(&shader, "inputs:doubleSided") {
                mat.double_sided = v;
            }

            // The texture connected to the diffuse colour, else any texture.
            let connected = shader
                .targets("inputs:diffuseColor.connect")
                .into_iter()
                .next();
            let mut texture = None;
            if let Some(mut target) = connected {
                let path = match &mut target {
                    crate::compose::Target::Stage(p) | crate::compose::Target::Layer(_, p) => p,
                };
                if let Some(dot) = path.rfind('.') {
                    path.truncate(dot);
                }
                let (_, _, found) = self.stage.target(&target)?;
                if found.value("inputs:file").is_some() {
                    texture = Some(found);
                }
            }
            let texture = texture.or_else(|| {
                shaders
                    .iter()
                    .enumerate()
                    .find(|(i, (_, s))| *i != surface && s.value("inputs:file").is_some())
                    .map(|(_, (_, s))| s.clone())
            });
            if let Some(texture) = texture {
                if let Some((UsdValue::Asset(asset), site)) = texture.value_and_site("inputs:file")
                {
                    // Relative to the asset's folder, whichever layer said it.
                    let dir = &site.layer().dir;
                    let uri = if dir.is_empty() || asset.is_empty() {
                        asset.clone()
                    } else {
                        self.stage
                            .resolve(dir, asset)
                            .map_or_else(|_| asset.clone(), |p| p.join("/"))
                    };
                    mat.base_color_texture = Some(TextureRef::new(self.texture(uri)));
                }
            }
        }

        let index = self.builder.push_material(mat);
        self.materials.insert(key, index);
        Ok(index)
    }

    fn texture(&mut self, uri: String) -> usize {
        let image = match self.images.get(&uri) {
            Some(&i) => i,
            None => {
                // Prefer the bytes embedded in a USDZ archive over a bare URI
                // (which cannot be resolved for zip contents).
                let source = self
                    .stage
                    .archive()
                    .and_then(|a| a.get(&crate::usdz::normalize_asset_path(&uri)))
                    .map(|(mime, data)| ImageSource::Embedded {
                        mime_type: mime.clone(),
                        data: data.clone(),
                    })
                    .unwrap_or_else(|| ImageSource::Uri(uri.clone()));
                let i = self.builder.push_image(Image {
                    name: uri.clone(),
                    source,
                    extensions: Default::default(),
                });
                self.images.insert(uri.clone(), i);
                i
            }
        };
        self.builder.push_texture(Texture {
            name: uri,
            image_index: image,
            sampler: Default::default(),
            extensions: Default::default(),
        })
    }

    // ── Meshes ───────────────────────────────────────────────────────────────

    fn mesh(
        &mut self,
        at: &At,
        prim: &Composed,
        binding: Option<usize>,
        skeleton: Option<&(PrimId, Rc<Joints>)>,
    ) -> Result<(Option<usize>, bool), SolidError> {
        // The mesh's material, then one per face subset.
        let mut slots = vec![binding];
        let mut subsets = Vec::new();
        for child in prim.child_names() {
            let subset = self.stage.prim(at.stack, &join(&at.path, &child))?;
            if subset.type_name() != "GeomSubset"
                || !subset.active()
                || token(&subset, "elementType").is_some_and(|t| t != "face")
            {
                continue;
            }
            let material = self.binding(&subset)?.or(binding);
            let slot = slots
                .iter()
                .position(|&s| s == material)
                .unwrap_or_else(|| {
                    slots.push(material);
                    slots.len() - 1
                });
            subsets.push((slot, subset));
        }

        // A local transform or visibility does not change the geometry.
        let key = key_of(prim, |s| {
            s.has_children()
                || s.prim().attributes.iter().any(|a| {
                    !a.name.starts_with("xformOp")
                        && !matches!(a.name.as_str(), "visibility" | "purpose" | "extent")
                })
        });
        // Subset materials are part of what the mesh is.
        let mut bound = slots.clone();
        bound.extend(subsets.iter().map(|(slot, _)| Some(*slot)));
        let bones = skeleton.map(|(id, _)| id.clone());
        if let Some(&found) = self
            .meshes
            .get(&(key.clone(), bound.clone(), bones.clone()))
        {
            return Ok(found);
        }

        let name = at.path.rsplit('/').next().unwrap_or_default();
        let influences = match (skeleton, prim.value("points")) {
            (Some((_, joints)), Some(UsdValue::Vec3fArray(points))) => {
                Influences::read(&at.path, prim, joints, points.len())?
            }
            _ => None,
        };
        let mesh = self.build_mesh(name, &at.path, prim, &slots, &subsets, influences.as_ref())?;
        let index = mesh.map(|mesh| {
            let i = self.builder.push_mesh(mesh);
            if let Some(sided) = boolean(prim, "doubleSided") {
                self.sided_meshes.push((i, sided));
            }
            i
        });
        let made = (index, influences.is_some() && index.is_some());
        self.meshes.insert((key, bound, bones), made);
        Ok(made)
    }

    fn build_mesh(
        &mut self,
        name: &str,
        path: &str,
        prim: &Composed,
        slots: &[Option<usize>],
        subsets: &[(usize, Rc<Composed>)],
        influences: Option<&Influences>,
    ) -> Result<Option<Mesh>, SolidError> {
        let Some(UsdValue::Vec3fArray(points)) = prim.value("points") else {
            return Ok(None);
        };
        let (Some(UsdValue::IntArray(counts)), Some(UsdValue::IntArray(corners))) = (
            prim.value("faceVertexCounts"),
            prim.value("faceVertexIndices"),
        ) else {
            return Ok(None);
        };

        let mut used = 0usize;
        let mut triangles = 0u64;
        for &count in counts {
            let count = usize::try_from(count)
                .ok()
                .filter(|&c| c <= corners.len() - used)
                .ok_or_else(|| {
                    err(format!(
                        "{path}: faceVertexCounts does not match faceVertexIndices"
                    ))
                })?;
            used += count;
            triangles += count.saturating_sub(2) as u64;
        }
        self.triangles = self.triangles.saturating_add(triangles);
        if self.triangles > MAX_TRIANGLES {
            return Err(err(format!("more than {MAX_TRIANGLES} triangles")));
        }

        let mut face_slot = vec![0usize; counts.len()];
        for (slot, subset) in subsets {
            if let Some(UsdValue::IntArray(faces)) = subset.value("indices") {
                for &face in faces {
                    let s = usize::try_from(face)
                        .ok()
                        .and_then(|f| face_slot.get_mut(f))
                        .ok_or_else(|| err(format!("{path}: GeomSubset names face {face}")))?;
                    *s = *slot;
                }
            }
        }

        let sizes = Sizes {
            corners: corners.len(),
            points: points.len(),
            faces: counts.len(),
        };
        let normals = Primvar::new(prim, "primvars:normals", &sizes, |v| match v {
            UsdValue::Vec3fArray(a) => Some(a.as_slice()),
            _ => None,
        })
        .or_else(|| {
            Primvar::new(prim, "normals", &sizes, |v| match v {
                UsdValue::Vec3fArray(a) => Some(a.as_slice()),
                _ => None,
            })
        });
        let uvs = ["primvars:st", "primvars:UVMap", "primvars:uv"]
            .iter()
            .find_map(|name| Uvs::new(prim, name, &sizes));
        let vec3s = |name: &str| {
            Primvar::new(prim, name, &sizes, |v| match v {
                UsdValue::Vec3fArray(a) => Some(a.as_slice()),
                _ => None,
            })
        };
        let colors = vec3s("primvars:displayColor");
        let opacities = Primvar::new(prim, "primvars:displayOpacity", &sizes, |v| match v {
            UsdValue::FloatArray(a) => Some(a.as_slice()),
            _ => None,
        });
        // Skinned points are stored where the skeleton has them at bind time.
        let placed = influences.map_or(Mat4::IDENTITY, |i| i.geom_bind);
        let turned = glam::Mat3::from_mat4(placed.inverse().transpose());
        let left_handed =
            (token(prim, "orientation") == Some("leftHanded")) != (placed.determinant() < 0.0);

        let mut mesh = Mesh::new(name);
        mesh.vertices.reserve(triangles as usize * 3);
        let mut indices: Vec<Vec<u32>> = vec![Vec::new(); slots.len()];
        let mut start = 0usize;
        for (face, &count) in counts.iter().enumerate() {
            let count = count as usize;
            // Fan-triangulate the face.
            for i in 1..count.saturating_sub(1) {
                let fan = if left_handed {
                    [0, i + 1, i]
                } else {
                    [0, i, i + 1]
                };
                for k in fan {
                    let corner = start + k;
                    let point = usize::try_from(corners[corner])
                        .ok()
                        .filter(|&p| p < points.len())
                        .ok_or_else(|| {
                            err(format!("{path}: faceVertexIndices names a missing point"))
                        })?;
                    let mut v = Vertex::new(placed.transform_point3(vec3(points[point])));
                    v.skin_weights = influences.map(|i| i.of(point));
                    if let Some(normals) = &normals {
                        let mut normal = normals
                            .get(corner, point, face)
                            .map_or(Vec3::Y, |n| vec3(*n));
                        if influences.is_some() {
                            normal = (turned * normal).try_normalize().unwrap_or(normal);
                        }
                        v.normal = Some(normal);
                    }
                    if let Some(uvs) = &uvs {
                        v.uvs[0] = uvs.get(corner, point, face);
                    }
                    if let Some(color) = colors.as_ref().and_then(|c| c.get(corner, point, face)) {
                        let opacity = opacities.as_ref().and_then(|o| o.get(corner, point, face));
                        let opacity = opacity.map_or(1.0, |o| *o as f32);
                        v.colors[0] = Some(vec3(*color).extend(opacity));
                    }
                    indices[face_slot[face]].push(mesh.vertices.len() as u32);
                    mesh.vertices.push(v);
                }
            }
            start += count;
        }

        for (indices, material) in indices.into_iter().zip(slots) {
            if !indices.is_empty() {
                mesh.primitives
                    .push(Primitive::triangles(indices, *material));
            }
        }
        // USD allows placeholder prims.
        Ok((!mesh.is_empty()).then_some(mesh))
    }
}

/// The sites that say something about an object, so that a local prim holding
/// only a reference does not make its own copy of what it references. When none
/// does, every site: two empty prims are still two objects.
fn key_of(prim: &Composed, says: impl Fn(&Site) -> bool) -> Key {
    let key: Key = prim
        .sites
        .iter()
        .filter(|s| says(s))
        .map(Site::id)
        .collect();
    if key.is_empty() {
        prim.sites.iter().map(Site::id).collect()
    } else {
        key
    }
}

fn opinions(prim: &Composed) -> Key {
    key_of(prim, |s| {
        !s.prim().attributes.is_empty() || s.has_children()
    })
}

struct Sizes {
    corners: usize,
    points: usize,
    faces: usize,
}

/// A per-corner, per-point, per-face or constant attribute.
struct Primvar<'a, T> {
    values: &'a [T],
    indices: Option<&'a [i64]>,
    by: By,
}

#[derive(Clone, Copy)]
enum By {
    Corner,
    Point,
    Face,
    Constant,
}

impl<'a, T> Primvar<'a, T> {
    fn new(
        prim: &'a Composed,
        name: &str,
        sizes: &Sizes,
        values: impl Fn(&'a UsdValue) -> Option<&'a [T]>,
    ) -> Option<Self> {
        let values = values(prim.value(name)?)?;
        let indices = match prim.value(&format!("{name}:indices")) {
            Some(UsdValue::IntArray(v)) => Some(v.as_slice()),
            _ => None,
        };
        let n = indices.map_or(values.len(), <[i64]>::len);
        let by = match token(prim, &format!("{name}:interpolation")) {
            Some("faceVarying") => By::Corner,
            Some("vertex" | "varying") => By::Point,
            Some("uniform") => By::Face,
            Some("constant") => By::Constant,
            _ if n == sizes.corners => By::Corner,
            _ if n == sizes.points => By::Point,
            _ if n == 1 => By::Constant,
            _ if n == sizes.faces => By::Face,
            _ => By::Corner,
        };
        Some(Self {
            values,
            indices,
            by,
        })
    }

    fn get(&self, corner: usize, point: usize, face: usize) -> Option<&'a T> {
        let mut i = match self.by {
            By::Corner => corner,
            By::Point => point,
            By::Face => face,
            By::Constant => 0,
        };
        if let Some(indices) = self.indices {
            i = usize::try_from(*indices.get(i)?).ok()?;
        }
        self.values.get(i)
    }
}

/// UV sets are written as two or (by older savers) three components.
enum Uvs<'a> {
    Two(Primvar<'a, [f64; 2]>),
    Three(Primvar<'a, [f64; 3]>),
}

impl<'a> Uvs<'a> {
    fn new(prim: &'a Composed, name: &str, sizes: &Sizes) -> Option<Self> {
        Primvar::new(prim, name, sizes, |v| match v {
            UsdValue::Vec2fArray(a) => Some(a.as_slice()),
            _ => None,
        })
        .map(Uvs::Two)
        .or_else(|| {
            Primvar::new(prim, name, sizes, |v| match v {
                UsdValue::Vec3fArray(a) => Some(a.as_slice()),
                _ => None,
            })
            .map(Uvs::Three)
        })
    }

    fn get(&self, corner: usize, point: usize, face: usize) -> Option<Vec2> {
        match self {
            Uvs::Two(p) => p.get(corner, point, face).map(|u| [u[0], u[1]]),
            Uvs::Three(p) => p.get(corner, point, face).map(|u| [u[0], u[1]]),
        }
        .map(|[u, v]| Vec2::new(u as f32, v as f32))
    }
}

/// Puts each mesh's authored `doubleSided` on its materials. A mesh that does
/// not author it keeps what its material says. Meshes sharing a material but
/// disagreeing get their own copy of it; a double-sided mesh with no material
/// gets a plain default one, the only place the scene can hold the setting.
fn apply_double_sided(scene: &mut Scene, authored: &[(usize, bool)]) {
    if authored.is_empty() {
        return;
    }
    let authored: HashMap<usize, bool> = authored.iter().copied().collect();

    // What the meshes using each material want: [single sided, double sided].
    let mut wanted = vec![[false; 2]; scene.materials.len()];
    for (i, mesh) in scene.meshes.iter().enumerate() {
        for m in mesh.primitives.iter().filter_map(|p| p.material_index) {
            let sided = authored
                .get(&i)
                .copied()
                .unwrap_or(scene.materials[m].double_sided);
            wanted[m][usize::from(sided)] = true;
        }
    }

    let own: Vec<bool> = scene.materials.iter().map(|m| m.double_sided).collect();
    for (m, [single, double]) in wanted.iter().enumerate() {
        if single != double {
            scene.materials[m].double_sided = *double;
        }
    }

    let mut copies: HashMap<usize, usize> = HashMap::new();
    let mut unbound: Option<usize> = None;
    for (i, mesh) in scene.meshes.iter_mut().enumerate() {
        let Some(&sided) = authored.get(&i) else {
            continue;
        };
        for primitive in &mut mesh.primitives {
            match primitive.material_index {
                Some(m) if m < own.len() => {
                    if wanted[m] == [true, true] && sided != own[m] {
                        let copy = *copies.entry(m).or_insert_with(|| {
                            let mut material = scene.materials[m].clone();
                            material.double_sided = sided;
                            material.name.push_str(if sided {
                                "_doubleSided"
                            } else {
                                "_singleSided"
                            });
                            scene.materials.push(material);
                            scene.materials.len() - 1
                        });
                        primitive.material_index = Some(copy);
                    }
                }
                Some(_) => {}
                None if sided => {
                    let index = *unbound.get_or_insert_with(|| {
                        let mut material = Material::new("doubleSided");
                        material.metallic_factor = 0.0;
                        material.double_sided = true;
                        scene.materials.push(material);
                        scene.materials.len() - 1
                    });
                    primitive.material_index = Some(index);
                }
                None => {}
            }
        }
    }
}

// ── Camera ────────────────────────────────────────────────────────────────────

fn build_camera(name: &str, prim: &Composed) -> Camera {
    let projection = if token(prim, "projection") == Some("orthographic") {
        let h = number(prim, "horizontalAperture").unwrap_or(20.955);
        let v = number(prim, "verticalAperture").unwrap_or(15.2908);
        Projection::Orthographic(OrthographicCamera {
            x_mag: h as f32,
            y_mag: v as f32,
            z_near: number(prim, "clippingRange").unwrap_or(0.1) as f32,
            z_far: 100.0,
        })
    } else {
        let fov = number(prim, "fov")
            .or_else(|| {
                // Computed from the aperture and focal length.
                let ha = number(prim, "horizontalAperture")?;
                let fl = number(prim, "focalLength")?;
                Some(2.0 * (ha / (2.0 * fl)).atan())
            })
            .unwrap_or(std::f64::consts::FRAC_PI_4) as f32;
        Projection::Perspective(PerspectiveCamera {
            fov_y: fov,
            aspect_ratio: None,
            z_near: 0.1,
            z_far: Some(1000.0),
        })
    };
    Camera {
        name: name.to_string(),
        projection,
        extensions: Default::default(),
    }
}

// ── Lights ────────────────────────────────────────────────────────────────────

fn build_light(name: &str, prim: &Composed) -> Light {
    let color = vector(prim, "inputs:color")
        .or_else(|| vector(prim, "color"))
        .unwrap_or(Vec3::ONE);
    let intensity = number(prim, "inputs:intensity")
        .or_else(|| number(prim, "intensity"))
        .unwrap_or(1.0) as f32;
    let base = LightBase {
        name: name.to_string(),
        color,
        intensity,
    };

    match prim.type_name() {
        "PointLight" | "SphereLight" => Light::Point(PointLight {
            base,
            range: number(prim, "inputs:radius").map(|r| r as f32),
            extensions: Default::default(),
        }),
        "SpotLight" => Light::Spot(SpotLight {
            base,
            range: None,
            inner_cone_angle: number(prim, "inputs:shaping:cone:softness").unwrap_or(0.0) as f32,
            outer_cone_angle: number(prim, "inputs:shaping:cone:angle")
                .map_or(std::f32::consts::FRAC_PI_4, |v| v.to_radians() as f32),
            extensions: Default::default(),
        }),
        _ => Light::Directional(DirectionalLight {
            base,
            extensions: Default::default(),
        }),
    }
}

// ── Values ────────────────────────────────────────────────────────────────────

fn vec3(v: [f64; 3]) -> Vec3 {
    Vec3::new(v[0] as f32, v[1] as f32, v[2] as f32)
}

fn quat(v: [f64; 4]) -> Quat {
    let q = Quat::from_xyzw(v[0] as f32, v[1] as f32, v[2] as f32, v[3] as f32);
    let length = q.length();
    if length.is_finite() && length > 1e-6 {
        q * length.recip()
    } else {
        Quat::IDENTITY
    }
}

/// `axes` in the order applied, `degrees` indexed by axis.
fn euler(axes: &str, degrees: Vec3) -> Quat {
    axes.chars().fold(Quat::IDENTITY, |q, axis| {
        let step = match axis {
            'X' => Quat::from_rotation_x(degrees.x.to_radians()),
            'Y' => Quat::from_rotation_y(degrees.y.to_radians()),
            'Z' => Quat::from_rotation_z(degrees.z.to_radians()),
            _ => Quat::IDENTITY,
        };
        step * q
    })
}

/// The nearest translation, rotation and scale; shear is lost.
pub(crate) fn decompose(m: Mat4) -> Transform {
    let det = m.determinant();
    if det.is_finite() && det.abs() > 1e-20 {
        let (scale, rotation, translation) = m.to_scale_rotation_translation();
        Transform {
            translation,
            rotation,
            scale,
        }
    } else {
        Transform {
            translation: m.w_axis.truncate(),
            rotation: Quat::IDENTITY,
            scale: Vec3::new(
                m.x_axis.truncate().length(),
                m.y_axis.truncate().length(),
                m.z_axis.truncate().length(),
            ),
        }
    }
}

fn token<'a>(prim: &'a Composed, name: &str) -> Option<&'a str> {
    match prim.value(name)? {
        UsdValue::Token(s) | UsdValue::String(s) => Some(s),
        _ => None,
    }
}

fn number(prim: &Composed, name: &str) -> Option<f64> {
    match prim.value(name)? {
        UsdValue::Float(f) => Some(*f),
        UsdValue::Int(i) => Some(*i as f64),
        UsdValue::Vec2f(v) => Some(v[0]), // e.g. clippingRange takes near
        _ => None,
    }
}

/// A `bool`; USDA also writes it as `1` or `0`.
fn boolean(prim: &Composed, name: &str) -> Option<bool> {
    match prim.value(name)? {
        UsdValue::Bool(v) => Some(*v),
        UsdValue::Int(i) => Some(*i != 0),
        _ => None,
    }
}

fn vector(prim: &Composed, name: &str) -> Option<Vec3> {
    match prim.value(name)? {
        UsdValue::Vec3f(v) => Some(vec3(*v)),
        _ => None,
    }
}
