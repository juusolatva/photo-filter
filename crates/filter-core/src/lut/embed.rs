//! The preset embedding codec of a LUT: shuffled f16 lattice bytes, zlib and
//! strict base64, and the serde form of [`LutSlot`].
use super::{CubeError, CubeLut, EMBED_ENCODING, LutDomain, LutHeader, LutSlot, node_count};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};
use std::{
    io::{self, Read, Write},
    sync::Arc,
};

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum WireOut<'a> {
    None,
    Cube {
        title: &'a str,
        size: usize,
        domain_min: [f32; 3],
        domain_max: [f32; 3],
        encoding: &'static str,
        data: String,
    },
}
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
enum WireIn {
    None {},
    Cube {
        #[serde(default)]
        title: String,
        size: usize,
        domain_min: [f32; 3],
        domain_max: [f32; 3],
        encoding: String,
        data: String,
    },
}
impl Serialize for LutSlot {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::None => WireOut::None.serialize(serializer),
            Self::Cube(lut) => WireOut::Cube {
                title: &lut.title,
                size: lut.size(),
                domain_min: lut.domain_min,
                domain_max: lut.domain_max,
                encoding: EMBED_ENCODING,
                data: lut.to_embedded(),
            }
            .serialize(serializer),
        }
    }
}
impl<'de> Deserialize<'de> for LutSlot {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match WireIn::deserialize(deserializer)? {
            WireIn::None {} => Ok(Self::None),
            WireIn::Cube {
                title,
                size,
                domain_min,
                domain_max,
                encoding,
                data,
            } => {
                let header = LutHeader {
                    size,
                    title: &title,
                    domain: LutDomain {
                        min: domain_min,
                        max: domain_max,
                    },
                };
                CubeLut::from_embedded(header, &encoding, &data)
            }
            .map(|lut| Self::Cube(Arc::new(lut)))
            .map_err(D::Error::custom),
        }
    }
}

const fn corrupt() -> CubeError {
    CubeError::Embedded("LUT data is corrupt")
}
/// Largest compressed payload accepted for `raw_len` raw bytes.
fn compressed_max(raw_len: usize) -> usize {
    raw_len + raw_len / 1000 + 64
}
pub(in crate::lut) fn base64_max(raw_len: usize) -> usize {
    4 * compressed_max(raw_len).div_ceil(3)
}
/// Read exactly `raw_len` bytes, producing at most `raw_len + 1` before giving up.
pub(in crate::lut) fn read_exact_bounded<R: Read>(
    reader: R,
    raw_len: usize,
) -> Result<Vec<u8>, CubeError> {
    let mut out = Vec::with_capacity(raw_len);
    let limit = raw_len as u64 + 1;
    reader
        .take(limit)
        .read_to_end(&mut out)
        .map_err(|e| match e.kind() {
            io::ErrorKind::UnexpectedEof => CubeError::Embedded("LUT data is truncated"),
            _ => corrupt(),
        })?;
    match out.len().cmp(&raw_len) {
        std::cmp::Ordering::Less => Err(CubeError::Embedded("LUT data is truncated")),
        std::cmp::Ordering::Greater => Err(CubeError::Embedded("LUT data is larger than declared")),
        std::cmp::Ordering::Equal => Ok(out),
    }
}
pub(in crate::lut) fn shuffle(texels: &[u16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(texels.len() * 2);
    out.extend(texels.iter().map(|t| t.to_le_bytes()[0]));
    out.extend(texels.iter().map(|t| t.to_le_bytes()[1]));
    out
}
fn unshuffle(bytes: &[u8]) -> Vec<u16> {
    let (low, high) = bytes.split_at(bytes.len() / 2);
    low.iter()
        .zip(high)
        .map(|(l, h)| u16::from_le_bytes([*l, *h]))
        .collect()
}
impl CubeLut {
    /// The `data` field of the embedded form: shuffled f16 bytes, zlib level 6, base64.
    pub fn to_embedded(&self) -> String {
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(6));
        // Writing to a Vec cannot fail.
        encoder
            .write_all(&shuffle(&self.texels))
            .expect("in-memory zlib write");
        base64::encode(&encoder.finish().expect("in-memory zlib finish"))
    }
    /// Decode an embedded LUT. Header fields are validated before `data` is touched;
    /// every allocation is bounded by `size` whatever the compression ratio.
    pub fn from_embedded(
        header: LutHeader<'_>,
        encoding: &str,
        data: &str,
    ) -> Result<Self, CubeError> {
        header.check()?;
        if encoding != EMBED_ENCODING {
            return Err(CubeError::Embedded("unsupported LUT encoding"));
        }
        let raw_len = node_count(header.size) * 6;
        if data.len() > base64_max(raw_len) {
            return Err(CubeError::Embedded("LUT data exceeds the size limit"));
        }
        let compressed =
            base64::decode(data).ok_or(CubeError::Embedded("LUT data is not valid base64"))?;
        let mut input: &[u8] = &compressed;
        let bytes = read_exact_bounded(flate2::bufread::ZlibDecoder::new(&mut input), raw_len)?;
        if !input.is_empty() {
            return Err(CubeError::Embedded("LUT data has trailing bytes"));
        }
        Self::new(header, unshuffle(&bytes))
    }
}

/// Strict RFC 4648 base64: standard alphabet, mandatory padding, no whitespace,
/// canonical trailing bits.
pub(in crate::lut) mod base64 {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    pub(in crate::lut) fn encode(bytes: &[u8]) -> String {
        let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
        for chunk in bytes.chunks(3) {
            let b = |i: usize| u32::from(chunk.get(i).copied().unwrap_or(0));
            let n = b(0) << 16 | b(1) << 8 | b(2);
            for k in 0..4 {
                if k <= chunk.len() {
                    out.push(char::from(ALPHABET[(n >> (18 - 6 * k) & 63) as usize]));
                } else {
                    out.push('=');
                }
            }
        }
        out
    }
    fn value(c: u8) -> Option<u32> {
        ALPHABET.iter().position(|a| *a == c).map(|v| v as u32)
    }
    pub(in crate::lut) fn decode(text: &str) -> Option<Vec<u8>> {
        let bytes = text.as_bytes();
        if !bytes.len().is_multiple_of(4) {
            return None;
        }
        let groups = bytes.len() / 4;
        let mut out = Vec::with_capacity(groups * 3);
        for (index, chunk) in bytes.as_chunks::<4>().0.iter().enumerate() {
            let pad = if index + 1 == groups {
                chunk.iter().rev().take_while(|c| **c == b'=').count()
            } else {
                0
            };
            if pad > 2 {
                return None;
            }
            let mut n = 0_u32;
            for c in &chunk[..4 - pad] {
                n = n << 6 | value(*c)?;
            }
            n <<= 6 * pad as u32;
            // Unused low bits must be zero, or the encoding is not canonical.
            if n & ((1 << (8 * pad)) - 1) != 0 {
                return None;
            }
            out.extend_from_slice(&n.to_be_bytes()[1..4 - pad]);
        }
        Some(out)
    }
}
