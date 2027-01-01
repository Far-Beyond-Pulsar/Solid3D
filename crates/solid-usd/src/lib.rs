//! # solid-usd
//!
//! OpenUSD / USDA loader and saver for [solid-rs](https://crates.io/crates/solid-rs).
//!
//! Provides [`UsdLoader`] and [`UsdSaver`] that can be registered with a
//! `solid_rs::Registry` to add transparent USDA support.
//!
//! ## Supported features
//!
//! | Feature | Load | Save |
//! |---------|------|------|
//! | **Encoding** | | |
//! | USDA (ASCII USD) | ✅ | ✅ |
//! | USDC (binary USD) | ✅ | ❌ |
//! | USDZ (zip container) | ✅ | ❌ |
//! | **Composition** | | |
//! | `references`, `payload`, `subLayers`, `inherits` | ✅ | — |
//! | `PointInstancer`, instanceable prims (shared meshes under nodes) | ✅ | — |
//! | Variant sets, `specializes` | ❌ (warned) | — |
//! | **Geometry** | | |
//! | Positions (`points`) | ✅ | ✅ |
//! | Normals | ✅ | ✅ |
//! | UV coords (`primvars:st`) | ✅ | ✅ |
//! | Vertex colours (`primvars:displayColor`, `displayOpacity`) | ✅ | ❌ |
//! | `doubleSided`, `GeomSubset` materials | ✅ | `doubleSided` |
//! | Fan-triangulation of quads/n-gons | ✅ | — |
//! | **Scene graph** | | |
//! | Xform hierarchy | ✅ | ✅ |
//! | TRS transforms (`xformOp:translate/rotateXYZ/scale`) | ✅ | ✅ |
//! | **Skinning (UsdSkel)** | | |
//! | `Skeleton`, joint weights (four strongest per point), `geomBindTransform` | ✅ | ❌ |
//! | `SkelAnimation` translations, rotations and scales | ✅ | ❌ |
//! | Blend shapes, dual quaternion skinning | ❌ | ❌ |
//! | **Materials** | | |
//! | UsdPreviewSurface (diffuse, metallic, roughness, emissive) | ✅ | ✅ |
//! | Diffuse texture (`UsdUVTexture`) | ✅ | ✅ |
//! | Material binding (`material:binding`) | ✅ | ✅ |
//! | **Cameras** | | |
//! | Perspective | ✅ | — |
//! | Orthographic | ✅ | — |
//! | **Lights** | | |
//! | PointLight / SphereLight | ✅ | — |
//! | DistantLight | ✅ | — |
//! | SpotLight | ✅ | — |
//! | **Stage metadata** | | |
//! | `upAxis`, `metersPerUnit`, `defaultPrim` | ✅ | ✅ |
//!
//! ## Referenced files
//!
//! Referenced layers are read relative to the layer that names them, from
//! inside the folder of the loaded file (`LoadOptions::base_dir`, which
//! `Registry::load_file` fills in). A path that leaves that folder, a missing
//! file and a reference cycle are errors. Unsupported features are listed in
//! `scene.metadata.extra["usd.warnings"]`.
//!
//! ## Quick start
//!
//! ```rust,no_run
//! use solid_rs::registry::Registry;
//! use solid_usd::{UsdLoader, UsdSaver};
//!
//! let mut registry = Registry::new();
//! registry.register_loader(UsdLoader);
//! registry.register_saver(UsdSaver);
//!
//! let scene = registry.load_file("model.usda").unwrap();
//! println!("Loaded {} meshes", scene.meshes.len());
//!
//! registry.save_file(&scene, "out.usda").unwrap();
//! ```

pub(crate) mod compose;
pub(crate) mod convert;
pub mod document;
pub(crate) mod import;
pub(crate) mod lexer;
pub mod loader;
pub(crate) mod parser;
pub mod saver;
pub(crate) mod skel;
pub(crate) mod usdc;
pub(crate) mod usdz;

pub use loader::UsdLoader;
pub use saver::UsdSaver;

use solid_rs::traits::FormatInfo;

/// Metadata for the USD format (all dialects).
pub static USD_FORMAT: FormatInfo = FormatInfo {
    name: "OpenUSD",
    id: "usd",
    extensions: &["usda", "usdc", "usdz", "usd"],
    mime_types: &["model/vnd.usd", "model/vnd.usdz+zip"],
    can_load: true,
    can_save: true,
    spec_version: Some("1.0"),
};
