// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

use crate::config::{Config, MissingConfidence};
use crate::fixture::{conversation, view};
use crate::routing::request;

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

/// The bound counts what every request carries (the model and each tier's label, description and examples), not
/// the candidate selectors, which never leave the hook.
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
        request(&bytes, &cfg, &tail).unwrap().as_bytes().len(),
        EXACT
    );

    let Err(reason) = Config::parse(settings(EXACT - 1).as_bytes()) else {
        panic!("settings that leave 39 bytes for messages must be refused");
    };
    assert_eq!(
        reason,
        "max_input_bytes must fit the fixed request metadata and a minimum message budget of 40 bytes"
    );
}

#[test]
fn settings_this_plugin_does_not_know_are_refused_not_ignored() {
    assert!(refused(&with(r#""a_newer_setting":true"#)));
}

#[test]
fn settings_data_errors_keep_supplied_names_and_values_out_of_diagnostics() {
    let sentinel = "sample-setting-text";
    for field in [
        format!(r#""previous_messages":"{sentinel}""#),
        format!(r#""missing_confidence":"{sentinel}""#),
        format!(r#""{sentinel}":true"#),
    ] {
        let Err(text) = Config::parse(with(&field).as_bytes()) else {
            panic!("invalid settings field must be refused");
        };
        assert_eq!(text, "complexity settings: invalid field, type, or value");
    }
}

/// A malformed bag is refused in the parser's words on one line: no ` at line L column C` and no fragment of
/// the operator's bag.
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
