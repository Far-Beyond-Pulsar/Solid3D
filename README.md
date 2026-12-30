# Solid3D


<p align="center">
<img width="300" height="300" alt="Solid3D" src="https://github.com/user-attachments/assets/cbdbabd4-4c71-4c94-b9d1-cf5dcbaaed63" />
</p>

A **generic 3D model loading and saving library** for Rust — designed on the
same split as `serde` / `serde_json`:

| | Serialisation | 3D models |
|---|---|---|
| **Core** | `serde` | `solid-rs` |
| **Format** | `serde_json`, `serde_yaml` … | `solid-fbx`, `solid-obj` … |

`solid-rs` defines the scene IR, the `Loader`/`Saver` traits, and the format
`Registry`. Format crates implement those traits for a specific file format and
are pulled in à-la-carte.

---

## Crate Ecosystem

| Crate | Status | Description |
|---|---|---|
| [`solid-rs`](crates/solid-rs) | ✅ stable | Core scene types, traits, registry |
| [`solid-fbx`](crates/solid-fbx) | ✅ stable | Autodesk FBX binary + ASCII loader/saver; cameras, lights, vertex colours, skinning, animation |
| [`solid-obj`](crates/solid-obj) | ✅ stable | Wavefront OBJ / MTL loader + saver; smoothing groups; PBR MTL extensions |
| [`solid-gltf`](crates/solid-gltf) | ✅ stable | glTF 2.0 JSON + GLB load + save; skinning; animation; KHR_lights_punctual |
| [`solid-stl`](crates/solid-stl) | ✅ stable | STL binary + ASCII load + save; smooth normals; VisCAM vertex colours |
| [`solid-ply`](crates/solid-ply) | ✅ stable | PLY ASCII + binary LE/BE load; ASCII + binary LE/BE save; double precision; point clouds; multi-UV; tangents |
| [`solid-blend`](crates/solid-blend) | ✅ stable | Blender `.blend` load + save via headless Blender bridge |
| [`solid-x`](crates/solid-x) | ✅ stable | Legacy DirectX `.x` ASCII load + save |
| [`solid-unreal`](crates/solid-unreal) | ✅ stable | Unreal Engine `.uasset` / `.umap` loader; cooked `UStaticMesh` (positions, normals, UVs), `UTexture2D` (mip data), `UMaterial` (PBR), `UWorld`/`ULevel` actor graph, BSP brush geometry |
| [`solid-mdl`](crates/solid-mdl) | ✅ stable | Quake MDL binary load + save; 8-bit indexed textures with Quake palette; 162 precomputed anorms; vertex decompression |
| [`solid-native`](crates/solid-native) | ✅ stable | Solid Native document format; `.slda` ASCII + `.sldb` binary load/save; self-describing, lossless container: meshes, skeletons, skeletal meshes, materials, textures, animations, cameras, lights |
| `solid-usd` | 🔜 planned | OpenUSD / USDA / USDC loader + saver |

---

## Quick Start

Add the core crate plus whichever format crates you need:

```toml
[dependencies]
solid-rs     = "0.1"
solid-fbx    = "0.1"   # Autodesk FBX
solid-obj    = "0.1"   # Wavefront OBJ
solid-gltf   = "0.1"   # glTF 2.0 / GLB
solid-stl    = "0.1"   # Stereolithography STL
solid-ply    = "0.1"   # Stanford PLY
solid-blend  = "0.1"   # Blender .blend
solid-x      = "0.1"   # DirectX .x
solid-mdl    = "0.1"   # Quake MDL
solid-native = "0.1"   # Solid Native .slda (ASCII) / .sldb (binary)
solid-unreal = "0.1"   # Unreal Engine .uasset / .umap
```

### Load a file

```rust
use solid_rs::prelude::*;
use solid_rs::registry::Registry;
use solid_fbx::FbxLoader;

fn main() -> solid_rs::Result<()> {
    let mut registry = Registry::new();
    registry.register_loader(FbxLoader);

    let scene = registry.load_file("model.fbx")?;
    println!("Loaded {} mesh(es), {} material(s)",
        scene.meshes.len(),
        scene.materials.len());
    Ok(())
}
```

### Save a file

```rust
use solid_rs::prelude::*;
use solid_rs::registry::Registry;
use solid_obj::{ObjLoader, ObjSaver};

fn main() -> solid_rs::Result<()> {
    let mut registry = Registry::new();
    registry.register_loader(ObjLoader);
    registry.register_saver(ObjSaver);

    let scene = registry.load_file("input.obj")?;
    registry.save_file(&scene, "output.obj")?;
    Ok(())
}
```

### Convert between formats

```rust
use solid_rs::prelude::*;
use solid_rs::registry::Registry;
use solid_fbx::FbxLoader;
use solid_obj::ObjSaver;

fn main() -> solid_rs::Result<()> {
    let mut registry = Registry::new();
    registry.register_loader(FbxLoader);
    registry.register_saver(ObjSaver);

    let opts = LoadOptions { triangulate: true, ..Default::default() };
    let scene = registry.load_file_with_options("scene.fbx", &opts)?;
    registry.save_file(&scene, "scene.obj")?;
    Ok(())
}
```

A ready-to-run conversion example lives in
[`examples/fbx-to-obj`](examples/fbx-to-obj/README.md):

```bash
cargo run -p fbx-to-obj -- input.fbx output.obj
```

---

## Architecture

```
┌────────────────────────────────────────────────────┐
│                     solid-rs                       │
│                                                    │
│  Scene ── Node ── Mesh ── Material ── Texture      │
│  Camera ── Light ── Animation ── Skin              │
│                                                    │
│  trait Loader   trait Saver   Registry             │
│  SceneBuilder   LoadOptions   SaveOptions          │
└──────────────────────┬─────────────────────────────┘
                       │  implements
       ┌───────────────┼───────────────────┐
       ▼               ▼                   ▼
   solid-fbx       solid-obj          solid-gltf
    solid-stl       solid-ply          solid-blend
    solid-x         solid-mdl          solid-usd
    solid-native                                  …
```

### Scene IR

The intermediate representation is a **flat, index-based scene graph** —
similar in spirit to glTF's document model:

```
Scene
 ├── nodes:     Vec<Node>          (parent refs by NodeId index)
 ├── meshes:    Vec<Mesh>          (Mesh.primitives: Vec<Primitive>)
 ├── materials: Vec<Material>      (PBR metallic-roughness)
 ├── textures:  Vec<Texture>       (URI or embedded bytes)
 ├── images:    Vec<Image>
 ├── cameras:   Vec<Camera>
 ├── lights:    Vec<Light>
 ├── animations:Vec<Animation>
 └── skins:     Vec<Skin>
```

Every cross-reference is an integer index, keeping `Scene` fully `Clone`-able
without `Arc` or reference cycles.

### Traits

```rust
// dyn-compatible — usable as Arc<dyn Loader>
pub trait Loader: Send + Sync {
    fn format_info(&self) -> &'static FormatInfo;
    fn load(&self, reader: &mut dyn ReadSeek, options: &LoadOptions)
        -> Result<Scene>;
}

pub trait Saver: Send + Sync {
    fn format_info(&self) -> &'static FormatInfo;
    fn save(&self, scene: &Scene, writer: &mut dyn Write, options: &SaveOptions)
        -> Result<()>;
}
```

Both traits are **dyn-compatible** — format drivers can be stored in the
registry as boxed trait objects and dispatched at runtime by file extension or
MIME type.

---

## Format Details

Every supported format has its full feature table below in a collapsed section.
Use the summary line to find the format you need, then expand it for the
per-feature load/save breakdown.

Legend: ✅ supported · ⚠️ partial · ❌ not supported · — not applicable to this format

### At a glance

| Format | Load | Save | Notes |
|---|---|---|---|
| FBX (binary) | ✅ | ✅ | 6.1–7.4 load; 7.4 binary save via `FbxSaver::save_binary()` |
| FBX (ASCII) | ✅ | ✅ | 7.4; cameras, lights, vertex colours, tangents, skinning, animation |
| OBJ / MTL | ✅ | ✅ | N-gon fan triangulation; smoothing groups; PBR MTL |
| glTF 2.0 JSON | ✅ | ✅ | Skinning, animation, KHR_lights_punctual, sparse accessors |
| GLB | ✅ | ✅ | Binary glTF; `GltfSaver::save_glb()` |
| STL binary | ✅ | ✅ | Vertex dedup; smooth normals; VisCAM vertex colours |
| STL ASCII | ✅ | ✅ | `StlSaver::save_ascii()` |
| PLY ASCII | ✅ | ✅ | N-gon fan triangulation; point clouds; multi-UV; tangents |
| PLY binary LE | ✅ | ✅ | `PlySaver::save_binary_le()` / `save_with_precision()` |
| PLY binary BE | ✅ | ✅ | `PlySaver::save_binary_be()` |
| Blender `.blend` | ✅ | ✅ | Via headless Blender conversion bridge and temporary GLB |
| DirectX `.x` (ASCII) | ✅ | ✅ | `xof ....txt ....` flavor |
| Quake MDL | ✅ | ✅ | 8-bit indexed textures; Quake palette; 162 anorms; frame-by-frame animation |
| Solid Native ASCII | ✅ | ✅ | `.slda`; self-describing, lossless, git-friendly |
| Solid Native Binary | ✅ | ✅ | `.sldb`; same schema as ASCII, compact & fast |

---

<details>
<summary><strong>Unreal Engine — <code>.uasset</code> / <code>.umap</code></strong> · <code>solid-unreal</code> · extensions <code>.uasset</code>, <code>.umap</code> · MIME <code>application/x-ue-package</code> — cooked &amp; uncooked packages; UStaticMesh, UTexture2D, UMaterial, UWorld/ULevel, BSP</summary>

| Feature | Load | Notes |
|---------|------|-------|
| **Encoding** | | |
| UE4 packages (4.10–4.27) | ✅ | Via [`uasset`](https://github.com/Far-Beyond-Pulsar/UASSET) |
| UE5 packages (5.0–5.6) | ✅ | |
| Cooked (shipping) packages | ✅ | Baked `FStaticMeshRenderData` |
| Uncooked (editor) packages | ⚠️ | Only BSP geometry; pre-cook for meshes |
| **Package structure** | | |
| Name table (ANSI / wide / hashed) | ✅ | |
| Import / export tables | ✅ | |
| Object properties (tagged format) | ✅ | Version-aware GUID handling (UE4.20+) |
| **Geometry** | | |
| Cooked `UStaticMesh` (positions, normals, tangents, UVs, colors) | ✅ | Full `FStaticMeshRenderData` via CUE4Parse reference |
| `FStaticMeshSection` (per-section materials) | ✅ | `NumTriangles`, first index, vertex ranges |
| BSP brushes (`CubeBuilder`) | ✅ | Inline vertex extraction |
| Skeletal meshes | ❌ | |
| **Materials** | | |
| `UMaterial` / `UMaterialInstanceConstant` | ✅ | Scalar, vector, texture parameter → PBR mapping |
| `TextureParameterValues` → texture slots | ✅ | Normal, base color, metallic/roughness, emissive, opacity, AO |
| **Textures** | | |
| `UTexture2D` mip extraction | ✅ | `FTexturePlatformData` with bulk data |
| **Scene graph** | | |
| `UWorld` / `ULevel` actors | ✅ | Actor transforms, RootComponent hierarchy |
| `StaticMeshComponent` / `SkeletalMeshComponent` | ✅ | Mesh references with placement transforms |
| `SceneComponent` (RelativeLocation, Rotation, Scale3D) | ✅ | Full TRS → Mat4 conversion |

</details>

---

<details>
<summary><strong>FBX — Autodesk Filmbox</strong> · <code>solid-fbx</code> · extensions <code>.fbx</code> · MIME <code>model/fbx</code> — binary + ASCII; geometry, PBR materials, textures, lights, cameras, skinning, animation</summary>

| Feature | Load | Save | Notes |
|---|---|---|---|
| **Encoding** | | | |
| Binary FBX | ✅ | ✅ | v6.1–v7.7 load (32+64-bit offsets); v7.4 binary save via `FbxSaver::save_binary()` |
| ASCII FBX | ✅ | ✅ | v7.4 format |
| **Geometry** | | | |
| Positions | ✅ | ✅ | |
| Normals (`ByPolygonVertex` / `ByVertex` / `ByControlPoint`) | ✅ | ✅ | |
| UV coordinates (multi-channel) | ✅ | ✅ | V-axis flipped on load/save |
| Vertex colours (`LayerElementColor`, multi-channel) | ✅ | ✅ | Direct + IndexToDirect |
| Tangents (`LayerElementTangent`) | ✅ | ✅ | xyz + w component |
| N-gon triangulation (`PolygonVertexIndex`) | ✅ | ✅ | Fan method |
| Per-polygon material (`LayerElementMaterial`) | ✅ | ✅ | `AllSame` + `ByPolygon` |
| **Scene graph** | | | |
| Node hierarchy (parent / child) | ✅ | ✅ | Topological sort handles arbitrary depth |
| Local TRS transforms | ✅ | ✅ | Euler → Quat on load; Quat → Euler XYZ on save |
| **Materials** | | | |
| Diffuse colour | ✅ | ✅ | |
| Emissive colour + factor | ✅ | ✅ | |
| Roughness (from `Shininess`) | ✅ | ✅ | `sqrt(2/(Ns+2))` conversion |
| Metallic (from `ReflectionFactor`) | ✅ | ✅ | |
| Alpha / opacity | ✅ | ✅ | `TransparencyFactor` / `Opacity` |
| **Textures** | | | |
| Diffuse texture | ✅ | ✅ | Filename / URI |
| Normal map | ✅ | ✅ | |
| Emissive / roughness textures | ❌ | ❌ | |
| **Lights** | | | |
| Point light | ✅ | ✅ | Colour, intensity, range |
| Directional light | ✅ | ✅ | |
| Spot light | ✅ | ✅ | Inner + outer cone angle |
| Area light | ✅ | ✅ | `AreaSize` property |
| **Cameras** | | | |
| Perspective camera | ✅ | ✅ | FOV, near/far planes |
| Orthographic camera | ✅ | ✅ | `OrthoZoom` / `CameraProjectionType` |
| **Skinning** | | | |
| Vertex weights (up to 4 influences) | ✅ | ✅ | Top-4 normalised |
| Inverse bind-pose matrices | ✅ | ✅ | From `TransformLink` |
| **Animation** | | | |
| Translation / rotation / scale keyframes | ✅ | ✅ | Linear interpolation |
| Euler rotation → quaternion conversion | ✅ | ✅ | XYZ order |
| Multi-track animation stacks | ✅ | ✅ | One `Animation` per `AnimationStack` |
| Blend shapes and the animation of their weights | ✅ | ❌ | `BlendShape` deformers; of in-between shapes only the last |

</details>

---

<details>
<summary><strong>OBJ — Wavefront</strong> · <code>solid-obj</code> · extensions <code>.obj</code>, <code>.mtl</code> · MIME <code>model/obj</code> — geometry, smoothing groups, MTL materials incl. PBR extensions</summary>

| Feature | Load | Save | Notes |
|---|---|---|---|
| **Geometry** | | | |
| Positions (`v`) | ✅ | ✅ | |
| Normals (`vn`) | ✅ | ✅ | |
| UV coordinates (`vt`) | ✅ | ✅ | |
| Triangles (`f 1 2 3`) | ✅ | ✅ | |
| Quads & N-gons | ✅ | — | Fan-triangulated on load |
| Negative (relative) indices | ✅ | — | |
| **Groups** | | | |
| Object groups (`o`) | ✅ | ✅ | One mesh per object |
| Named groups (`g`) | ✅ | ✅ | One primitive per group |
| Smoothing groups (`s`) | ✅ | ✅ | Smooth normals computed per-group on load; `s` directives emitted on save |
| **Materials (MTL)** | | | |
| External `.mtl` file | ✅ | ✅ | Resolved from `LoadOptions::base_dir` |
| Embedded MTL block | — | ✅ | Written inline in `.obj` |
| Diffuse colour (`Kd`) | ✅ | ✅ | |
| Specular colour (`Ks`) | ✅ | ✅ | → `metallic_factor` |
| Emissive colour (`Ke`) | ✅ | ✅ | |
| Shininess (`Ns`) | ✅ | ✅ | → `roughness_factor` |
| Opacity (`d` / `Tr`) | ✅ | ✅ | |
| Diffuse texture (`map_Kd`) | ✅ | ✅ | |
| Normal map (`map_Bump` / `bump`) | ✅ | ✅ | |
| PBR roughness (`Pr` / `map_Pr`) | ✅ | ✅ | PBR MTL extension |
| PBR metallic (`Pm` / `map_Pm`) | ✅ | ✅ | PBR MTL extension |
| Emissive texture (`map_Ke`) | ✅ | ✅ | |
| Normal map PBR (`norm`) | ✅ | ✅ | PBR MTL extension |
| Alpha mode save | ✅ | ✅ | OPAQUE/MASK/BLEND → `d` value |
| **Scene graph** | | | |
| Node hierarchy | — | — | OBJ has no hierarchy |
| Transforms | — | — | |
| Cameras / lights / skinning / animation | — | — | |

</details>

---

<details>
<summary><strong>glTF 2.0 — Khronos</strong> · <code>solid-gltf</code> · extensions <code>.gltf</code>, <code>.glb</code> · MIME <code>model/gltf+json</code>, <code>model/gltf-binary</code> — JSON + GLB; PBR materials, skinning, animation, morph targets, KHR_lights_punctual</summary>

| Feature | Load | Save | Notes |
|---|---|---|---|
| **Encoding** | | | |
| JSON (`.gltf`) | ✅ | ✅ | |
| Binary GLB | ✅ | ✅ | `GltfSaver::save_glb()` |
| External buffer URIs | ✅ | — | Resolved from `base_dir` |
| Base64 data URIs | ✅ | ✅ | Embedded in JSON |
| **Geometry** | | | |
| Positions (`POSITION`) | ✅ | ✅ | |
| Normals (`NORMAL`) | ✅ | ✅ | |
| Tangents (`TANGENT`) | ✅ | ✅ | |
| UV channels (`TEXCOORD_0`–`7`) | ✅ | ✅ | Up to 8 channels |
| Vertex colours (`COLOR_0`) | ✅ | ✅ | |
| Accessor types: FLOAT / U8 / U16 / U32 | ✅ | ✅ | Normalised reads |
| Sparse accessors | ✅ | — | Index + value override on load |
| **Scene graph** | | | |
| Node hierarchy | ✅ | ✅ | |
| TRS transforms | ✅ | ✅ | |
| Matrix transforms | ✅ | — | Decomposed on load |
| **Materials (PBR metallic-roughness)** | | | |
| Base colour factor + texture | ✅ | ✅ | |
| Metallic / roughness factor + texture | ✅ | ✅ | |
| Normal map (+ scale) | ✅ | ✅ | |
| Occlusion map (+ strength) | ✅ | ✅ | |
| Emissive factor + texture | ✅ | ✅ | |
| Alpha modes (OPAQUE / MASK / BLEND) | ✅ | ✅ | |
| Double-sided flag | ✅ | ✅ | |
| **Cameras** | | | |
| Perspective | ✅ | ✅ | |
| Orthographic | ✅ | ✅ | |
| **Skinning** | | | |
| Joints + weights (`JOINTS_0`, `WEIGHTS_0`) | ✅ | ✅ | |
| Inverse bind matrices | ✅ | ✅ | |
| **Animation** | | | |
| Translation / rotation / scale samplers | ✅ | ✅ | |
| LINEAR / STEP / CUBICSPLINE | ✅ | ✅ | |
| Morph targets and the animation of their weights | ✅ | ✅ | POSITION/NORMAL/TANGENT deltas, `targetNames`, mesh and node weights |
| **Lighting** | | | |
| Cameras attached to nodes | ✅ | ✅ | |
| `KHR_lights_punctual` (point / spot / directional) | ✅ | ✅ | |

</details>

---

<details>
<summary><strong>STL — Stereolithography</strong> · <code>solid-stl</code> · extensions <code>.stl</code> · MIME <code>model/stl</code>, <code>application/sla</code> — binary + ASCII; smooth normals, VisCAM vertex colours</summary>

| Feature | Load | Save | Notes |
|---|---|---|---|
| **Encoding** | | | |
| Binary STL | ✅ | ✅ | Default save format |
| ASCII STL | ✅ | ✅ | `StlSaver::save_ascii()` |
| Auto-detect binary vs ASCII | ✅ | — | Triangle-count checksum method |
| **Geometry** | | | |
| Positions | ✅ | ✅ | |
| Face normals | ✅ | ✅ | Stored per-triangle; recomputed on save |
| Vertex deduplication | ✅ | — | `HashMap<[u32;3], u32>` bit-cast dedup |
| Vertex normals | ✅ | ✅ | Area-weighted smooth normals computed per smoothing group on load; recomputed on save |
| Vertex colours (VisCAM RGB555) | ✅ | ✅ | Bit 15 colour-valid flag; 5-bit R/G/B channels |
| UV / tangents | — | — | Not supported by format |
| **Scene graph** | | | |
| Scene name (from `solid <name>`) | ✅ | ✅ | ASCII only |
| Node hierarchy / transforms | — | — | Not supported by format |
| Materials / textures | — | — | Not supported by format |
| Cameras / lights / skinning / animation | — | — | Not supported by format |

</details>

---

<details>
<summary><strong>PLY — Stanford Polygon</strong> · <code>solid-ply</code> · extensions <code>.ply</code> · MIME <code>model/ply</code> — ASCII + binary LE/BE; point clouds, multi-UV, tangents, double precision</summary>

| Feature | Load | Save | Notes |
|---|---|---|---|
| **Encoding** | | | |
| ASCII PLY | ✅ | ✅ | |
| Binary little-endian | ✅ | ✅ | `PlySaver::save_binary_le()` / `save_with_precision()` |
| Binary big-endian | ✅ | ✅ | `PlySaver::save_binary_be()` |
| **Property types** | | | |
| `char` / `uchar` (int8 / uint8) | ✅ | ✅ | |
| `short` / `ushort` (int16 / uint16) | ✅ | — | |
| `int` / `uint` (int32 / uint32) | ✅ | ✅ | |
| `float` (float32) | ✅ | ✅ | |
| `double` (float64) | ✅ | ✅ | `save_with_precision(scene, w, true)` |
| List properties | ✅ | ✅ | `property list uchar uint vertex_indices` |
| **Geometry** | | | |
| Positions (`x`, `y`, `z`) | ✅ | ✅ | |
| Normals (`nx`, `ny`, `nz`) | ✅ | ✅ | Written only if present |
| Tangents (`tx`, `ty`, `tz`, `tw`) | ✅ | ✅ | Written only if present |
| UV channels 0–7 (`s`/`t` … `s7`/`t7`) | ✅ | ✅ | Per-channel presence detection |
| Vertex colours (`red`, `green`, `blue`, `alpha`) | ✅ | ✅ | `uchar` 0–255 ↔ float 0–1 |
| Triangles | ✅ | ✅ | |
| N-gon fan triangulation | ✅ | — | |
| Point clouds (no faces) | ✅ | ✅ | No `element face` section emitted |
| **Scene graph** | | | |
| Node hierarchy / transforms | — | — | Not supported by format |
| Materials / textures | — | — | Not supported by format |
| Cameras / lights / skinning / animation | — | — | Not supported by format |

</details>

---

<details>
<summary><strong>MDL — Quake Model</strong> · <code>solid-mdl</code> · extensions <code>.mdl</code> · MIME <code>model/mdl</code> · spec: <a href="https://book.leveldesignbook.com/appendix/resources/formats/mdl">Quake MDL format</a> — 8-bit indexed textures, 162 anorms, frame-by-frame animation</summary>

| Feature | Load | Save | Notes |
|---|---|---|---|
| **Encoding** | | | |
| Binary MDL | ✅ | ✅ | Little-endian; magic `IDPO`, version 6 |
| **Geometry** | | | |
| Vertex positions (u8 compressed) | ✅ | ✅ | `v_real = scale * v_byte + translate` |
| Vertex normals (162 anorms table) | ✅ | ✅ | Quake's 162 precomputed normal vectors |
| Triangles | ✅ | ✅ | `facesfront` / backface flag |
| UV coordinates | ✅ | ✅ | `onseam` handling for front/back texture split |
| **Textures** | | | |
| 8-bit indexed skins | ✅ | — | Converted to RGBA via Quake palette (256 colours) |
| Group skins (animated textures) | ✅ | — | First frame used |
| Colour 255 transparency | ✅ | — | Index 255 → alpha 0 |
| Embedded PNG in scene | ✅ | — | Skin converted to PNG for scene IR |
| **Scene graph** | | | |
| Single mesh per model | ✅ | ✅ | MDL has no hierarchy |
| **Animation** | | | |
| Frame-by-frame animation | ⚠️ | — | First frame loaded; all frames in extension data |
| Group frames | ⚠️ | — | First sub-frame used |
| **Saving** | | | |
| Bounding box quantisation | — | ✅ | Scale/translate computed from mesh bounds |
| Normal quantisation | — | ✅ | Closest anorm via dot-product search |
| No skin output | — | ✅ | `num_skins = 0` (texture lossy) |

</details>

---

<details>
<summary><strong>Solid Native — <code>.slda</code> / <code>.sldb</code></strong> · <code>solid-native</code> · extensions <code>.slda</code>, <code>.sldb</code> · MIME <code>text/x-slda</code>, <code>application/x-sldb</code> — self-describing, lossless document container; one shared schema, two encodings</summary>

| Feature | Load | Save | Notes |
|---|---|---|---|
| **Encoding** | | | |
| ASCII (`.slda`) | ✅ | ✅ | `SldaLoader` / `SldaSaver`; magic `SLDA `; human-readable, diff- & git-friendly |
| Binary (`.sldb`) | ✅ | ✅ | `SldbLoader` / `SldbSaver`; magic `SLDB`; compact, fast read/write |
| Shared document schema | ✅ | ✅ | One `DocNode` tree serialised by both encoders — identical data either way |
| **Prims** | | | |
| `mesh` | ✅ | ✅ | Vertex buffer + indexed primitives + morph targets |
| `skeleton` | ✅ | ✅ | Bone hierarchy (local transforms) + inverse bind matrices |
| `skeletal_mesh` | ✅ | ✅ | Mesh skinned to a `skeleton` prim by bone name |
| `material` | ✅ | ✅ | PBR material, texture slots bound by prim ID |
| `texture` | ✅ | ✅ | Image (URI or embedded bytes) + sampler state |
| `animation` | ✅ | ✅ | Keyframe channels bound to a skeleton / mesh prim |
| `camera` | ✅ | ✅ | Perspective or orthographic projection |
| `light` | ✅ | ✅ | Directional / point / spot / area |
| `scene` | ✅ | ✅ | Complete `solid-rs` scene graph |
| **Properties & references** | | | |
| Per-document `props` table | ✅ | ✅ | Top-level key/value metadata |
| Per-prim `props` table | ✅ | ✅ | Bool, Int, Float, String, Vec2/3/4, Bytes, arrays, nested maps |
| Prim cross-references | ✅ | ✅ | Stable string IDs (material→texture, skeletal_mesh→skeleton, animation→target, …) |
| **Round-trip** | | | |
| Full-fidelity document API | ✅ | ✅ | `SolidDocument` ↔ tree; lossless |
| Registry path via `Scene` | ✅ | ✅ | `load_file` / `save_file` through the standard `Loader` / `Saver` traits |

</details>

---

## Building

```bash
# Build everything
cargo build --workspace

# Run the full test suite (~350 tests)
cargo test --workspace

# Run the FBX → OBJ converter example
cargo run -p fbx-to-obj -- input.fbx output.obj
```

---

## Implementing a Format Crate

See the step-by-step guides in [`docs/`](docs/):

| Document | Topic |
|---|---|
| [`getting-started.md`](docs/getting-started.md) | Workspace setup, first load |
| [`implementing-a-loader.md`](docs/implementing-a-loader.md) | Writing a `Loader` |
| [`implementing-a-saver.md`](docs/implementing-a-saver.md) | Writing a `Saver` |
| [`traits-reference.md`](docs/traits-reference.md) | Full trait API reference |
| [`scene-graph.md`](docs/scene-graph.md) | Scene IR deep-dive |
| [`geometry.md`](docs/geometry.md) | Vertex, Primitive, Mesh |
| [`format-registry.md`](docs/format-registry.md) | Registry & dispatch |
| [`error-handling.md`](docs/error-handling.md) | `SolidError` & `Result` |
| [`architecture.md`](docs/architecture.md) | Design decisions |

Minimal loader skeleton:

```rust
use solid_rs::prelude::*;
use solid_rs::traits::{Loader, ReadSeek};

pub static MY_FORMAT: FormatInfo = FormatInfo {
    name:         "My Format",
    id:           "my-format",
    extensions:   &["mfmt"],
    mime_types:   &["model/x-my-format"],
    can_load:     true,
    can_save:     false,
    spec_version: None,
};

pub struct MyLoader;

impl Loader for MyLoader {
    fn format_info(&self) -> &'static FormatInfo { &MY_FORMAT }

    fn load(&self, reader: &mut dyn ReadSeek, _opts: &LoadOptions)
        -> Result<Scene>
    {
        let mut builder = solid_rs::builder::SceneBuilder::new();
        // … parse reader, call builder methods …
        Ok(builder.build())
    }
}
```

---

## License

MIT — see [`LICENSE`](LICENSE).
