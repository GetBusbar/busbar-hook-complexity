// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

use crate::config::{Config, MissingConfidence};
use crate::fixture::{conversation, view};
use crate::routing::request;
use busbar_plugin_sdk::typed::hook::View;

const GOOD: &str = r#"{"classifier_model":"classifier","tiers":[{"label":"easy","description":"simple","candidates":["small"]},{"label":"hard","description":"complex","candidates":["large"]}]}"#;

fn refused(settings: &str) -> bool {
    Config::parse(settings.as_bytes()).is_err()
}

fn with(field: &str) -> String {
    GOOD.replacen('{', &format!("{{{field},"), 1)
}

#[test]
fn classification_settings_reject_invalid_thresholds_tiers_and_bounds() {
    for bad in [
        with(r#""min_confidence":-0.1"#),
        with(r#""min_confidence":1.1"#),
        with(r#""min_confidence":"NaN""#),
        with(r#""previous_messages":33"#),
        with(r#""max_input_bytes":65537"#),
        with(r#""max_input_bytes":255"#),
    ] {
        assert!(refused(&bad), "{bad}");
    }
    for (bad, expected) in [
        (
            GOOD.replace(r#""label":"hard""#, r#""label":"easy""#),
            "tiers[1].label must be distinct across tiers",
        ),
        (
            GOOD.replace(r#""description":"simple""#, r#""description":"""#),
            "tiers[0].description must be 1 to 4096 UTF-8 bytes long",
        ),
        (
            GOOD.replace(r#""candidates":["small"]"#, r#""candidates":["small",""]"#),
            "tiers[0].candidates[1] must be 1 to 256 UTF-8 bytes long",
        ),
    ] {
        let Err(reason) = Config::parse(bad.as_bytes()) else {
            panic!("invalid tier settings must be refused");
        };
        assert_eq!(reason, expected);
    }
    assert!(matches!(
        Config::parse(GOOD.as_bytes()).unwrap().0.missing_confidence,
        MissingConfidence::Abstain
    ));
}

#[test]
fn the_input_bound_counts_what_a_request_carries_not_the_candidates() {
    let selectors: Vec<String> = (0..40)
        .map(|n| format!(r#""candidate-number-{n:02}""#))
        .collect();
    let wide = with(r#""max_input_bytes":256"#).replace(
        r#""candidates":["small"]"#,
        &format!(r#""candidates":[{}]"#, selectors.join(",")),
    );
    assert!(wide.len() > 256, "the settings alone are past the bound");
    let (_, tail) = Config::parse(wide.as_bytes()).unwrap();
    assert!(tail.len() <= 256 && !tail.windows(9).any(|w| w == b"candidate"));
    let long = with(r#""max_input_bytes":256"#).replace(
        r#""description":"simple""#,
        &format!(r#""description":"{}""#, "d".repeat(300)),
    );
    assert!(refused(&long));
}

#[test]
fn the_input_bound_reserves_room_for_the_smallest_request() {
    const EXACT: usize = 257;
    let (_, tail) = Config::parse(GOOD.as_bytes()).unwrap();
    let padded = "d".repeat(EXACT - tail.len() - 40);
    let settings = |limit| {
        with(&format!(r#""max_input_bytes":{limit}"#)).replace(
            r#""description":"simple""#,
            &format!(r#""description":"simple{padded}""#),
        )
    };
    let (cfg, tail) = Config::parse(settings(EXACT).as_bytes()).unwrap();
    let document = conversation(&[("user", "x")]);
    let bytes = view(0, true, Some(&document), &[]);
    assert_eq!(
        request(View::new(&bytes), &cfg, &tail).unwrap().len(),
        EXACT
    );

    let Err(reason) = Config::parse(settings(EXACT - 1).as_bytes()) else {
        panic!("settings that leave 39 bytes for messages must be refused");
    };
    assert_eq!(
        reason,
        "max_input_bytes must fit the fixed request metadata and at least 40 bytes of messages"
    );
}

#[test]
fn settings_this_plugin_does_not_know_are_refused_not_ignored() {
    assert!(refused(&with(r#""a_newer_setting":true"#)));
}

#[test]
fn unknown_and_repeated_keys_inside_a_tier_are_refused() {
    let tier =
        r#"{"label":"easy","description":"simple","examples":["hi"],"candidates":["small"]}"#;
    let settings = |key: &str| {
        let extended = tier.replacen('}', &format!(",{key}}}"), 1);
        GOOD.replacen(
            r#"{"label":"easy","description":"simple","candidates":["small"]}"#,
            &extended,
            1,
        )
    };
    let Err(text) = Config::parse(settings(r#""exampels":["hi"]"#).as_bytes()) else {
        panic!("an unknown tier key must be refused");
    };
    assert!(text.contains("unknown field `exampels`"), "{text:?}");
    // Each repeats a key with the valid value it already has, so only the repetition can refuse it.
    for repeated in [
        r#""label":"easy""#,
        r#""description":"simple""#,
        r#""examples":["hi"]"#,
        r#""candidates":["small"]"#,
    ] {
        assert!(tier.contains(repeated), "{repeated}");
        assert!(refused(&settings(repeated)), "{repeated}");
    }
    let unrepeated = GOOD.replacen(
        r#"{"label":"easy","description":"simple","candidates":["small"]}"#,
        tier,
        1,
    );
    assert!(!refused(&unrepeated));
}

#[test]
fn settings_data_errors_keep_supplied_values_out_of_diagnostics() {
    let sentinel = "sample-setting-text";
    for field in [
        format!(r#""previous_messages":"{sentinel}""#),
        format!(r#""missing_confidence":"{sentinel}""#),
    ] {
        let Err(text) = Config::parse(with(&field).as_bytes()) else {
            panic!("invalid settings field must be refused");
        };
        assert_eq!(
            text,
            "complexity settings: JSON value does not match the expected type"
        );
    }
}

#[test]
fn an_unknown_setting_is_named_and_its_value_is_not() {
    let Err(text) = Config::parse(with(r#""sample-setting-key":"sample-setting-text""#).as_bytes())
    else {
        panic!("an unknown settings key must be refused");
    };
    assert!(text.starts_with("complexity settings: "), "{text:?}");
    assert!(
        text.contains("unknown field `sample-setting-key`"),
        "{text:?}"
    );
    assert!(!text.contains("sample-setting-text"), "{text:?}");
}

#[test]
fn a_malformed_bag_is_refused_in_one_line_without_the_fragment() {
    for bag in [
        r#"{"classifier_model":"classifier"x"#,
        "{\n\"classifier_model\":\n\"classifier\"x\n}",
    ] {
        let Err(text) = Config::parse(bag.as_bytes()) else {
            panic!("{bag:?} must be refused");
        };
        assert!(!text.contains('\n'), "{text:?}");
        assert!(!text.contains(" at line "), "{text:?}");
        assert!(!text.contains("classifier"), "{text:?}");
    }
}

#[test]
fn tier_examples_are_bounded_and_carried_in_the_request() {
    let with_examples = |examples: &str| {
        GOOD.replacen(
            r#""candidates":["small"]"#,
            &format!(r#""examples":{examples},"candidates":["small"]"#),
            1,
        )
    };
    let (_, tail) = Config::parse(with_examples(r#"["a \"quote\"","b"]"#).as_bytes()).unwrap();
    assert_eq!(
        tail,
        br#","model":"classifier","tiers":[{"description":"simple","examples":["a \"quote\"","b"],"label":"easy"},{"description":"complex","examples":[],"label":"hard"}],"version":1}"#
    );

    let list = |n: usize| format!("[{}]", vec![r#""e""#; n].join(","));
    assert!(!refused(&with_examples(&list(16))));
    assert_eq!(
        Config::parse(with_examples(&list(17)).as_bytes())
            .err()
            .as_deref(),
        Some("tiers[0].examples must contain at most 16 items")
    );
    let one = |len: usize| format!(r#"["{}"]"#, "e".repeat(len));
    assert!(!refused(&with_examples(&one(4_096))));
    assert_eq!(
        Config::parse(with_examples(&one(4_097)).as_bytes())
            .err()
            .as_deref(),
        Some("tiers[0].examples[0] must be at most 4096 UTF-8 bytes long")
    );
}

#[test]
fn settings_limits_admit_their_bounds_and_refuse_one_past() {
    for field in [
        r#""previous_messages":32"#,
        r#""max_input_bytes":65536"#,
        r#""min_confidence":0"#,
        r#""min_confidence":1"#,
    ] {
        assert!(!refused(&with(field)), "{field}");
    }
    for (field, expected) in [
        (
            r#""previous_messages":33"#,
            "previous_messages must be 0 to 32",
        ),
        (
            r#""max_input_bytes":255"#,
            "max_input_bytes must be 256 to 65536",
        ),
    ] {
        assert_eq!(
            Config::parse(with(field).as_bytes()).err().as_deref(),
            Some(expected)
        );
    }

    let tiers = |n: usize| {
        let mut settings = GOOD.strip_suffix("]}").unwrap().to_owned();
        for index in 2..n {
            settings.push_str(&format!(
                r#",{{"label":"tier-{index}","description":"d","candidates":["c"]}}"#
            ));
        }
        settings + "]}"
    };
    assert!(!refused(&tiers(32)));
    assert_eq!(
        Config::parse(tiers(33).as_bytes()).err().as_deref(),
        Some("configure 2 to 32 tiers")
    );
    let one_tier = GOOD.replacen(
        r#",{"label":"hard","description":"complex","candidates":["large"]}"#,
        "",
        1,
    );
    assert!(refused(&one_tier));

    let text = |from: &str, key: &str, len: usize| {
        GOOD.replacen(from, &format!(r#""{key}":"{}""#, "s".repeat(len)), 1)
    };
    for (from, key, max) in [
        (
            r#""classifier_model":"classifier""#,
            "classifier_model",
            256,
        ),
        (r#""label":"easy""#, "label", 128),
        (r#""description":"simple""#, "description", 4_096),
    ] {
        assert!(!refused(&text(from, key, max)), "{key} at {max}");
        assert!(refused(&text(from, key, max + 1)), "{key} past {max}");
    }

    let candidates = |list: &str| GOOD.replacen(r#""candidates":["small"]"#, list, 1);
    let count = |n: usize| {
        let names: Vec<String> = (0..n).map(|i| format!(r#""c{i}""#)).collect();
        candidates(&format!(r#""candidates":[{}]"#, names.join(",")))
    };
    assert!(!refused(&count(128)));
    assert!(refused(&count(129)));
    let selector = |len: usize| candidates(&format!(r#""candidates":["{}"]"#, "s".repeat(len)));
    assert!(!refused(&selector(256)));
    assert!(refused(&selector(257)));
}

#[test]
fn tier_labels_and_descriptions_are_bounded_in_utf8_bytes_from_one() {
    assert_eq!(
        Config::parse(
            GOOD.replace(r#""label":"easy""#, r#""label":"""#)
                .as_bytes()
        )
        .err()
        .as_deref(),
        Some("tiers[0].label must be 1 to 128 UTF-8 bytes long")
    );
    // Two bytes per character: the bound counts bytes, not characters.
    let label = |chars: usize| {
        GOOD.replace(
            r#""label":"easy""#,
            &format!(r#""label":"{}""#, "é".repeat(chars)),
        )
    };
    assert!(!refused(&label(64)));
    assert_eq!(
        Config::parse(label(65).as_bytes()).err().as_deref(),
        Some("tiers[0].label must be 1 to 128 UTF-8 bytes long")
    );
    let description = |chars: usize| {
        GOOD.replace(
            r#""description":"simple""#,
            &format!(r#""description":"{}""#, "é".repeat(chars)),
        )
    };
    assert!(!refused(&description(2_048)));
    assert_eq!(
        Config::parse(description(2_049).as_bytes())
            .err()
            .as_deref(),
        Some("tiers[0].description must be 1 to 4096 UTF-8 bytes long")
    );
}

#[test]
fn the_only_mode_is_prefer() {
    assert!(!refused(&with(r#""mode":"prefer""#)));
    for bad in [r#""mode":"restrict""#, r#""mode":"Prefer""#, r#""mode":"""#] {
        assert!(refused(&with(bad)), "{bad}");
    }
}

#[test]
fn settings_schema_publishes_unsigned_integer_token_profile_matching_open() {
    use busbar_plugin_sdk::json;

    for bad in [
        with(r#""previous_messages":1.0"#),
        with(r#""previous_messages":1e0"#),
        with(r#""max_input_bytes":256.0"#),
        with(r#""max_input_bytes":256e0"#),
    ] {
        assert!(refused(&bad), "{bad}");
    }

    let schema = json::parse_value(include_bytes!("../settings.schema.json"))
        .expect("settings schema must be valid JSON");
    assert_eq!(
        schema.get("$schema").and_then(|v| v.as_str()),
        Some("https://json-schema.org/draft/2020-12/schema")
    );
    assert_eq!(
        schema
            .get("x-busbar-settings-profile")
            .and_then(|v| v.as_str()),
        Some("integer-token-v1")
    );
    let properties = schema
        .get("properties")
        .expect("settings schema must declare properties");
    for name in ["previous_messages", "max_input_bytes"] {
        let property = properties
            .get(name)
            .unwrap_or_else(|| panic!("missing schema property {name}"));
        assert_eq!(
            property.get("type").and_then(|v| v.as_str()),
            Some("integer"),
            "{name}"
        );
        assert_eq!(
            property
                .get("x-busbar-integer-token")
                .and_then(|v| v.as_str()),
            Some("unsigned"),
            "{name}"
        );
    }
}

#[test]
fn non_object_settings_including_positional_arrays_are_refused() {
    let positional = r#"["prefer","classifier",[{"label":"easy","description":"simple","candidates":["small"]},{"label":"hard","description":"complex","candidates":["large"]}],0.7,"abstain",0,16384]"#;
    for bad in [positional, "[]", "null", "true", "123", r#""text""#, ""] {
        assert!(refused(bad), "non-object settings must be refused: {bad}");
    }
}

#[test]
fn nested_tier_arrays_and_externally_tagged_enum_objects_are_refused() {
    let positional_tiers = r#"{"classifier_model":"classifier","tiers":[["easy","simple",[],["small"]],["hard","complex",[],["large"]]]}"#;
    for bad in [
        positional_tiers,
        &with(r#""missing_confidence":{"abstain":null}"#),
        &with(r#""missing_confidence":{"accept":null}"#),
        &with(r#""mode":{"prefer":null}"#),
    ] {
        assert!(
            refused(bad),
            "non-schema nested representation must be refused: {bad}"
        );
    }
}
