//! Bounded `.cube` file reads. Parsing itself is pure and lives in `filter_core::lut`.
use anyhow::Result;
use filter_core::lut::{CubeLut, MAX_CUBE_BYTES, parse_cube};
use std::path::Path;

const TOO_LARGE: &str = "LUT file exceeds the 24 MiB limit";

/// Read and parse a `.cube` file. Only a regular file is opened, never waiting on
/// a pipe, and the read is bounded again after the metadata size check. Errors
/// carry the parser's line numbers but never the path.
pub fn read_cube(path: &Path) -> Result<CubeLut> {
    let bytes = crate::file::read_regular(path, "LUT", MAX_CUBE_BYTES, TOO_LARGE)?;
    Ok(parse_cube(&bytes)?)
}

#[cfg(test)]
#[path = "../tests/unit/lut_tests.rs"]
mod tests;
