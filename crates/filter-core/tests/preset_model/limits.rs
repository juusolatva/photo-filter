//! Size limits and strict parsing of preset input.
use super::*;

#[test]
fn stack_limits_apply_to_import_append_replace_and_edit_deserialization() {
    let mut preset = Preset::from_json(FUTURE_NODE).unwrap();
    let node = preset.patch.custom_stack.as_ref().unwrap()[0].clone();
    preset.patch.custom_stack = Some(vec![node.clone(); MAX_STACK_NODES]);
    let mut edit = EditState::default();
    preset.apply_to(&mut edit, &Sections::ALL).unwrap();
    assert_eq!(edit.custom_stack.len(), MAX_STACK_NODES);
    let saved = preset.to_json().unwrap();
    Preset::from_json(&saved).unwrap();
    let before = edit.clone();
    let append = PresetPatch {
        custom_stack: Some(vec![node.clone()]),
        custom_stack_mode: StackMode::Append,
        ..Default::default()
    };
    assert!(edit.apply(&append, &Sections::ALL).is_err());
    assert_eq!(edit, before);
    // Replacing a full stack with a short one remains legal.
    let replace = PresetPatch {
        custom_stack: Some(vec![node.clone()]),
        ..Default::default()
    };
    edit.apply(&replace, &Sections::ALL).unwrap();
    assert_eq!(edit.custom_stack.len(), 1);
    preset
        .patch
        .custom_stack
        .as_mut()
        .unwrap()
        .push(node.clone());
    assert!(preset.to_json().is_err());
    let mut raw: Value = serde_json::from_str(&saved).unwrap();
    let extra = raw["patch"]["custom_stack"][0].clone();
    raw["patch"]["custom_stack"]
        .as_array_mut()
        .unwrap()
        .push(extra);
    assert!(Preset::from_json(&raw.to_string()).is_err());
    edit.custom_stack = (0..=MAX_STACK_NODES)
        .map(|_| {
            let mut node = node.clone();
            node.id = uuid::Uuid::new_v4();
            node
        })
        .collect();
    assert!(serde_json::from_value::<EditState>(serde_json::to_value(edit).unwrap()).is_err());
}

#[test]
fn stack_byte_limit_stops_repeated_appends_of_a_large_opaque_node() {
    let mut preset = Preset::from_json(FUTURE_NODE).unwrap();
    preset.patch.custom_stack_mode = StackMode::Append;
    let nodes = preset.patch.custom_stack.as_mut().unwrap();
    nodes.truncate(1);
    let FilterOp::Unknown(raw) = &mut nodes[0].op else {
        panic!("fixture node should be opaque");
    };
    raw["payload"] = json!("x".repeat(15 << 20));

    let mut edit = EditState::default();
    for _ in 0..4 {
        preset.apply_to(&mut edit, &Sections::ALL).unwrap();
    }
    let before = edit.clone();
    let error = preset.apply_to(&mut edit, &Sections::ALL).unwrap_err();
    assert!(error.to_string().contains("64 MiB"), "{error}");
    assert_eq!(edit, before);

    // Other sections still apply, and replacing the full stack stays legal.
    let no_stack = Sections {
        custom_stack: false,
        ..Sections::ALL
    };
    preset.apply_to(&mut edit, &no_stack).unwrap();
    preset.patch.custom_stack_mode = StackMode::Replace;
    preset.apply_to(&mut edit, &Sections::ALL).unwrap();
    assert_eq!(edit.custom_stack.len(), 1);

    // A single patch over the limit is rejected as well.
    let node = edit.custom_stack[0].clone();
    preset.patch.custom_stack = Some(vec![node; 5]);
    assert!(preset.apply_to(&mut edit, &Sections::ALL).is_err());
    assert!(preset.to_json().is_err());
}

#[test]
fn stack_byte_limit_applies_when_loading_presets_and_edits() {
    // Small JSON values take far more memory than text, so a file well under the
    // input limit can still exceed the stack limit.
    let count = MAX_STACK_BYTES / std::mem::size_of::<Value>() + 1;
    let dense = Value::Array(vec![json!(0); count]);

    let mut preset: Value = serde_json::from_str(FUTURE_NODE).unwrap();
    preset["patch"]["custom_stack"][0]["op"]["payload"] = dense.clone();
    let json = preset.to_string();
    assert!(json.len() < MAX_PRESET_BYTES);
    let error = Preset::from_json(&json).unwrap_err();
    assert!(error.to_string().contains("64 MiB"), "{error}");

    let mut edit = EditState::default();
    let small = Preset::from_json(FUTURE_NODE).unwrap();
    small.apply_to(&mut edit, &Sections::ALL).unwrap();
    let mut raw = serde_json::to_value(&edit).unwrap();
    serde_json::from_value::<EditState>(raw.clone()).unwrap();
    raw["custom_stack"][0]["op"]["payload"] = dense;
    let error = serde_json::from_value::<EditState>(raw).unwrap_err();
    assert!(error.to_string().contains("64 MiB"), "{error}");
}

#[test]
fn preset_input_byte_limit_is_checked_before_parsing() {
    let mut at_limit = PARTIAL.to_owned();
    at_limit.extend(std::iter::repeat_n(' ', MAX_PRESET_BYTES - at_limit.len()));
    Preset::from_json(&at_limit).unwrap();
    at_limit.push(' ');
    let error = Preset::from_json(&at_limit).unwrap_err();
    assert!(error.to_string().contains("bytes"));
}

#[test]
fn preset_labels_are_limited_on_load_and_save() {
    let mut preset = Preset::from_json(PARTIAL).unwrap();
    // Characters, not bytes, are counted.
    let longest = "ä".repeat(MAX_LABEL_CHARS);
    preset.name = longest.clone();
    preset.author = longest.clone();
    preset.tags = vec![longest.clone(); MAX_TAGS];
    assert_eq!(
        Preset::from_json(&preset.to_json().unwrap()).unwrap(),
        preset
    );

    let too_long = longest.clone() + "x";
    type Edit<'a> = &'a dyn Fn(&mut Preset);
    let edits: [(&str, Edit); 4] = [
        ("name is longer", &|p| p.name = too_long.clone()),
        ("author is longer", &|p| p.author = too_long.clone()),
        ("tag is longer", &|p| {
            p.tags[MAX_TAGS - 1] = too_long.clone()
        }),
        ("more than 256 tags", &|p| p.tags.push(String::new())),
    ];
    for (expected, edit) in edits {
        let mut invalid = preset.clone();
        edit(&mut invalid);
        // Serialize directly: `to_json` validates too.
        let json = serde_json::to_string(&invalid).unwrap();
        for error in [
            Preset::from_json(&json).unwrap_err(),
            invalid.to_json().unwrap_err(),
        ] {
            assert!(error.to_string().contains(expected), "{error}");
        }
    }
}

#[test]
fn estimated_bytes_count_curves_names_and_opaque_payloads() {
    let neutral = EditState::default();
    let base = neutral.estimated_bytes();
    assert!(base >= std::mem::size_of::<EditState>());

    let mut curved = neutral.clone();
    curved.curves.red.0 = (0..1024)
        .map(|i| [i as f32 / 1023.0, i as f32 / 1023.0])
        .collect();
    assert_eq!(curved.estimated_bytes(), base + 1022 * 8);

    let preset = Preset::from_json(FUTURE_NODE).unwrap();
    let mut node = preset.patch.custom_stack.as_ref().unwrap()[0].clone();
    let FilterOp::Unknown(raw) = &mut node.op else {
        panic!("fixture node should be opaque");
    };
    raw["payload"] = json!("x".repeat(1 << 20));
    node.name = "n".repeat(100);
    let mut stacked = neutral.clone();
    stacked.custom_stack.push(node);
    let extra = stacked.estimated_bytes() - base;
    assert!(extra > (1 << 20) + 100, "{extra}");
    assert!(extra < (1 << 20) + 4096, "{extra}");

    // Deep values built in memory are walked without recursion.
    const DEPTH: usize = 100_000;
    let mut deep = json!(null);
    for _ in 0..DEPTH {
        deep = Value::Array(vec![deep]);
    }
    let FilterOp::Unknown(raw) = &mut stacked.custom_stack[0].op else {
        unreachable!();
    };
    // `json!` would serialize (and recurse into) an interpolated value.
    *raw = Value::Object(serde_json::Map::from_iter([
        ("type".to_owned(), json!("Deep")),
        ("value".to_owned(), deep),
    ]));
    assert!(stacked.estimated_bytes() > base + DEPTH * std::mem::size_of::<Value>());
    // Dropping a deeply nested serde_json value recurses, so leak it in the test.
    std::mem::forget(stacked);
}

#[test]
fn curve_y_coordinates_are_limited_for_rendering() {
    for (y, valid) in [
        (-1.0, true),
        (2.0, true),
        (-1.01, false),
        (2.01, false),
        (f32::NAN, false),
    ] {
        let mut edit = EditState::default();
        edit.curves.green.0 = vec![[0.0, 0.0], [0.5, y], [1.0, 1.0]];
        assert_eq!(edit.validate().is_ok(), valid, "{y}");
    }
}

#[test]
fn duplicate_keys_are_rejected_at_any_depth() {
    let duplicated_section = PARTIAL.replacen('{', "{\"name\": \"a\", ", 1);
    assert_ne!(duplicated_section, PARTIAL);
    // Inside an opaque operation, which the typed parse used to collapse.
    let duplicated_opaque = FUTURE_NODE.replacen(
        "\"type\": \"SpectralBloomV7\"",
        "\"type\": \"SpectralBloomV7\", \"type\": \"SpectralBloomV7\"",
        1,
    );
    assert_ne!(duplicated_opaque, FUTURE_NODE);
    for json in [duplicated_section, duplicated_opaque] {
        let error = Preset::from_json(&json).unwrap_err().to_string();
        assert!(error.contains("duplicate key"), "{error}");
    }
    Preset::from_json(PARTIAL).unwrap();
    Preset::from_json(FUTURE_NODE).unwrap();
}
