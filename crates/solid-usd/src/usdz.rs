//! USDZ container reader.
//!
//! USDZ is a ZIP archive whose first entry is the *root layer* — a `.usda`
//! or `.usdc` file.  All other entries are assets (textures, etc.) referenced
//! by the USD layer.
//!
//! Reference: <https://openusd.org/release/spec_usdz.html>

use crate::document::UsdDoc;
use solid_rs::SolidError;
use std::collections::HashMap;
use std::io::{Read, Seek};

/// Most bytes an archive may inflate to.
const MAX_INFLATED_BYTES: u64 = 4 << 30;

/// Reads one entry, taking its size from what is left of the archive's limit.
fn inflate(entry: impl Read, left: &mut u64) -> Result<Vec<u8>, SolidError> {
    let mut bytes = Vec::new();
    entry
        .take(*left + 1)
        .read_to_end(&mut bytes)
        .map_err(SolidError::Io)?;
    *left = left.checked_sub(bytes.len() as u64).ok_or_else(|| {
        SolidError::parse(format!(
            "USDZ: inflates past the {} GiB limit",
            MAX_INFLATED_BYTES >> 30
        ))
    })?;
    Ok(bytes)
}

/// A parsed USDZ container: the root layer plus the embedded asset files
/// (textures etc.) that the layer references.
pub struct UsdzFile {
    /// The parsed root layer document.
    pub doc: UsdDoc,
    /// The root layer's folder inside the archive.
    pub root_dir: Vec<String>,
    /// Asset bytes keyed by their normalized path inside the archive
    /// (`(mime_type, data)`).
    pub assets: HashMap<String, (String, Vec<u8>)>,
}

/// Read a USDZ ZIP archive, returning its root layer and embedded assets.
pub fn read<R: Read + Seek>(reader: R) -> Result<UsdzFile, SolidError> {
    let mut archive = zip::ZipArchive::new(reader)
        .map_err(|e| SolidError::parse(format!("USDZ: invalid ZIP: {e}")))?;

    // Find the root layer: the first entry whose name ends with .usda, .usdc, or .usd
    let root_index = {
        let mut root = None;
        for i in 0..archive.len() {
            let f = archive
                .by_index(i)
                .map_err(|e| SolidError::parse(format!("USDZ: invalid ZIP entry: {e}")))?;
            let n = f
                .name()
                .map_err(|e| SolidError::parse(format!("USDZ: invalid entry name: {e}")))?
                .to_ascii_lowercase();
            if n.ends_with(".usda") || n.ends_with(".usdc") || n.ends_with(".usd") {
                root = Some(i);
                break;
            }
        }
        root.ok_or_else(|| SolidError::parse("USDZ: no USD layer found in archive"))?
    };

    let mut left = MAX_INFLATED_BYTES;

    // Read the root layer, then drop the borrow before scanning the rest.
    let (root_name, name, buf) = {
        let mut entry = archive
            .by_index(root_index)
            .map_err(|e| SolidError::parse(format!("USDZ: cannot open root entry: {e}")))?;
        let root_name = entry
            .name()
            .map_err(|e| SolidError::parse(format!("USDZ: invalid root entry name: {e}")))?
            .to_string();
        let name = root_name.to_ascii_lowercase();
        let buf = inflate(&mut entry, &mut left)?;
        (root_name, name, buf)
    };

    // A `.usd` entry may hold either encoding.
    let doc = if !buf.starts_with(b"PXR-USDC") && !name.ends_with(".usdc") {
        let src = std::str::from_utf8(&buf)
            .map_err(|_| SolidError::parse("USDZ root layer is not valid UTF-8"))?;
        crate::parser::parse(src)?
    } else {
        // .usdc binary
        crate::usdc::read(&buf)?
    };

    // Extract every non-root entry as an embedded asset.
    let mut assets: HashMap<String, (String, Vec<u8>)> = HashMap::new();
    for i in 0..archive.len() {
        if i == root_index {
            continue;
        }
        let mut f = archive
            .by_index(i)
            .map_err(|e| SolidError::parse(format!("USDZ: cannot open entry {i}: {e}")))?;
        let raw_name = f
            .name()
            .map_err(|e| SolidError::parse(format!("USDZ: invalid entry name {i}: {e}")))?
            .to_string();
        if raw_name.ends_with('/') {
            continue; // directory entry
        }
        let bytes = inflate(&mut f, &mut left)?;
        assets.insert(
            normalize_asset_path(&raw_name),
            (mime_from_path(&raw_name), bytes),
        );
    }

    let mut root_dir: Vec<String> = normalize_asset_path(&root_name)
        .split('/')
        .map(str::to_string)
        .collect();
    root_dir.pop();

    Ok(UsdzFile {
        doc,
        root_dir,
        assets,
    })
}

/// Normalize a USD asset path so it matches the corresponding ZIP entry name
/// (strip leading `./` and `/`).
pub(crate) fn normalize_asset_path(p: &str) -> String {
    p.trim_start_matches(['/', '.']).to_string()
}

/// Guess the MIME type of an asset from its file extension.
fn mime_from_path(p: &str) -> String {
    let ext = p.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "tga" => "image/x-tga",
        "tiff" | "tif" => "image/tiff",
        "exr" => "image/x-exr",
        _ => "application/octet-stream",
    }
    .to_string()
}
