//! `.cube` text parsing: headers, keywords, data and failure reporting.
use super::*;

fn error(input: &str) -> String {
    parse_cube(input.as_bytes()).unwrap_err().to_string()
}

#[test]
fn parses_headers_titles_domains_and_keyword_case() {
    let body = identity_text(2);
    let parse = |header: &str| parse_cube(format!("{header}{body}").as_bytes()).unwrap();
    assert_eq!(parse("").size(), 2);
    for (header, title) in [
        ("", ""),
        ("# note\nTitle \"Warm # look\"\n", "Warm"),
        ("TITLE \"Warm Film\"\n", "Warm Film"),
        ("title   Plain Name  \n", "Plain Name"),
    ] {
        assert_eq!(parse(header).title(), title, "{header:?}");
    }
    for (header, domain) in [
        ("", ([0.0; 3], [1.0; 3])),
        (
            "domain_min -0.5\t0 0\nDOMAIN_MAX 2  1.5 1\n",
            ([-0.5, 0.0, 0.0], [2.0, 1.5, 1.0]),
        ),
        ("LUT_3D_INPUT_RANGE 0.0 4\n", ([0.0; 3], [4.0; 3])),
    ] {
        let lut = parse(header);
        assert_eq!((lut.domain_min(), lut.domain_max()), domain, "{header:?}");
    }
}

#[test]
fn input_range_conflicts_with_explicit_domains_and_repeats() {
    let body = identity_text(2);
    for header in [
        "DOMAIN_MIN 0 0 0\nLUT_3D_INPUT_RANGE 0 1\n",
        "LUT_3D_INPUT_RANGE 0 1\nDOMAIN_MAX 1 1 1\n",
        "LUT_3D_INPUT_RANGE 0 1\nDOMAIN_MIN 0 0 0\n",
    ] {
        let message = error(&format!("{header}{body}"));
        assert!(
            message.contains("line 2") && message.contains("INPUT_RANGE"),
            "{message}"
        );
    }
    let message = error(&format!(
        "LUT_3D_INPUT_RANGE 0 1\nLUT_3D_INPUT_RANGE 0 1\n{body}"
    ));
    assert!(message.contains("line 2: duplicate"), "{message}");
}

#[test]
fn line_endings_bom_comments_and_blank_lines() {
    let lf = identity_text(2);
    let reference = parse_cube(lf.as_bytes()).unwrap();
    let crlf = lf.replace('\n', "\r\n");
    assert_eq!(parse_cube(crlf.as_bytes()).unwrap(), reference);
    let mixed = lf.replacen('\n', "\r\n", 3);
    assert_eq!(parse_cube(mixed.as_bytes()).unwrap(), reference);
    let mut bom = b"\xEF\xBB\xBF".to_vec();
    bom.extend_from_slice(lf.as_bytes());
    assert_eq!(parse_cube(&bom).unwrap(), reference);
    let commented = format!("# header\n\n   \n{}", lf.replace('\n', " # trailing\n\n"));
    assert_eq!(parse_cube(commented.as_bytes()).unwrap(), reference);
    assert_eq!(parse_cube(lf.trim_end().as_bytes()).unwrap(), reference);
}

#[test]
fn rejects_lone_carriage_returns_and_control_characters() {
    let mac = identity_text(2).replace('\n', "\r");
    assert!(error(&mac).contains("line 1: line endings not supported"));
    let mid = format!("LUT_3D_SIZE 2\n0 0\r0\n{}", "0 0 0\n".repeat(8));
    assert!(error(&mid).contains("line 2: line endings"));
    assert!(error("LUT_3D_SIZE 2\u{0}\n").contains("line 1: unexpected control"));
    assert!(error("LUT_3D_SIZE 2\n0 0 \u{7} 0\n").contains("line 2: unexpected control"));
    // Comments are ignored, whatever they contain.
    let commented = format!("# \u{0}\u{7}\n{}", identity_text(2));
    assert!(parse_cube(commented.as_bytes()).is_ok());
}

#[test]
fn titles_are_sanitized_and_latin1_degrades() {
    let body = identity_text(2);
    let tabbed = format!("TITLE \"a\tb\"\n{body}");
    assert_eq!(parse_cube(tabbed.as_bytes()).unwrap().title(), "ab");
    let controlled = format!("TITLE \"a\u{7}b\"\n{body}");
    assert!(error(&controlled).contains("line 1: unexpected control"));
    let long = format!("TITLE \"{}\"\n{body}", "x".repeat(400));
    assert_eq!(
        parse_cube(long.as_bytes()).unwrap().title().chars().count(),
        128
    );
    let mut latin1 = b"TITLE \"Caf\xE9\"\n".to_vec();
    latin1.extend_from_slice(body.as_bytes());
    assert_eq!(parse_cube(&latin1).unwrap().title(), "Caf\u{FFFD}");
}

#[test]
fn rejects_unsupported_and_misplaced_keywords() {
    let body = identity_text(2);
    for name in [
        "LUT_1D_INPUT_RANGE",
        "LUT_IN_VIDEO_RANGE",
        "LUT_OUT_VIDEO_RANGE",
        "FOO",
    ] {
        let message = error(&format!("{name} 0 1\n{body}"));
        assert_eq!(message, format!("unsupported keyword {name} on line 1"));
    }
    let long = "K".repeat(100);
    let message = error(&format!("{long} 1\n{body}"));
    assert_eq!(
        message,
        format!("unsupported keyword {} on line 1", "K".repeat(32))
    );
    for (input, expected) in [
        (format!("LUT_1D_SIZE 4\n{body}"), "1D and combined"),
        (format!("{body}LUT_1D_SIZE 4\n"), "1D and combined"),
        (
            "TITLE a\nTITLE b\nLUT_3D_SIZE 2\n".into(),
            "line 2: duplicate keyword TITLE",
        ),
        (
            format!("{body}\nLUT_3D_SIZE 2\n"),
            "line 11: header keyword",
        ),
        (format!("{body}TITLE late\n"), "after data"),
        (
            "DOMAIN_MIN 0 0\nLUT_3D_SIZE 2\n".into(),
            "line 1: DOMAIN_MIN needs exactly 3",
        ),
        (
            "DOMAIN_MIN 0 0 0\nDOMAIN_MIN 0 0 0\n".into(),
            "line 2: duplicate",
        ),
    ] {
        let message = error(&input);
        assert!(message.contains(expected), "{message:?} lacks {expected:?}");
    }
}

#[test]
fn rejects_missing_duplicate_and_bad_sizes() {
    assert_eq!(error(""), "missing LUT_3D_SIZE before the data");
    assert_eq!(error("0 0 0\n"), "missing LUT_3D_SIZE before the data");
    assert!(error("LUT_3D_SIZE 2\nLUT_3D_SIZE 2\n").contains("line 2: duplicate"));
    for size in [
        "0",
        "1",
        "66",
        "1000",
        "-2",
        "two",
        "2.0",
        "",
        "99999999999999999999",
        "0x10",
    ] {
        let message = error(&format!("LUT_3D_SIZE {size}\n"));
        assert!(
            message.contains("line 1: LUT_3D_SIZE must be"),
            "{size}: {message}"
        );
    }
    assert!(error("LUT_3D_SIZE 2 3\n").contains("line 1: LUT_3D_SIZE must be"));
}

#[test]
fn rejects_short_long_and_malformed_data() {
    let body = identity_text(2);
    let short = body.lines().take(8).collect::<Vec<_>>().join("\n");
    assert_eq!(error(&short), "expected 8 data rows, found 7");
    assert_eq!(error("LUT_3D_SIZE 2\n"), "expected 8 data rows, found 0");
    let long = format!("{body}0 0 0\n");
    assert_eq!(error(&long), "extra data after line 9");
    let two = body.replacen("1 0 0", "1 0", 1);
    assert!(error(&two).contains("line 3: data row needs exactly 3 values"));
    let four = body.replacen("1 0 0", "1 0 0 0", 1);
    assert!(error(&four).contains("line 3: data row needs exactly 3 values"));
    for token in [
        "nan", "NaN", "inf", "-inf", "infinity", "0x10", "1e999", "--1", "1,5", "abc",
    ] {
        let bad = body.replacen("1 0 0", &format!("{token} 0 0"), 1);
        let message = error(&bad);
        assert!(message.contains("line 3"), "{token}: {message}");
    }
    let big = body.replacen("1 0 0", "8.5 0 0", 1);
    assert!(error(&big).contains("value out of range on line 3"));
    let negative = body.replacen("1 0 0", "-8.5 0 0", 1);
    assert!(error(&negative).contains("value out of range on line 3"));
    let edge = body.replacen("1 0 0", "8 -8 1e1", 1);
    assert!(error(&edge).contains("value out of range on line 3"));
    let ok = body.replacen("1 0 0", "8 -8 +.5", 1);
    assert!(parse_cube(ok.as_bytes()).is_ok());
}

#[test]
fn rejects_bad_domains_with_the_keyword_line() {
    let body = identity_text(2);
    for domain in [
        "DOMAIN_MAX 0 1 1",
        "DOMAIN_MAX 1 1 -1",
        "DOMAIN_MIN 1 0 0",
        "DOMAIN_MAX 0.0000001 1 1",
    ] {
        let message = error(&format!("# c\n{domain}\n{body}"));
        assert!(
            message.contains("line 2: domain must be"),
            "{domain}: {message}"
        );
    }
    assert!(error(&format!("DOMAIN_MAX 9 1 1\n{body}")).contains("value out of range on line 1"));
    assert!(error(&format!("DOMAIN_MIN nan 0 0\n{body}")).contains("line 1: invalid number"));
    assert!(
        error("LUT_3D_SIZE 2\nDOMAIN_MIN 0 0 0\nDOMAIN_MAX 0 1 1\n").contains("line 3: domain")
    );
}

#[test]
fn rejects_long_lines_and_oversized_files() {
    let body = identity_text(2);
    let message = error(&format!("# {}\n{body}", "x".repeat(1100)));
    assert!(message.contains("line 1: line is longer than 1024"));
    assert!(parse_cube(format!("# {}\n{body}", "x".repeat(1000)).as_bytes()).is_ok());
    let big = vec![b'#'; MAX_CUBE_BYTES + 1];
    assert!(parse_cube(&big).unwrap_err().to_string().contains("24 MiB"));
}

#[test]
fn data_order_is_red_fastest() {
    let n = 4;
    let lut = parse_cube(text(n, |r, g, b| [r as f32, g as f32, b as f32]).as_bytes()).unwrap();
    for (r, g, b) in [(1, 0, 0), (0, 2, 0), (0, 0, 3), (3, 1, 2), (2, 3, 1)] {
        assert_eq!(lut.node([r, g, b]), [r as f32, g as f32, b as f32]);
        let index = 3 * (r + n * (g + n * b));
        assert_eq!(lut.texels()[index], f16::from_f32(r as f32).to_bits());
    }
}

#[test]
fn values_are_stored_as_f16_rounded_to_nearest_even() {
    let body = identity_text(2).replacen("1 0 0", "0.1 0.30000001 1.0004", 1);
    let lut = parse_cube(body.as_bytes()).unwrap();
    let rounded = [0.1, 0.3].map(|v| f16::from_f32(v).to_f32());
    let [r, g, b] = lut.node([1, 0, 0]);
    assert_eq!([r, g, b], [rounded[0], rounded[1], 1.0]);
    assert_ne!(r, 0.1);
    assert!((r - 0.1).abs() < 5e-5, "{r}");
}

#[test]
fn parser_never_panics_on_truncation_or_mutation() {
    let valid = format!("TITLE \"t\"\nDOMAIN_MAX 1 1 1\n{}", identity_text(3));
    let bytes = valid.as_bytes();
    for end in 0..=bytes.len() {
        let _ = parse_cube(&bytes[..end]);
    }
    let mut rng = Rng(0x1234_5678_9abc_def1);
    for _ in 0..10_000 {
        let mut copy = bytes.to_vec();
        for _ in 0..=(rng.next() % 4) {
            let at = (rng.next() as usize) % copy.len();
            copy[at] = rng.next() as u8;
        }
        let _ = parse_cube(&copy);
    }
}
