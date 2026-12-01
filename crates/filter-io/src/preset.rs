//! Bounded, validated preset imports and atomic file publication.
use anyhow::{Context, Result, ensure};
use filter_core::preset::{MAX_PRESET_BYTES, Preset};
use std::{io::Write, path::Path};

pub fn read(path: &Path) -> Result<Preset> {
    let bytes = crate::file::read_regular(
        path,
        "preset",
        MAX_PRESET_BYTES,
        "Preset exceeds the 16 MiB limit",
    )?;
    let json = std::str::from_utf8(&bytes).context("Preset must be UTF-8 JSON")?;
    Preset::from_json(json).context("Invalid preset")
}

/// The caller owns overwrite confirmation. Validation/writing failures leave an
/// existing file untouched; a completed sibling temporary replaces it atomically.
pub fn write(path: &Path, preset: &Preset) -> Result<()> {
    let json = preset.to_json().context("Invalid preset")?;
    // Pretty printing and programmatic payloads can exceed the import limit.
    ensure!(
        json.len() <= MAX_PRESET_BYTES,
        "Preset exceeds the 16 MiB limit"
    );
    crate::file::publish(
        path,
        "preset",
        || false,
        |file| {
            file.write_all(json.as_bytes())
                .context("Could not write preset")
        },
    )
}

#[cfg(test)]
#[path = "../tests/unit/preset_tests.rs"]
mod tests;
