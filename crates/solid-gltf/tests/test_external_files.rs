//! Which files a `.gltf` may name: its buffers and images.

use solid_gltf::GltfLoader;
use solid_rs::prelude::*;
use solid_rs::scene::texture::ImageSource;
use std::io::Cursor;
use std::path::{Path, PathBuf};

/// A folder with `model/inside.bin` and, beside `model`, `outside.bin`.
fn folder(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("solid_gltf_{name}_{}", std::process::id()));
    let model = root.join("model");
    std::fs::create_dir_all(model.join("data")).unwrap();
    std::fs::write(model.join("inside.bin"), [0; 4]).unwrap();
    std::fs::write(model.join("data/deeper.bin"), [0; 4]).unwrap();
    std::fs::write(root.join("outside.bin"), [0; 4]).unwrap();
    root
}

fn load(json: serde_json::Value, model: &Path) -> solid_rs::Result<Scene> {
    let options = LoadOptions {
        base_dir: Some(model.to_path_buf()),
        ..LoadOptions::default()
    };
    GltfLoader.load(&mut Cursor::new(json.to_string().into_bytes()), &options)
}

fn buffer(uri: &str, model: &Path) -> solid_rs::Result<Scene> {
    let json = serde_json::json!({
        "asset": {"version": "2.0"},
        "buffers": [{"uri": uri, "byteLength": 4}],
    });
    load(json, model)
}

#[test]
fn a_buffer_is_a_file_in_the_folder_of_the_model() {
    let root = folder("buffers");
    let model = root.join("model");
    for uri in ["inside.bin", "./inside.bin", "data/deeper.bin"] {
        assert!(buffer(uri, &model).is_ok(), "{uri}");
    }
    let absolute = root.join("outside.bin");
    let absolute = absolute.to_str().unwrap();
    for uri in [
        absolute,
        "../outside.bin",
        "data/../../outside.bin",
        "..\\outside.bin",
        "C:/outside.bin",
        "C:outside.bin",
        "\\\\host\\share\\outside.bin",
        "//host/share/outside.bin",
        "file:///outside.bin",
        "",
    ] {
        let error = buffer(uri, &model).expect_err(uri).to_string();
        assert!(error.contains("folder of the model"), "{uri}: {error}");
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_image_is_named_relative_to_the_model() {
    let image = |uri: &str| {
        let json = serde_json::json!({
            "asset": {"version": "2.0"}, "images": [{"uri": uri}],
        });
        match &load(json, Path::new("model")).unwrap().images[0].source {
            ImageSource::Uri(uri) => uri.clone(),
            other => panic!("{other:?}"),
        }
    };
    // Many models keep their textures beside their folder.
    for uri in ["a.png", "tex/a.png", "../textures/a b.png"] {
        assert_eq!(image(uri), uri);
    }
    // Of a place on another computer the name is left: hosts look for that
    // near the model.
    for uri in [
        "/home/me/a.png",
        "C:\\work\\a.png",
        "C:/work/a.png",
        "\\\\host\\share\\a.png",
        "//host/share/a.png",
        "file:///home/me/a.png",
    ] {
        assert_eq!(image(uri), "a.png", "{uri}");
    }
}
