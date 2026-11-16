// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

use crate::config::{Config, MissingConfidence};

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
        GOOD.replace(r#""label":"hard""#, r#""label":"easy""#),
    ] {
        assert!(refused(&bad), "{bad}");
    }
    assert_eq!(
        Config::parse(GOOD.as_bytes()).unwrap().missing_confidence,
        MissingConfidence::Abstain
    );
}

#[test]
fn settings_this_plugin_does_not_know_are_refused_not_ignored() {
    assert!(refused(&with(r#""a_newer_setting":true"#)));
    assert!(refused(
        &GOOD.replace(r#""description":"simple""#, r#""description":"""#)
    ));
}
