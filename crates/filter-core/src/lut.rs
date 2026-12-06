//! Cube 3D LUTs: the `.cube` parser, the f16 lattice, the tetrahedral CPU
//! reference and the preset embedding codec. Independent of I/O, GUI and GPU.
//!
//! The lattice stores encoded-sRGB output values as half floats, rounded to
//! nearest even at construction, so the CPU and the GPU interpolate the same f32
//! values. Data order is red fastest, then green, then blue.
use half::f16;
use std::fmt;

mod embed;
mod parse;
mod slot;
#[cfg(test)]
use embed::{base64, base64_max, read_exact_bounded, shuffle};
pub use parse::parse_cube;
pub use slot::LutSlot;

pub const LUT_MIN_SIZE: usize = 2;
pub const LUT_MAX_SIZE: usize = 65;
/// Lattice values and domain bounds satisfy `|v| <= MAX_LUT_VALUE`.
pub const MAX_LUT_VALUE: f32 = 8.0;
pub const MAX_DOMAIN_ABS: f32 = 8.0;
/// Smallest allowed `max - min` per channel.
pub const MIN_DOMAIN_WIDTH: f32 = 1e-6;
pub const MAX_TITLE_CHARS: usize = 128;
/// Larger `.cube` files are rejected unread; a 65^3 file is 8 to 16 MB.
pub const MAX_CUBE_BYTES: usize = 24 * 1024 * 1024;
const MAX_LINE_BYTES: usize = 1024;
/// Preset payload encoding: little-endian f16 bytes shuffled into two planes, zlib, base64.
pub const EMBED_ENCODING: &str = "f16-shuffle-zlib-v1";

/// Why a `.cube` file or an embedded LUT was rejected. Line numbers are 1-based.
/// Messages never echo more than a truncated keyword name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CubeError {
    TooLarge,
    LineEndings {
        line: usize,
    },
    LineTooLong {
        line: usize,
    },
    ControlCharacter {
        line: usize,
    },
    Unsupported1D {
        line: usize,
    },
    UnsupportedKeyword {
        line: usize,
        name: String,
    },
    DuplicateKeyword {
        line: usize,
        name: String,
    },
    HeaderAfterData {
        line: usize,
        name: String,
    },
    RangeConflict {
        line: usize,
    },
    MissingSize,
    BadArguments {
        line: usize,
        name: String,
        count: usize,
    },
    BadSize {
        line: usize,
    },
    BadNumber {
        line: usize,
    },
    ValueOutOfRange {
        line: usize,
    },
    ShortData {
        expected: usize,
        found: usize,
    },
    ExtraData {
        line: usize,
    },
    Size(usize),
    TexelCount {
        expected: usize,
        found: usize,
    },
    TexelValue,
    Domain {
        line: Option<usize>,
    },
    Embedded(&'static str),
}
impl fmt::Display for CubeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => write!(f, "LUT file exceeds the {} MiB limit", MAX_CUBE_BYTES >> 20),
            Self::LineEndings { line } => {
                write!(
                    f,
                    "line {line}: line endings not supported (use LF or CRLF)"
                )
            }
            Self::LineTooLong { line } => {
                write!(f, "line {line}: line is longer than {MAX_LINE_BYTES} bytes")
            }
            Self::ControlCharacter { line } => {
                write!(f, "line {line}: unexpected control character")
            }
            Self::Unsupported1D { line } => write!(
                f,
                "line {line}: 1D and combined 1D+3D .cube files are not supported"
            ),
            Self::UnsupportedKeyword { line, name } => {
                write!(f, "unsupported keyword {name} on line {line}")
            }
            Self::DuplicateKeyword { line, name } => {
                write!(f, "line {line}: duplicate keyword {name}")
            }
            Self::HeaderAfterData { line, name } => {
                write!(f, "line {line}: header keyword {name} after data")
            }
            Self::RangeConflict { line } => write!(
                f,
                "line {line}: LUT_3D_INPUT_RANGE cannot be combined with DOMAIN_MIN or DOMAIN_MAX"
            ),
            Self::MissingSize => f.write_str("missing LUT_3D_SIZE before the data"),
            Self::BadArguments { line, name, count } => {
                write!(f, "line {line}: {name} needs exactly {count} values")
            }
            Self::BadSize { line } => write!(
                f,
                "line {line}: LUT_3D_SIZE must be an integer from {LUT_MIN_SIZE} to {LUT_MAX_SIZE}"
            ),
            Self::BadNumber { line } => write!(f, "line {line}: invalid number"),
            Self::ValueOutOfRange { line } => {
                write!(
                    f,
                    "value out of range on line {line} (limit +-{MAX_LUT_VALUE})"
                )
            }
            Self::ShortData { expected, found } => {
                write!(f, "expected {expected} data rows, found {found}")
            }
            Self::ExtraData { line } => write!(f, "extra data after line {line}"),
            Self::Size(n) => {
                write!(f, "LUT size {n} is outside {LUT_MIN_SIZE}..={LUT_MAX_SIZE}")
            }
            Self::TexelCount { expected, found } => {
                write!(f, "LUT has {found} values, expected {expected}")
            }
            Self::TexelValue => write!(f, "LUT values must be finite and within +-{MAX_LUT_VALUE}"),
            Self::Domain { line: Some(line) } => write!(
                f,
                "line {line}: domain must be finite, within +-{MAX_DOMAIN_ABS} and wider than {MIN_DOMAIN_WIDTH}"
            ),
            Self::Domain { line: None } => write!(
                f,
                "LUT domain must be finite, within +-{MAX_DOMAIN_ABS} and wider than {MIN_DOMAIN_WIDTH}"
            ),
            Self::Embedded(message) => f.write_str(message),
        }
    }
}
impl std::error::Error for CubeError {}

/// An immutable, validated LUT. Fields are private: it is created only by
/// [`CubeLut::new`], [`parse_cube`] and [`CubeLut::from_embedded`].
pub struct CubeLut {
    size: u8,
    title: String,
    domain_min: [f32; 3],
    domain_max: [f32; 3],
    /// f16 bits, `3 * N^3` values, red fastest, then green, then blue.
    texels: Box<[u16]>,
    /// FNV-1a 64 of size, domain bit patterns and texels. A dedupe hint only.
    hash: u64,
}
impl fmt::Debug for CubeLut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "CubeLut {{ title: {:?}, size: {}, hash: {:08x} }}",
            self.title,
            self.size,
            self.hash >> 32
        )
    }
}
impl PartialEq for CubeLut {
    fn eq(&self, other: &Self) -> bool {
        self.title == other.title && self.same_lattice(other)
    }
}

/// The input range a LUT maps, per channel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LutDomain {
    pub min: [f32; 3],
    pub max: [f32; 3],
}
impl LutDomain {
    /// `[0, 1]` on every channel, the `.cube` default.
    pub const UNIT: Self = Self {
        min: [0.0; 3],
        max: [1.0; 3],
    };
    /// Finite, within `MAX_DOMAIN_ABS` and at least `MIN_DOMAIN_WIDTH` wide.
    fn is_valid(&self) -> bool {
        (0..3).all(|c| {
            self.min[c].abs() <= MAX_DOMAIN_ABS
                && self.max[c].abs() <= MAX_DOMAIN_ABS
                && self.max[c] - self.min[c] >= MIN_DOMAIN_WIDTH
        })
    }
}

/// The fields of a LUT other than its lattice.
#[derive(Clone, Copy, Debug)]
pub struct LutHeader<'a> {
    /// Lattice edge length N.
    pub size: usize,
    pub title: &'a str,
    pub domain: LutDomain,
}
impl<'a> LutHeader<'a> {
    /// A LUT of edge length `size` over the unit domain.
    pub fn unit(size: usize, title: &'a str) -> Self {
        Self {
            size,
            title,
            domain: LutDomain::UNIT,
        }
    }
    /// Fails for a size or domain out of range.
    fn check(&self) -> Result<(), CubeError> {
        if !(LUT_MIN_SIZE..=LUT_MAX_SIZE).contains(&self.size) {
            return Err(CubeError::Size(self.size));
        }
        if !self.domain.is_valid() {
            return Err(CubeError::Domain { line: None });
        }
        Ok(())
    }
}
fn sanitize_title(title: &str) -> String {
    let kept: String = title
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_TITLE_CHARS)
        .collect();
    kept.trim().to_owned()
}
fn node_count(size: usize) -> usize {
    size * size * size
}
fn fnv1a(size: u8, domain: LutDomain, texels: &[u16]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    let mut feed = |bytes: &[u8]| {
        for byte in bytes {
            hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
        }
    };
    feed(&[size]);
    for v in domain.min.iter().chain(&domain.max) {
        feed(&v.to_bits().to_le_bytes());
    }
    for t in texels {
        feed(&t.to_le_bytes());
    }
    hash
}
/// Tetrahedron traversal order: axes sorted by descending fraction, ties broken
/// x before y before z. Identical to the branch structure in `lut.wgsl`.
fn tetra_order(f: [f32; 3]) -> [usize; 3] {
    if f[0] >= f[1] {
        if f[1] >= f[2] {
            [0, 1, 2]
        } else if f[0] >= f[2] {
            [0, 2, 1]
        } else {
            [2, 0, 1]
        }
    } else if f[0] >= f[2] {
        [1, 0, 2]
    } else if f[1] >= f[2] {
        [1, 2, 0]
    } else {
        [2, 1, 0]
    }
}

impl CubeLut {
    /// Validate and build. `texels` are f16 bits in lattice order.
    pub fn new(header: LutHeader<'_>, texels: Vec<u16>) -> Result<Self, CubeError> {
        header.check()?;
        let LutHeader {
            size,
            title,
            domain,
        } = header;
        let expected = 3 * node_count(size);
        if texels.len() != expected {
            return Err(CubeError::TexelCount {
                expected,
                found: texels.len(),
            });
        }
        if texels.iter().any(|t| {
            let v = f16::from_bits(*t).to_f32();
            !v.is_finite() || v.abs() > MAX_LUT_VALUE
        }) {
            return Err(CubeError::TexelValue);
        }
        let size = size as u8;
        let hash = fnv1a(size, domain, &texels);
        Ok(Self {
            size,
            title: sanitize_title(title),
            domain_min: domain.min,
            domain_max: domain.max,
            texels: texels.into_boxed_slice(),
            hash,
        })
    }
    /// Lattice edge length N.
    pub fn size(&self) -> usize {
        usize::from(self.size)
    }
    pub fn title(&self) -> &str {
        &self.title
    }
    pub fn domain_min(&self) -> [f32; 3] {
        self.domain_min
    }
    pub fn domain_max(&self) -> [f32; 3] {
        self.domain_max
    }
    pub fn domain(&self) -> LutDomain {
        LutDomain {
            min: self.domain_min,
            max: self.domain_max,
        }
    }
    /// f16 bits, `3 * N^3` values, red fastest, then green, then blue.
    pub fn texels(&self) -> &[u16] {
        &self.texels
    }
    /// Dedupe hint (FNV-1a 64); never an integrity or trust value.
    pub fn hash(&self) -> u64 {
        self.hash
    }
    /// Everything except the title is identical. A hash match is always
    /// confirmed with a full texel comparison.
    pub fn same_lattice(&self, other: &Self) -> bool {
        let bits = |v: [f32; 3]| v.map(f32::to_bits);
        self.size == other.size
            && self.hash == other.hash
            && bits(self.domain_min) == bits(other.domain_min)
            && bits(self.domain_max) == bits(other.domain_max)
            && self.texels == other.texels
    }
    /// The lattice value at integer coordinates, converted exactly to f32.
    pub fn node(&self, c: [usize; 3]) -> [f32; 3] {
        let n = self.size();
        let i = 3 * (c[0] + n * (c[1] + n * c[2]));
        std::array::from_fn(|k| f16::from_bits(self.texels[i + k]).to_f32())
    }
    /// Tetrahedral interpolation at `t`, already finite and clamped to `[0, 1]^3`.
    /// The same expression order as `lut_tetra` in `lut.wgsl`; no fused multiply-add.
    pub fn tetra(&self, t: [f32; 3]) -> [f32; 3] {
        let nm1 = f32::from(self.size - 1);
        let p = t.map(|v| v * nm1);
        let top = self.size() - 2;
        let i: [usize; 3] = p.map(|v| (v as usize).min(top));
        let f: [f32; 3] = std::array::from_fn(|k| p[k] - i[k] as f32);
        let mut corner = i;
        let mut previous = self.node(corner);
        let mut v = previous;
        for axis in tetra_order(f) {
            corner[axis] += 1;
            let current = self.node(corner);
            v = std::array::from_fn(|k| v[k] + f[axis] * (current[k] - previous[k]));
            previous = current;
        }
        v
    }
}

/// Exponent-bit test, identical to `any_nonfinite3` in WGSL.
pub(crate) fn any_nonfinite3(v: [f32; 3]) -> bool {
    v.iter().any(|x| x.to_bits() & 0x7f80_0000 == 0x7f80_0000)
}

#[cfg(test)]
#[path = "../tests/unit/lut_tests.rs"]
mod tests;
