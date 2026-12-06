//! Embedded (zlib + base64) lattices and their preset serialization.
use super::*;

fn base64_of(bytes: &[u8]) -> String {
    base64::encode(bytes)
}
fn zlib(raw: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(6));
    encoder.write_all(raw).unwrap();
    encoder.finish().unwrap()
}
fn embed(raw: &[u8]) -> String {
    base64_of(&zlib(raw))
}
fn decode_as(size: usize, data: &str) -> Result<CubeLut, CubeError> {
    CubeLut::from_embedded(LutHeader::unit(size, "t"), EMBED_ENCODING, data)
}
fn message(result: Result<CubeLut, CubeError>) -> String {
    result.unwrap_err().to_string()
}

#[test]
fn base64_matches_the_rfc_4648_vectors() {
    for (plain, encoded) in [
        ("", ""),
        ("f", "Zg=="),
        ("fo", "Zm8="),
        ("foo", "Zm9v"),
        ("foob", "Zm9vYg=="),
        ("fooba", "Zm9vYmE="),
        ("foobar", "Zm9vYmFy"),
    ] {
        assert_eq!(base64::encode(plain.as_bytes()), encoded);
        assert_eq!(base64::decode(encoded).unwrap(), plain.as_bytes());
    }
    let all: Vec<u8> = (0..=255).collect();
    assert_eq!(base64::decode(&base64::encode(&all)).unwrap(), all);
    assert_eq!(base64::encode(&[0xfb, 0xff]), "+/8=");
}

#[test]
fn base64_rejects_malformed_input() {
    for bad in [
        "Zg=",
        "Zg",
        "Zg= =",
        "Zh==",
        "Zm9=",
        "Zg==Zg==",
        "Z-9v",
        "Z_9v",
        "Zm 9v",
        "Zm9v\n",
        "====",
        "Zm9v=",
        "=Zg=",
        "Z===",
        "Zm9\u{e9}",
        " Zm9v",
        "Zm9v ",
    ] {
        assert!(base64::decode(bad).is_none(), "{bad:?}");
    }
}

#[test]
fn embedded_round_trip_restores_the_exact_lattice() {
    for n in [2, 17] {
        let lut = noisy(n);
        let data = lut.to_embedded();
        assert!(data.len().is_multiple_of(4) && data.is_ascii());
        let back = decode_as(n, &data).unwrap();
        assert_eq!(back.texels(), lut.texels());
        assert_eq!(back.hash(), lut.hash());
    }
    let domain = CubeLut::from_embedded(
        LutHeader {
            size: 2,
            title: "x",
            domain: LutDomain {
                min: [-1.0; 3],
                max: [2.0; 3],
            },
        },
        EMBED_ENCODING,
        &identity(2).to_embedded(),
    )
    .unwrap();
    assert_eq!(
        (domain.domain_min(), domain.domain_max(), domain.title()),
        ([-1.0; 3], [2.0; 3], "x")
    );
}

#[test]
fn embedded_headers_are_checked_before_the_data() {
    let junk = "!!!!";
    for size in [0, 1, 66, 1000] {
        assert_eq!(
            message(decode_as(size, junk)),
            CubeError::Size(size).to_string()
        );
    }
    let bad_domain = CubeLut::from_embedded(
        LutHeader {
            size: 2,
            title: "",
            domain: LutDomain {
                min: [0.0; 3],
                max: [0.0; 3],
            },
        },
        EMBED_ENCODING,
        junk,
    );
    assert!(message(bad_domain).contains("domain"));
    let bad_encoding = CubeLut::from_embedded(LutHeader::unit(2, ""), "f16-zlib", junk);
    assert_eq!(message(bad_encoding), "unsupported LUT encoding");
    assert_eq!(message(decode_as(2, junk)), "LUT data is not valid base64");
}

#[test]
fn embedded_data_over_the_size_cap_is_rejected_unread() {
    let raw_len = 17 * 17 * 17 * 6;
    let limit = base64_max(raw_len);
    assert_eq!(limit % 4, 0);
    let at_cap = "A".repeat(limit);
    assert_ne!(
        message(decode_as(17, &at_cap)),
        "LUT data exceeds the size limit"
    );
    let over = "A".repeat(limit + 4);
    assert_eq!(
        message(decode_as(17, &over)),
        "LUT data exceeds the size limit"
    );
    assert!(base64_max(65 * 65 * 65 * 6) < 3 << 20);
}

#[test]
fn a_compression_bomb_cannot_inflate_past_the_declared_size() {
    let zeros = vec![0_u8; 10 << 20];
    let data = embed(&zeros);
    assert!(data.len() <= base64_max(17 * 17 * 17 * 6), "{}", data.len());
    assert_eq!(
        message(decode_as(17, &data)),
        "LUT data is larger than declared"
    );

    struct Endless(usize);
    impl Read for Endless {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            buf.fill(0);
            self.0 += buf.len();
            Ok(buf.len())
        }
    }
    let mut source = Endless(0);
    assert!(read_exact_bounded(&mut source, 100).is_err());
    assert!(source.0 <= 101, "{}", source.0);
}

#[test]
fn embedded_streams_must_match_exactly() {
    let raw_len = 17 * 17 * 17 * 6;
    let lut = noisy(17);
    let compressed = zlib(&shuffle(lut.texels()));
    let mut corrupted = compressed.clone();
    *corrupted.last_mut().unwrap() ^= 0x55;
    let mut trailing = compressed.clone();
    trailing.extend_from_slice(&[0, 1, 2, 3]);
    let truncated = "LUT data is truncated";
    for (what, size, data, expected) in [
        (
            "half",
            17,
            base64_of(&compressed[..compressed.len() / 2]),
            truncated,
        ),
        ("short", 17, embed(&vec![0_u8; raw_len - 2]), truncated),
        ("corrupt", 17, base64_of(&corrupted), "LUT data is corrupt"),
        (
            "trailing",
            17,
            base64_of(&trailing),
            "LUT data has trailing bytes",
        ),
        ("larger size", 65, lut.to_embedded(), truncated),
        ("empty", 17, String::new(), truncated),
    ] {
        assert_eq!(message(decode_as(size, &data)), expected, "{what}");
    }
    assert!(decode_as(17, &base64_of(&compressed)).is_ok());
}

#[test]
fn embedded_values_must_be_finite_and_bounded() {
    for bits in [0x7C00_u16, 0x7E00, 0xFC00, 0x4880] {
        let mut texels = identity(2).texels().to_vec();
        texels[7] = bits;
        let data = embed(&shuffle(&texels));
        assert_eq!(
            message(decode_as(2, &data)),
            CubeError::TexelValue.to_string()
        );
    }
}

#[test]
fn slots_serialize_as_objects_and_reject_unknown_content() {
    use serde_json::{Value, json};
    let none = serde_json::to_value(LutSlot::None).unwrap();
    assert_eq!(none, json!({"kind":"none"}));
    let slot = LutSlot::Cube(Arc::new(noisy(3)));
    let value = serde_json::to_value(&slot).unwrap();
    let fields = (&value["kind"], &value["encoding"], value.get("hash"));
    assert_eq!(fields, (&json!("cube"), &json!(EMBED_ENCODING), None));
    for (value, slot) in [(none, LutSlot::None), (value.clone(), slot)] {
        assert_eq!(serde_json::from_value::<LutSlot>(value).unwrap(), slot);
    }
    let edits: [fn(&mut Value); 5] = [
        |v| v["extra"] = 1.into(),
        |v| v["kind"] = "other".into(),
        |v| v["encoding"] = "raw".into(),
        |v| v["size"] = 4.into(),
        |v| {
            v.as_object_mut().unwrap().remove("data");
        },
    ];
    let broken = edits.map(|edit| {
        let mut broken = value.clone();
        edit(&mut broken);
        broken
    });
    let others = [json!({"kind":"none","x":1}), json!(null)];
    for broken in broken.into_iter().chain(others) {
        let result = serde_json::from_value::<LutSlot>(broken.clone());
        assert!(result.is_err(), "{broken}");
    }
    let mut titled = value;
    titled["title"] = "a\u{7}b".into();
    let loaded: LutSlot = serde_json::from_value(titled).unwrap();
    assert_eq!(loaded.cube().unwrap().title(), "ab");
}
