//! USD family loader — dispatches USDA (text), USDC (binary Crate), and USDZ (ZIP).

use std::io::{Cursor, Read};
use std::path::PathBuf;

use solid_rs::{
    scene::scene::Scene,
    traits::{FormatInfo, LoadOptions, Loader, ReadSeek},
    SolidError,
};

use crate::compose::{Source, Stage};
use crate::{import, parser, usdc, usdz, USD_FORMAT};

pub struct UsdLoader;

impl Loader for UsdLoader {
    /// USD-specific import options, extending the common set. Fields not yet
    /// honoured by the loader are ignored (per the `LoadOptions` contract) and
    /// may be consumed by the host during conversion.
    #[cfg(feature = "configurator")]
    fn options_schema(&self) -> solid_rs::configurator::OptionsSchema {
        use solid_rs::configurator::{OptionField, OptionsSchema};
        OptionsSchema::base_load_options()
            .with(OptionField::choice(
                "up_axis",
                "Up axis",
                "Stage up-axis to assume when not declared (converted to engine Y-up).",
                "Y",
                &["Y", "Z"],
            ))
            .with(OptionField::bool(
                "import_materials",
                "Import materials",
                "Import USD material bindings if present.",
                true,
            ))
    }

    fn format_info(&self) -> &'static FormatInfo {
        &USD_FORMAT
    }

    fn detect(&self, reader: &mut dyn Read) -> f32 {
        let mut buf = [0u8; 10];
        let n = reader.read(&mut buf).unwrap_or(0);
        let s = &buf[..n];
        if s.starts_with(b"#usda ") {
            return 0.95;
        }
        if s.starts_with(b"PXR-USDC") {
            return 0.90;
        }
        if s.starts_with(b"PK\x03\x04") {
            return 0.85;
        } // USDZ
        0.0
    }

    fn needs_base_dir(&self) -> bool {
        true
    }

    fn load(&self, reader: &mut dyn ReadSeek, options: &LoadOptions) -> Result<Scene, SolidError> {
        let mut data = Vec::new();
        reader.read_to_end(&mut data).map_err(SolidError::Io)?;

        // --- USDZ ZIP container ---
        if data.starts_with(b"PK\x03\x04") {
            let file = usdz::read(Cursor::new(&data))?;
            let stage = Stage::new(file.doc, file.root_dir, Source::Archive(file.assets))?;
            return import::stage_to_scene(stage);
        }

        // --- USDC binary or USDA text ---
        let doc = if data.starts_with(b"PXR-USDC") {
            usdc::read(&data)?
        } else {
            let src = std::str::from_utf8(&data)
                .map_err(|e| SolidError::parse(format!("USD file is not valid UTF-8: {e}")))?;
            parser::parse(src)?
        };
        drop(data);

        // Referenced layers are read from below the file's folder.
        let base = options.base_dir.as_ref().map(|d| {
            if d.as_os_str().is_empty() {
                PathBuf::from(".")
            } else {
                d.clone()
            }
        });
        let stage = Stage::new(doc, Vec::new(), Source::Disk(base))?;
        import::stage_to_scene(stage)
    }
}
