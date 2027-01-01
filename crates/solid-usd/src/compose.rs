//! Stage composition: the opinions that make up each prim, strongest first.
//!
//! Composed, in USD's strength order: the layer and its `subLayers`,
//! `inherits`, `references`, `payload`. Variant sets and `specializes` are not
//! composed. A composed prim is a list of *sites* (a prim in some layer), so
//! nothing is copied however often a layer is referenced.
//!
//! Layers are untrusted: they are only read from the root layer's folder tree
//! (or from the USDZ archive), cycles are errors, and depth, count and size are
//! limited.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;

use solid_rs::SolidError;

use crate::document::{
    Composition, ListOp, Prim, Reference, Specifier, StageMeta, UsdDoc, UsdValue,
};

const MAX_LAYERS: usize = 4096;
const MAX_LAYER_BYTES: u64 = 1 << 30;
const MAX_TOTAL_BYTES: u64 = 4 << 30;
/// Arcs followed from a prim to reach an opinion.
const MAX_ARC_DEPTH: usize = 32;
const MAX_NAMESPACE_DEPTH: usize = 128;
const MAX_SITES: usize = 512;
const MAX_PRIMS: usize = 2_000_000;

fn err(msg: impl Into<String>) -> SolidError {
    SolidError::parse(msg)
}

// ── Layers ───────────────────────────────────────────────────────────────────

/// Where referenced layers are read from.
pub(crate) enum Source {
    /// Files under this folder; `None` when the caller gave no folder.
    Disk(Option<PathBuf>),
    /// A USDZ archive's entries, keyed by normalised path.
    Archive(HashMap<String, (String, Vec<u8>)>),
}

struct Rec {
    /// The prim, without its children.
    prim: Prim,
    children: Vec<u32>,
    by_name: HashMap<String, u32>,
}

/// One layer, flattened for lookup.
pub(crate) struct Layer {
    recs: Vec<Rec>,
    pub meta: StageMeta,
    /// The folder of the layer, as components below the asset root.
    pub dir: Vec<String>,
}

impl Layer {
    fn new(doc: UsdDoc, dir: Vec<String>) -> Self {
        let mut layer = Layer {
            recs: Vec::new(),
            meta: doc.meta,
            dir,
        };
        let mut root = Prim::new(Specifier::Def, "", "");
        root.children = doc.root_prims;
        layer.add(root);
        layer
    }

    fn add(&mut self, mut prim: Prim) -> u32 {
        let children = std::mem::take(&mut prim.children);
        let index = self.recs.len() as u32;
        self.recs.push(Rec {
            prim,
            children: Vec::new(),
            by_name: HashMap::new(),
        });
        for child in children {
            let name = child.name.clone();
            let c = self.add(child);
            let rec = &mut self.recs[index as usize];
            // A repeated name is one prim; keep the first.
            if let std::collections::hash_map::Entry::Vacant(e) = rec.by_name.entry(name) {
                e.insert(c);
                rec.children.push(c);
            }
        }
        index
    }

    fn find(&self, path: &str) -> Option<u32> {
        path.split('/')
            .filter(|p| !p.is_empty())
            .try_fold(0u32, |at, name| {
                self.recs[at as usize].by_name.get(name).copied()
            })
    }
}

// ── Sites ────────────────────────────────────────────────────────────────────

/// One prim of one layer that contributes to a composed prim.
#[derive(Clone)]
pub(crate) struct Site {
    layer: Rc<Layer>,
    prim: u32,
    stack: usize,
    /// The prim's path in its own layer.
    layer_path: Rc<str>,
    /// `(source, destination)` prefixes taking this layer's paths to composed
    /// paths; `None` is the identity.
    map: Option<Rc<(String, String)>>,
    /// The arc targets followed to get here.
    chain: Rc<Vec<(usize, String)>>,
}

impl Site {
    pub fn prim(&self) -> &Prim {
        &self.layer.recs[self.prim as usize].prim
    }

    pub fn layer(&self) -> &Layer {
        &self.layer
    }

    pub fn id(&self) -> (usize, u32) {
        (Rc::as_ptr(&self.layer) as usize, self.prim)
    }

    pub fn has_children(&self) -> bool {
        !self.layer.recs[self.prim as usize].children.is_empty()
    }
}

/// Where a relationship points.
#[derive(Debug)]
pub(crate) enum Target {
    /// A composed path.
    Stage(String),
    /// Outside what the arc brought in: a path in the author's own layers.
    Layer(usize, String),
}

/// The composed opinions of one prim.
pub(crate) struct Composed {
    pub sites: Vec<Site>,
}

impl Composed {
    pub fn exists(&self) -> bool {
        !self.sites.is_empty()
    }

    pub fn specifier(&self) -> Specifier {
        self.sites
            .iter()
            .map(|s| s.prim().specifier)
            .find(|&s| s != Specifier::Over)
            .unwrap_or(Specifier::Over)
    }

    pub fn type_name(&self) -> &str {
        self.sites
            .iter()
            .map(|s| s.prim().type_name.as_str())
            .find(|t| !t.is_empty())
            .unwrap_or("")
    }

    fn composition<T>(&self, pick: impl Fn(&Composition) -> Option<T>) -> Option<T> {
        self.sites.iter().find_map(|s| pick(&s.prim().composition))
    }

    pub fn active(&self) -> bool {
        self.composition(|c| c.active).unwrap_or(true)
    }

    fn instanceable(&self) -> bool {
        self.composition(|c| c.instanceable).unwrap_or(false)
    }

    pub fn unsupported(&self) -> impl Iterator<Item = &str> {
        self.sites
            .iter()
            .flat_map(|s| &s.prim().composition.unsupported)
            .map(String::as_str)
    }

    /// The strongest value of an attribute.
    pub fn value(&self, name: &str) -> Option<&UsdValue> {
        self.value_and_site(name).map(|(v, _)| v)
    }

    pub fn value_and_site(&self, name: &str) -> Option<(&UsdValue, &Site)> {
        self.sites
            .iter()
            .find_map(|s| s.prim().attr(name)?.value.as_ref().map(|v| (v, s)))
            .filter(|(v, _)| **v != UsdValue::Blocked)
    }

    /// The time samples of the strongest site that says something about the
    /// attribute: none when that site only gives it a default.
    pub fn samples(&self, name: &str) -> &[(f64, UsdValue)] {
        self.sites
            .iter()
            .find_map(|s| {
                let a = s.prim().attr(name)?;
                (a.value.is_some() || !a.samples.is_empty()).then_some(a.samples.as_slice())
            })
            .unwrap_or_default()
    }

    /// The strongest targets of a relationship.
    pub fn targets(&self, name: &str) -> Vec<Target> {
        let Some((site, rel)) = self
            .sites
            .iter()
            .find_map(|s| s.prim().rel(name).map(|r| (s, r)))
        else {
            return Vec::new();
        };
        rel.targets
            .iter()
            .map(|t| match &site.map {
                None => Target::Stage(t.clone()),
                Some(map) => match suffix(t, &map.0) {
                    Some(rest) => Target::Stage(format!("{}{rest}", map.1)),
                    None => Target::Layer(site.stack, t.clone()),
                },
            })
            .collect()
    }

    pub fn child_names(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut names = Vec::new();
        for site in &self.sites {
            let layer = &site.layer;
            for &child in &layer.recs[site.prim as usize].children {
                let name = &layer.recs[child as usize].prim.name;
                if seen.insert(name.as_str()) {
                    names.push(name.clone());
                }
            }
        }
        names
    }
}

/// The part of `path` after `prefix`, when `prefix` is `path` or an ancestor.
fn suffix<'a>(path: &'a str, prefix: &str) -> Option<&'a str> {
    let rest = path.strip_prefix(prefix.trim_end_matches('/'))?;
    (rest.is_empty() || rest.starts_with('/') || rest.starts_with('.')).then_some(rest)
}

pub(crate) fn join(path: &str, name: &str) -> String {
    if path == "/" {
        format!("/{name}")
    } else {
        format!("{path}/{name}")
    }
}

// ── Stage ────────────────────────────────────────────────────────────────────

pub(crate) struct Stage {
    source: Source,
    /// Layer stacks, strongest layer first; 0 is the root's.
    stacks: Vec<Vec<Rc<Layer>>>,
    stack_ids: HashMap<String, usize>,
    cache: HashMap<(usize, String), Rc<Composed>>,
    composing: HashSet<(usize, String)>,
    layers: usize,
    bytes: u64,
    pub warnings: BTreeSet<String>,
}

impl Stage {
    /// A stage whose root layer is `doc`, lying in `dir` below the asset root.
    pub fn new(doc: UsdDoc, dir: Vec<String>, source: Source) -> Result<Self, SolidError> {
        let mut stage = Stage {
            source,
            stacks: Vec::new(),
            stack_ids: HashMap::new(),
            cache: HashMap::new(),
            composing: HashSet::new(),
            layers: 1,
            bytes: 0,
            warnings: BTreeSet::new(),
        };
        let mut stack = Vec::new();
        stage.push_layer(Layer::new(doc, dir), &mut stack, &mut Vec::new())?;
        stage.stacks.push(stack);
        Ok(stage)
    }

    pub fn root_meta(&self) -> &StageMeta {
        &self.stacks[0][0].meta
    }

    pub fn archive(&self) -> Option<&HashMap<String, (String, Vec<u8>)>> {
        match &self.source {
            Source::Archive(a) => Some(a),
            Source::Disk(_) => None,
        }
    }

    /// Appends `layer` and its sublayers to `stack`.
    fn push_layer(
        &mut self,
        layer: Layer,
        stack: &mut Vec<Rc<Layer>>,
        above: &mut Vec<String>,
    ) -> Result<(), SolidError> {
        let layer = Rc::new(layer);
        stack.push(layer.clone());
        for asset in &layer.meta.sub_layers {
            let parts = self.locate(&layer.dir, asset)?;
            let key = parts.join("/");
            if above.contains(&key) || above.len() >= MAX_ARC_DEPTH {
                return Err(err(format!("subLayers cycle through '{asset}'")));
            }
            let sub = self.read_layer(&parts, asset)?;
            above.push(key);
            self.push_layer(sub, stack, above)?;
            above.pop();
        }
        Ok(())
    }

    /// Turns an asset path authored in a layer of folder `dir` into components
    /// below the asset root, refusing anything that leaves it.
    pub fn resolve(&self, dir: &[String], asset: &str) -> Result<Vec<String>, SolidError> {
        let outside = || {
            err(format!(
                "'{asset}' is outside the asset's folder tree; it was not read"
            ))
        };
        let normal = asset.replace('\\', "/");
        let absolute = normal.starts_with('/') || normal.as_bytes().get(1) == Some(&b':');
        let (mut parts, rest) = if absolute {
            // Only an absolute path that lies inside the root is accepted.
            let Source::Disk(Some(root)) = &self.source else {
                return Err(outside());
            };
            let relative = std::path::Path::new(&normal)
                .canonicalize()
                .ok()
                .and_then(|p| {
                    let root = root.canonicalize().ok()?;
                    p.strip_prefix(root)
                        .ok()
                        .map(|r| r.to_string_lossy().replace('\\', "/"))
                })
                .ok_or_else(outside)?;
            (Vec::new(), relative)
        } else {
            (dir.to_vec(), normal)
        };
        for part in rest.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    parts.pop().ok_or_else(outside)?;
                }
                p if p.contains(':') => return Err(outside()),
                p => parts.push(p.to_string()),
            }
        }
        Ok(parts)
    }

    /// The file an asset path means: the path itself, or, when it leads
    /// nowhere (libraries ship files side by side that were authored in a
    /// deeper layout), the file of the same name beside the layer naming it.
    fn locate(&mut self, dir: &[String], asset: &str) -> Result<Vec<String>, SolidError> {
        let authored = self.resolve(dir, asset);
        if let Ok(parts) = &authored {
            if self.holds(parts) {
                return authored;
            }
        }
        let name = asset.rsplit(['/', '\\']).next().unwrap_or_default();
        if !name.is_empty() && name != ".." && !name.contains(':') {
            let mut beside = dir.to_vec();
            beside.push(name.to_string());
            if self.holds(&beside) {
                self.warnings.insert(format!(
                    "'{asset}' was read from the file of that name beside the layer"
                ));
                return Ok(beside);
            }
        }
        // Say it is missing, or why it may not be read. Without a folder the
        // read itself says what is needed.
        authored
    }

    fn holds(&self, parts: &[String]) -> bool {
        match &self.source {
            Source::Archive(entries) => entries.contains_key(&parts.join("/")),
            Source::Disk(None) => false,
            Source::Disk(Some(root)) => {
                let mut path = root.clone();
                path.extend(parts);
                path.is_file()
            }
        }
    }

    fn read_layer(&mut self, parts: &[String], asset: &str) -> Result<Layer, SolidError> {
        self.layers += 1;
        if self.layers > MAX_LAYERS {
            return Err(err(format!("more than {MAX_LAYERS} layers")));
        }
        let name = parts.join("/");
        let missing = || err(format!("referenced file '{asset}' was not found ({name})"));
        let bytes = match &self.source {
            Source::Archive(entries) => entries.get(&name).ok_or_else(missing)?.1.clone(),
            Source::Disk(None) => {
                return Err(err(format!(
                    "the file references '{asset}'; set LoadOptions::base_dir to its folder"
                )))
            }
            Source::Disk(Some(root)) => {
                let root = root.canonicalize().map_err(SolidError::Io)?;
                let mut path = root.clone();
                path.extend(parts);
                // Canonical, so a link cannot lead out of the folder.
                let path = path.canonicalize().map_err(|_| missing())?;
                if !path.starts_with(&root) {
                    return Err(err(format!(
                        "'{asset}' is outside the asset's folder tree; it was not read"
                    )));
                }
                let meta = std::fs::metadata(&path).map_err(SolidError::Io)?;
                if !meta.is_file() || meta.len() > MAX_LAYER_BYTES {
                    return Err(err(format!(
                        "'{asset}' is not a file of at most {} MiB",
                        MAX_LAYER_BYTES >> 20
                    )));
                }
                std::fs::read(&path).map_err(SolidError::Io)?
            }
        };
        self.bytes += bytes.len() as u64;
        if self.bytes > MAX_TOTAL_BYTES {
            return Err(err("referenced layers exceed the total size limit"));
        }
        let doc =
            parse_layer(&bytes).map_err(|e| err(format!("in referenced file '{asset}': {e}")))?;
        let mut dir = parts.to_vec();
        dir.pop();
        Ok(Layer::new(doc, dir))
    }

    fn open_stack(&mut self, dir: &[String], asset: &str) -> Result<usize, SolidError> {
        let parts = self.locate(dir, asset)?;
        let key = parts.join("/");
        if let Some(&id) = self.stack_ids.get(&key) {
            return Ok(id);
        }
        let layer = self.read_layer(&parts, asset)?;
        let mut stack = Vec::new();
        self.push_layer(layer, &mut stack, &mut vec![key.clone()])?;
        self.stacks.push(stack);
        let id = self.stacks.len() - 1;
        self.stack_ids.insert(key, id);
        Ok(id)
    }

    /// The composed prim at `path` in the namespace of layer stack `stack`;
    /// stack 0 is the stage itself.
    pub fn prim(&mut self, stack: usize, path: &str) -> Result<Rc<Composed>, SolidError> {
        self.index(stack, path)
    }

    /// What a relationship points at: its stack, path and composed prim.
    pub fn target(&mut self, target: &Target) -> Result<(usize, String, Rc<Composed>), SolidError> {
        let (stack, path) = match target {
            Target::Stage(path) => (0, path),
            Target::Layer(stack, path) => (*stack, path),
        };
        Ok((stack, path.clone(), self.index(stack, path)?))
    }

    /// The composed prim at `path` in the namespace of layer stack `stack`.
    fn index(&mut self, stack: usize, path: &str) -> Result<Rc<Composed>, SolidError> {
        let key = (stack, path.to_string());
        if let Some(found) = self.cache.get(&key) {
            return Ok(found.clone());
        }
        let mut sites = Vec::new();
        if path == "/" || path.is_empty() {
            for layer in &self.stacks[stack] {
                sites.push(Site {
                    layer: layer.clone(),
                    prim: 0,
                    stack,
                    layer_path: "/".into(),
                    map: None,
                    chain: Rc::default(),
                });
            }
        } else {
            if path.matches('/').count() > MAX_NAMESPACE_DEPTH {
                return Err(err(format!(
                    "prims nest deeper than {MAX_NAMESPACE_DEPTH} levels (a reference cycle?)"
                )));
            }
            if !self.composing.insert(key.clone()) {
                return Err(err(format!("reference cycle at {path}")));
            }
            let (parent, name) = path
                .rsplit_once('/')
                .ok_or_else(|| err(format!("not a prim path: {path}")))?;
            let parent = self.index(stack, if parent.is_empty() { "/" } else { parent })?;
            // Below an instance only what its arcs brought in counts.
            let shallowest = parent
                .sites
                .iter()
                .map(|s| s.chain.len())
                .min()
                .unwrap_or(0);
            let instance =
                parent.instanceable() && parent.sites.iter().any(|s| s.chain.len() > shallowest);
            let mut seen = HashSet::new();
            for site in &parent.sites {
                if instance && site.chain.len() == shallowest {
                    continue;
                }
                if seen.insert((site.stack, site.layer_path.clone())) {
                    let child = join(&site.layer_path, name);
                    self.expand(
                        site.stack,
                        &child,
                        site.map.clone(),
                        site.chain.clone(),
                        path,
                        &mut sites,
                    )?;
                }
            }
            self.composing.remove(&key);
        }
        if self.cache.len() >= MAX_PRIMS {
            return Err(err(format!("more than {MAX_PRIMS} prims")));
        }
        let composed = Rc::new(Composed { sites });
        self.cache.insert(key, composed.clone());
        Ok(composed)
    }

    /// Adds the sites of `layer_path` in `stack`, and of the arcs they author,
    /// to the composed prim at `path`.
    fn expand(
        &mut self,
        stack: usize,
        layer_path: &str,
        map: Option<Rc<(String, String)>>,
        chain: Rc<Vec<(usize, String)>>,
        path: &str,
        out: &mut Vec<Site>,
    ) -> Result<(), SolidError> {
        let layer_path: Rc<str> = layer_path.into();
        let locals: Vec<(Rc<Layer>, u32)> = self.stacks[stack]
            .iter()
            .filter_map(|l| l.find(&layer_path).map(|p| (l.clone(), p)))
            .collect();
        if locals.is_empty() {
            return Ok(());
        }
        for (layer, prim) in &locals {
            out.push(Site {
                layer: layer.clone(),
                prim: *prim,
                stack,
                layer_path: layer_path.clone(),
                map: map.clone(),
                chain: chain.clone(),
            });
        }
        if out.len() > MAX_SITES {
            return Err(err(format!("{path} has more than {MAX_SITES} opinions")));
        }

        // List edits apply weakest layer first. Each arc keeps the folder of
        // the layer that wrote it, which its asset path is relative to.
        let mut inherits: Vec<String> = Vec::new();
        let mut arcs: [Vec<(Reference, Vec<String>)>; 2] = Default::default();
        for (layer, prim) in locals.iter().rev() {
            let meta = &layer.recs[*prim as usize].prim.composition;
            apply(&meta.inherits, &mut inherits, |p| p.clone(), |a, b| a == b);
            for (list, op) in arcs.iter_mut().zip([&meta.references, &meta.payloads]) {
                apply(
                    op,
                    list,
                    |r| (r.clone(), layer.dir.clone()),
                    |a, b| a.0 == b.0,
                );
            }
        }

        let mut follow: Vec<(usize, String, bool)> = Vec::new();
        for class in inherits {
            follow.push((stack, class, true));
        }
        for (reference, dir) in arcs.into_iter().flatten() {
            let target = if reference.asset.is_empty() {
                stack
            } else {
                self.open_stack(&dir, &reference.asset)?
            };
            let mut prim_path = reference.prim_path;
            if prim_path.is_empty() {
                let default = self.stacks[target][0].meta.default_prim.clone();
                prim_path = default.filter(|d| !d.is_empty()).ok_or_else(|| {
                    err(format!(
                        "'{}' names no prim and has no defaultPrim",
                        reference.asset
                    ))
                })?;
            }
            if !prim_path.starts_with('/') {
                prim_path.insert(0, '/');
            }
            follow.push((target, prim_path, false));
        }

        for (target, target_path, inherit) in follow {
            let cycle = chain.iter().any(|(s, p)| *s == target && *p == target_path)
                || (target == stack && suffix(&layer_path, &target_path).is_some());
            if cycle {
                return Err(err(format!("reference cycle at {path} -> {target_path}")));
            }
            if chain.len() >= MAX_ARC_DEPTH {
                return Err(err(format!(
                    "references nest deeper than {MAX_ARC_DEPTH} at {path}"
                )));
            }
            let mut through = (*chain).clone();
            through.push((target, target_path.clone()));
            if inherit {
                // A class is in this stack; a missing one is not an error.
                let map = Some(Rc::new((target_path.clone(), path.to_string())));
                self.expand(target, &target_path, map, Rc::new(through), path, out)?;
                continue;
            }
            let found = self.index(target, &target_path)?;
            if !found.exists() {
                return Err(err(format!(
                    "{path} references {target_path}, which does not exist"
                )));
            }
            for site in &found.sites {
                let map = match &site.map {
                    None => Some(Rc::new((target_path.clone(), path.to_string()))),
                    Some(m) => Some(match suffix(&m.1, &target_path) {
                        Some(rest) => Rc::new((m.0.clone(), format!("{path}{rest}"))),
                        None => m.clone(),
                    }),
                };
                let mut chain = through.clone();
                chain.extend(site.chain.iter().cloned());
                if chain.len() > MAX_ARC_DEPTH {
                    return Err(err(format!(
                        "references nest deeper than {MAX_ARC_DEPTH} at {path}"
                    )));
                }
                out.push(Site {
                    map,
                    chain: Rc::new(chain),
                    ..site.clone()
                });
            }
            if out.len() > MAX_SITES {
                return Err(err(format!("{path} has more than {MAX_SITES} opinions")));
            }
        }
        Ok(())
    }
}

/// Applies one layer's list edit on top of the weaker layers' result.
fn apply<T: Clone + PartialEq, U>(
    op: &ListOp<T>,
    list: &mut Vec<U>,
    make: impl Fn(&T) -> U,
    same: impl Fn(&U, &U) -> bool,
) {
    if op.is_empty() {
        return;
    }
    if let Some(explicit) = &op.explicit {
        *list = explicit.iter().map(&make).collect();
    }
    for item in &op.deleted {
        let item = make(item);
        list.retain(|x| !same(x, &item));
    }
    let front: Vec<U> = op.prepended.iter().map(&make).collect();
    let back: Vec<U> = op.appended.iter().map(&make).collect();
    list.retain(|x| !front.iter().chain(&back).any(|y| same(x, y)));
    list.splice(0..0, front);
    list.extend(back);
}

/// Parses a referenced layer by its content.
fn parse_layer(bytes: &[u8]) -> Result<UsdDoc, SolidError> {
    if bytes.starts_with(b"PXR-USDC") {
        crate::usdc::read(bytes)
    } else if bytes.starts_with(b"PK\x03\x04") {
        Err(SolidError::unsupported("a referenced USDZ archive"))
    } else {
        let text = std::str::from_utf8(bytes).map_err(|_| err("not valid UTF-8"))?;
        crate::parser::parse(text)
    }
}
