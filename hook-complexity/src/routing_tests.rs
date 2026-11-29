// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

use crate::config::{Config, MissingConfidence, MAX_TIERS};
use crate::fixture::{conversation, order_of, standard, view, Answer, SETTINGS, STANDARD_REQUEST};
use crate::routing::{
    abstain, classify, prefer, request, FIELD_HAS_TOOLS, FIELD_TEXT_COMPLETE, FIELD_TOOL_COUNT,
    READS_CONTENT_TYPE,
};
use busbar_plugin_sdk::hook::{tag, CandidateRec, S_CONTENT_TYPE};
use busbar_plugin_sdk::records::{Records, Reply, Writer};
use busbar_plugin_sdk::typed::hook::View;

fn preferred(view: &[u8], tier: &crate::config::Tier) -> Answer {
    let mut answer = Answer::default();
    answer.abstained = prefer(&mut answer, View::new(view), tier).unwrap();
    assert_eq!(answer.opinions, 1);
    answer
}

fn cfg() -> Config {
    Config::parse(SETTINGS.as_bytes()).unwrap().0
}

fn payload(view: &[u8], cfg: &Config) -> Result<Vec<u8>, &'static str> {
    let tail = cfg.tail().expect("test settings fit the byte limit");
    request(View::new(view), cfg, &tail).map(|request| request.as_slice().to_vec())
}

fn answer(confidence: &str) -> Vec<u8> {
    format!(
        r#"{{"version":1,"label":"easy","confidence":{confidence},"source":"jev","schema":"jev-choice-v1"}}"#
    )
    .into_bytes()
}

fn choice_with_probabilities(probabilities: &str) -> String {
    format!(
        r#"{{"version":1,"label":"easy","probabilities":{probabilities},"source":"jev","schema":"jev-choice-v1"}}"#
    )
}

#[test]
fn classification_confidence_threshold_is_inclusive_and_missing_abstains() {
    let cfg = cfg();
    for (confidence, accepted) in [
        ("0.69", false),
        ("0.7", true),
        ("0.71", true),
        ("null", false),
        ("1.1", false),
        ("-0.1", false),
        ("NaN", false),
    ] {
        assert_eq!(
            classify(&answer(confidence), &cfg).is_ok(),
            accepted,
            "{confidence}"
        );
    }
    let missing = choice_with_probabilities(r#"{"easy":0.9,"hard":0.1}"#);
    assert_eq!(
        classify(missing.as_bytes(), &cfg).err(),
        Some("missing_confidence")
    );
    let low = missing.replacen('{', r#"{"confidence":0.2,"#, 1);
    assert_eq!(classify(low.as_bytes(), &cfg).err(), Some("low_confidence"));
}

#[test]
fn classification_malformed_probability_schema_never_becomes_confidence() {
    let mut cfg = cfg();
    cfg.missing_confidence = MissingConfidence::Accept;
    for (probabilities, expected) in [
        ("null", Ok("easy")),
        (r#"{"easy":0.9,"hard":0.1}"#, Ok("easy")),
        (r#"{"easy":0.5,"hard":0.5}"#, Ok("easy")),
        (r#"{"\u0065asy":0.9,"hard":0.1}"#, Ok("easy")),
        (r#"{"easy":0.9}"#, Err("invalid_probability_schema")),
        (
            r#"{"easy":0.9,"hard":0.9}"#,
            Err("invalid_probability_schema"),
        ),
        (
            r#"{"easy":0.1,"hard":0.9}"#,
            Err("choice_contradicts_probabilities"),
        ),
        (
            r#"{"easy":0.9,"\u0065asy":0.9,"hard":0.1}"#,
            Err("invalid_probability_schema"),
        ),
        (
            r#"{"easy":0.9,"easy":0.9,"hard":"0.1"}"#,
            Err("malformed_result"),
        ),
    ] {
        let answer = choice_with_probabilities(probabilities);
        assert_eq!(
            classify(answer.as_bytes(), &cfg).map(|tier| tier.label.as_str()),
            expected,
            "{probabilities}"
        );
    }
    let unknown = br#"{"version":1,"label":"../../arbitrary","confidence":1,"source":"jev","schema":"jev-choice-v1"}"#;
    assert_eq!(classify(unknown, &cfg).err(), Some("unknown_tier"));
    // A label the classifier wrote with an escape names the same tier.
    let escaped =
        br#"{"version":1,"label":"\u0065asy","confidence":1,"source":"jev","schema":"jev-choice-v1"}"#;
    assert_eq!(classify(escaped, &cfg).map(|tier| &*tier.label), Ok("easy"));
    assert_eq!(
        classify(&answer("1"), &cfg).map(|tier| tier.label.as_str()),
        Ok("easy")
    );
}

#[test]
fn classification_accepts_inclusive_probability_sum_boundaries() {
    let mut cfg = cfg();
    cfg.missing_confidence = MissingConfidence::Accept;
    for (probabilities, expected) in [
        (r#"{"easy":0.6,"hard":0.399999}"#, Ok("easy")),
        (r#"{"easy":0.55,"hard":0.450001}"#, Ok("easy")),
        (
            r#"{"easy":0.6,"hard":0.399998999}"#,
            Err("invalid_probability_schema"),
        ),
        (
            r#"{"easy":0.55,"hard":0.450001001}"#,
            Err("invalid_probability_schema"),
        ),
    ] {
        let answer = choice_with_probabilities(probabilities);
        assert_eq!(
            classify(answer.as_bytes(), &cfg).map(|tier| tier.label.as_str()),
            expected,
            "{probabilities}"
        );
    }
}

#[test]
fn classification_probabilities_must_name_every_tier_within_the_unit_range() {
    let mut cfg = cfg();
    cfg.missing_confidence = MissingConfidence::Accept;
    // Each sums to 1 with the chosen tier highest: only the key-set or the range check refuses it.
    for probabilities in [r#"{"easy":0.5,"other":0.5}"#, r#"{"easy":1.5,"hard":-0.5}"#] {
        let answer = choice_with_probabilities(probabilities);
        assert_eq!(
            classify(answer.as_bytes(), &cfg).err(),
            Some("invalid_probability_schema"),
            "{probabilities}"
        );
    }
}

#[test]
fn classification_confidence_uses_the_configured_minimum() {
    let mut cfg = cfg();
    for (minimum, confidence, expected) in [
        (0.9, "0.89", Err("low_confidence")),
        (0.9, "0.9", Ok("easy")),
        (0.0, "0", Ok("easy")),
        (1.0, "0.99", Err("low_confidence")),
        (1.0, "1", Ok("easy")),
    ] {
        cfg.min_confidence = minimum;
        assert_eq!(
            classify(&answer(confidence), &cfg).map(|tier| tier.label.as_str()),
            expected,
            "{minimum} {confidence}"
        );
    }
    // With the lowest minimum, a value outside [0, 1] is refused for its range, not its size.
    cfg.min_confidence = 0.0;
    for confidence in ["-0.1", "1.1"] {
        assert_eq!(
            classify(&answer(confidence), &cfg).err(),
            Some("invalid_confidence"),
            "{confidence}"
        );
    }
}

#[test]
fn classification_rejects_unknown_result_fields() {
    let result = br#"{"version":1,"label":"easy","confidence":1,"source":"jev","schema":"jev-choice-v1","extra":true}"#;
    assert_eq!(classify(result, &cfg()).err(), Some("malformed_result"));
}

#[test]
fn classification_bounds_probability_entries_and_checks_surplus_values() {
    let mut settings = SETTINGS.strip_suffix("]}").unwrap().to_owned();
    let mut entries = String::from(r#""easy":1,"hard":0"#);
    for index in 2..MAX_TIERS {
        let label = format!("tier-{index}");
        entries.push_str(&format!(r#","{label}":0"#));
        settings.push_str(&format!(
            r#",{{"label":"{label}","description":"Another tier","candidates":["small"]}}"#
        ));
    }
    settings.push_str(r#"],"missing_confidence":"accept"}"#);
    let (cfg, _) = Config::parse(settings.as_bytes()).unwrap();

    for (surplus, expected) in [
        ("", Ok("easy")),
        (r#","e\u0061sy":0"#, Err("invalid_probability_schema")),
        (r#","extra":0"#, Err("invalid_probability_schema")),
        (r#","extra":0,"other":false"#, Err("malformed_result")),
    ] {
        let answer = choice_with_probabilities(&format!("{{{entries}{surplus}}}"));
        assert_eq!(
            classify(answer.as_bytes(), &cfg).map(|tier| tier.label.as_str()),
            expected
        );
    }
}

#[test]
fn escaped_probability_labels_take_the_same_validation_path_as_literal_labels() {
    for (probabilities, expected) in [
        (r#"{"hard":0.5,"e\u0061sy":0.5}"#, Ok("easy")),
        (
            r#"{"h\u0061rd":0.75,"easy":0.25}"#,
            Err("choice_contradicts_probabilities"),
        ),
        (
            r#"{"hard":0.75,"e\u0061sy":0.125}"#,
            Err("invalid_probability_schema"),
        ),
        (
            r#"{"hard":0.5,"easy":0.5,"e\u0061sy":0}"#,
            Err("invalid_probability_schema"),
        ),
        (
            r#"{"hard":0.5,"easy":0.5,"e\u0061sy":false}"#,
            Err("malformed_result"),
        ),
    ] {
        let answer =
            choice_with_probabilities(probabilities).replacen('{', r#"{"confidence":1,"#, 1);
        assert_eq!(
            classify(answer.as_bytes(), &cfg()).map(|tier| tier.label.as_str()),
            expected,
            "{probabilities}",
        );
    }
}

#[test]
fn classification_requires_a_supported_version_and_matching_source_schema() {
    let cfg = cfg();
    for (version, source, schema) in [
        (2, "jev", "jev-choice-v1"),
        (1, "jev", "nanojev-choice-v1"),
        (1, "nanojev", "jev-choice-v1"),
    ] {
        let result = format!(
            r#"{{"version":{version},"label":"easy","confidence":1,"source":"{source}","schema":"{schema}"}}"#
        );
        assert_eq!(
            classify(result.as_bytes(), &cfg).err(),
            Some("unsupported_result_schema"),
            "{result}"
        );
    }
    let nanojev = br#"{"version":1,"label":"easy","confidence":1,"source":"nanojev","schema":"nanojev-choice-v1"}"#;
    assert_eq!(classify(nanojev, &cfg).map(|tier| &*tier.label), Ok("easy"));
}

#[test]
fn classification_accepts_openai_and_gemini_decisions_schemas() {
    let cfg = cfg();
    for (source, schema) in [
        ("openai-decisions", "openai-choice-v1"),
        ("gemini-decisions", "gemini-choice-v1"),
    ] {
        let result = format!(
            r#"{{"version":1,"label":"hard","confidence":0.9,"probabilities":{{"easy":0.1,"hard":0.9}},"source":"{source}","schema":"{schema}"}}"#
        );
        assert_eq!(
            classify(result.as_bytes(), &cfg).map(|tier| &*tier.label),
            Ok("hard"),
            "{result}"
        );
        let malformed = format!(
            r#"{{"version":1,"label":7,"confidence":0.9,"source":"{source}","schema":"{schema}"}}"#
        );
        assert_eq!(
            classify(malformed.as_bytes(), &cfg).err(),
            Some("malformed_result"),
            "{malformed}"
        );
    }
    for (version, source, schema) in [
        (2, "openai-decisions", "openai-choice-v1"),
        (2, "gemini-decisions", "gemini-choice-v1"),
        (1, "openai-decisions", "gemini-choice-v1"),
        (1, "gemini-decisions", "openai-choice-v1"),
    ] {
        let result = format!(
            r#"{{"version":{version},"label":"easy","confidence":1,"source":"{source}","schema":"{schema}"}}"#
        );
        assert_eq!(
            classify(result.as_bytes(), &cfg).err(),
            Some("unsupported_result_schema"),
            "{result}"
        );
    }
}

#[test]
fn classification_window_is_latest_user_and_bounded_history() {
    let cfg = cfg();
    assert_eq!(payload(&standard(), &cfg).unwrap(), STANDARD_REQUEST);

    let older = "a".repeat(4 * cfg.max_input_bytes);
    let document = conversation(&[
        ("user", &older),
        ("assistant", "context"),
        ("user", "latest"),
    ]);
    assert_eq!(
        payload(&view(0, true, Some(&document), &[]), &cfg).unwrap(),
        STANDARD_REQUEST
    );

    let settings = SETTINGS.replacen(r#""previous_messages":1,"#, "", 1);
    let (default_history, _) = Config::parse(settings.as_bytes()).unwrap();
    assert!(payload(&standard(), &default_history)
        .unwrap()
        .starts_with(br#"{"messages":[{"role":"user","text":"latest"}],"model":"#));
}

#[test]
fn classification_skips_ungranted_incomplete_tool_and_oversize_projections() {
    let cfg = cfg();
    let convo = conversation(&[("user", "latest")]);
    // Core lends the text-complete field only beside the content: an ungranted prompt has neither.
    for complete in [true, false] {
        assert_eq!(
            payload(&view(0, complete, None, &[]), &cfg),
            Err("prompt_not_granted")
        );
    }
    assert_eq!(
        payload(&view(0, false, Some(&convo), &[]), &cfg),
        Err("incomplete_text_projection")
    );
    assert_eq!(
        payload(&view(1, true, Some(&convo), &[]), &cfg),
        Err("unsupported_tool_projection")
    );
    let big = conversation(&[("user", &"a".repeat(65_536))]);
    assert_eq!(
        payload(&view(0, true, Some(&big), &[]), &cfg),
        Err("input_byte_limit")
    );
    let array = r#"{"messages":[{"role":"user","content":[{"type":"image"}]}]}"#;
    assert_eq!(
        payload(&view(0, true, Some(array), &[]), &cfg),
        Err("unsupported_message_projection")
    );
    let system = conversation(&[("system", "x"), ("user", "y")]);
    assert_eq!(
        payload(&view(0, true, Some(&system), &[]), &cfg),
        Err("unsupported_message_projection")
    );
    let none = conversation(&[("assistant", "x")]);
    assert_eq!(
        payload(&view(0, true, Some(&none), &[]), &cfg),
        Err("missing_user_request")
    );
    assert_eq!(payload(&[1, 2, 3], &cfg), Err("view_malformed"));
}

#[test]
fn classification_checks_recognized_projection_fields_for_consistency() {
    let cfg = cfg();
    let document = conversation(&[("user", "latest")]);
    let with_fields = |fields: &[(&str, &str)], document: &str| {
        let mut w = Reply::new();
        for (key, value) in fields {
            w.put_pair(tag::P_FIELD, key, value.as_bytes()).unwrap();
        }
        w.put_fact_text(S_CONTENT_TYPE, READS_CONTENT_TYPE).unwrap();
        w.put(tag::CONTENT, document.as_bytes()).unwrap();
        payload(w.as_bytes(), &cfg)
    };

    assert!(with_fields(&[(FIELD_TEXT_COMPLETE, "1")], &document).is_ok());
    assert_eq!(
        with_fields(&[], &document),
        Err("incomplete_text_projection")
    );
    assert!(with_fields(
        &[
            (FIELD_TEXT_COMPLETE, "1"),
            (FIELD_TEXT_COMPLETE, "01"),
            (FIELD_TOOL_COUNT, "0"),
            (FIELD_TOOL_COUNT, "00"),
            (FIELD_HAS_TOOLS, "0"),
            (FIELD_HAS_TOOLS, "00"),
            ("other", "first"),
            ("other", "second"),
        ],
        &document
    )
    .is_ok());

    for field in [FIELD_TOOL_COUNT, FIELD_HAS_TOOLS, FIELD_TEXT_COMPLETE] {
        for values in [["0", "1"], ["1", "0"]] {
            assert_eq!(
                with_fields(&[(field, values[0]), (field, values[1])], &document),
                Err("view_malformed"),
                "{field} {values:?}"
            );
        }
    }
    assert_eq!(
        with_fields(
            &[(FIELD_TEXT_COMPLETE, "1"), (FIELD_HAS_TOOLS, "1")],
            &document
        ),
        Err("unsupported_tool_projection")
    );
    assert_eq!(
        with_fields(
            &[
                (FIELD_TEXT_COMPLETE, "1"),
                (FIELD_TOOL_COUNT, "1"),
                (FIELD_HAS_TOOLS, "0"),
            ],
            "not JSON"
        ),
        Err("unsupported_tool_projection")
    );
}

#[test]
fn classification_requires_any_top_level_tools_array_to_be_empty() {
    let cfg = cfg();
    let text_only = conversation(&[("user", "latest")]);
    let want = payload(&view(0, true, Some(&text_only), &[]), &cfg).unwrap();
    for document in [
        r#"{"tools":[],"messages":[{"role":"user","content":"latest"}]}"#,
        r#"{"messages":[{"role":"user","content":"latest","tools":[{}]}]}"#,
    ] {
        assert_eq!(
            payload(&view(0, true, Some(document), &[]), &cfg).unwrap(),
            want
        );
    }
    let with_tools =
        r#"{"messages":[{"role":"user","content":"latest"}],"tools":[{"name":"lookup"}]}"#;
    assert_eq!(
        payload(&view(0, true, Some(with_tools), &[]), &cfg),
        Err("unsupported_tool_projection")
    );
    for malformed in [
        r#"{"tools":null,"messages":[{"role":"user","content":"latest"}]}"#,
        r#"{"tools":{},"messages":[{"role":"user","content":"latest"}]}"#,
        r#"{"tools":[],"tools":[],"messages":[{"role":"user","content":"latest"}]}"#,
        r#"{"tools":[{}],"tools":[],"messages":[{"role":"user","content":"latest"}]}"#,
        r#"{"tools":[{}],"messages":[{"role":"user","content":"latest"}]} trailing"#,
    ] {
        assert_eq!(
            payload(&view(0, true, Some(malformed), &[]), &cfg),
            Err("unsupported_message_projection"),
            "{malformed}"
        );
    }
}

#[test]
fn classification_reads_the_document_in_place() {
    let mut cfg = cfg();
    cfg.previous_messages = 0;
    let messages = |document: &str| {
        payload(&view(0, true, Some(document), &[]), &cfg).map(|bytes| {
            let text = String::from_utf8(bytes).unwrap();
            text[..text.find(r#","model""#).unwrap()].to_owned()
        })
    };
    // Parts, an unknown role and an empty text outside the window do not matter; unknown members never do.
    let outside = r#"{"id":7,"messages":[{"role":"user","content":[{"type":"image"}]},{"role":"tool","content":""},{"name":"n","role":"user","content":"y \"z\""},{"role":"assistant","content":"after"}],"more":{}}"#;
    assert_eq!(
        messages(outside).unwrap(),
        r#"{"messages":[{"role":"user","text":"y \"z\""}]"#
    );
    // The members of a message are written in the order the document gives them.
    let swapped = r#"{"messages":[{"content":"y","role":"user"}]}"#;
    assert_eq!(
        messages(swapped).unwrap(),
        r#"{"messages":[{"text":"y","role":"user"}]"#
    );
    for malformed in [
        r#"{"messages":[{"role":"user"}]}"#,
        r#"{"messages":[{"content":"y"}]}"#,
        r#"{"messages":[{"role":"user","role":"user","content":"y"}]}"#,
        r#"{"messages":[{"role":"assistant","role":"assistant","content":"old"},{"role":"user","content":"y"}]}"#,
        r#"{"messages":[{"role":"assistant","content":"old","content":"older"},{"role":"user","content":"y"}]}"#,
        r#"{"messages":[{"role":"user","content":null},{"role":"user","content":"y"}]}"#,
        r#"{"messages":[{"role":"assistant","content":{"x":1}},{"role":"user","content":"y"}]}"#,
        r#"{"messages":[{"role":7,"content":"y"},{"role":"user","content":"y"}]}"#,
        r#"{"messages":{"role":"user","content":"y"}}"#,
        r#"{"messages":["user"]}"#,
        r#"{"messages":[],"messages":[{"role":"user","content":"y"}]}"#,
        r#"[{"role":"user","content":"y"}]"#,
        r#"{"messages":[{"role":"user","content":"y"}]} trailing"#,
    ] {
        assert_eq!(
            messages(malformed),
            Err("unsupported_message_projection"),
            "{malformed}"
        );
    }
    assert_eq!(messages("{}"), Err("missing_user_request"));
    let mut not_utf8 = Reply::new();
    not_utf8
        .put_pair(tag::P_FIELD, FIELD_TEXT_COMPLETE, b"1")
        .unwrap();
    not_utf8
        .put_fact_text(S_CONTENT_TYPE, READS_CONTENT_TYPE)
        .unwrap();
    not_utf8.put(tag::CONTENT, &[b'{', 0xff, b'}']).unwrap();
    assert_eq!(
        payload(not_utf8.as_bytes(), &cfg),
        Err("unsupported_message_projection")
    );
}

#[test]
fn a_document_that_is_not_an_object_is_structurally_invalid_whatever_its_type() {
    let cfg = cfg();
    // The first five reach the document visitor as a one-member map when numbers keep their lexemes.
    for document in [
        "1.5",
        "-0",
        "1e3",
        "18446744073709551616",
        " \n1.5",
        "5",
        "null",
        "true",
        r#""messages""#,
        "[]",
        "",
        " ",
    ] {
        assert_eq!(
            payload(&view(0, true, Some(document), &[]), &cfg),
            Err("unsupported_message_projection"),
            "{document:?}"
        );
    }
    let spaced = format!(" \r\n\t{}", conversation(&[("user", "latest")]));
    assert!(payload(&view(0, true, Some(&spaced), &[]), &cfg).is_ok());
}

#[test]
fn classification_reads_only_its_declared_content_type() {
    let cfg = cfg();
    let document = conversation(&[("user", "latest")]);
    let typed = |content_type: Option<&str>| {
        let mut w = Reply::new();
        w.put_pair(tag::P_FIELD, FIELD_TEXT_COMPLETE, b"1").unwrap();
        w.put_pair(tag::P_FIELD, FIELD_TOOL_COUNT, b"0").unwrap();
        if let Some(content_type) = content_type {
            w.put_fact_text(S_CONTENT_TYPE, content_type).unwrap();
        }
        w.put(tag::CONTENT, document.as_bytes()).unwrap();
        w.as_bytes().to_vec()
    };
    assert!(payload(&typed(Some(READS_CONTENT_TYPE)), &cfg).is_ok());
    for other in [Some("doc.v1+json"), Some(""), None] {
        assert_eq!(
            payload(&typed(other), &cfg),
            Err("unsupported_content_type"),
            "{other:?}"
        );
    }
    let mut bad = Reply::new();
    bad.put_pair(tag::P_FIELD, FIELD_TOOL_COUNT, b"some")
        .unwrap();
    assert_eq!(payload(bad.as_bytes(), &cfg), Err("view_malformed"));
    let tier = cfg.tiers.iter().find(|t| t.label == "hard").unwrap();
    let members = view(0, true, None, &[(4, "large"), (5, "small")]);
    let answer = preferred(&members, tier);
    assert_eq!(order_of(&answer), Some(vec![4]));
}

const ESCAPES_IN: &str = r#"{"messages":[{"role":"user","content":"a \"quoted\" word\nnext\tline \\ back \u0001\u001f cr\r\nlf bs\b ff\f \u0008\u000c\u000d del \u007f café 日本 🎉 </tag>"}]}"#;
const ESCAPES_OUT: &str = "a \\\"quoted\\\" word\\nnext\\tline \\\\ back \\u0001\\u001f cr\\r\\nlf bs\\b ff\\f \\b\\f\\r del \u{7f} caf\u{e9} \u{65e5}\u{672c} \u{1f389} </tag>";

#[test]
fn classification_request_escapes_exactly_what_json_requires() {
    let mut cfg = cfg();
    cfg.previous_messages = 0;
    let got = payload(&view(0, true, Some(ESCAPES_IN), &[]), &cfg).unwrap();
    let want = format!(
        r#"{{"messages":[{{"role":"user","text":"{ESCAPES_OUT}"}}],"model":"classifier","tiers":[{{"description":"simple","examples":[],"label":"easy"}},{{"description":"complex","examples":[],"label":"hard"}}],"version":1}}"#
    );
    assert_eq!(got, want.as_bytes());
}

#[test]
fn classification_request_at_the_bound_is_admitted_and_one_byte_more_refused() {
    let mut cfg = cfg();
    let v = view(0, true, Some(ESCAPES_IN), &[]);
    cfg.previous_messages = 0;
    let exact = payload(&v, &cfg).unwrap();
    cfg.max_input_bytes = exact.len();
    assert_eq!(payload(&v, &cfg).unwrap(), exact);
    cfg.max_input_bytes = exact.len() - 1;
    assert_eq!(payload(&v, &cfg), Err("input_byte_limit"));
}

fn request_around(text: &str, cfg: &Config) -> Result<Vec<u8>, &'static str> {
    let convo = format!(r#"{{"messages":[{{"role":"user","content":"start{text}end"}}]}}"#);
    payload(&view(0, true, Some(&convo), &[]), cfg)
}

#[test]
fn classification_request_short_escapes_cost_two_bytes_each_against_the_bound() {
    let mut cfg = cfg();
    cfg.previous_messages = 0;
    let plain = request_around("", &cfg).unwrap();
    for (input, short) in [
        (r"\b", r"\b"),
        (r"\f", r"\f"),
        (r"\r", r"\r"),
        (r"\u0008", r"\b"),
        (r"\u000c", r"\f"),
        (r"\u000d", r"\r"),
    ] {
        cfg.max_input_bytes = plain.len() + 2;
        let got = request_around(input, &cfg).unwrap();
        assert_eq!(got.len(), plain.len() + 2, "{input} must cost two bytes");
        let encoded = format!("start{short}end");
        assert!(
            got.windows(encoded.len()).any(|w| w == encoded.as_bytes()),
            "{input} must encode as {short}"
        );
        cfg.max_input_bytes = plain.len() + 1;
        assert_eq!(
            request_around(input, &cfg),
            Err("input_byte_limit"),
            "{input} one byte over the bound"
        );
    }
}

#[test]
fn classification_request_under_the_bound_raw_but_over_it_escaped_is_refused() {
    let mut cfg = cfg();
    // Each control byte is one byte raw and six (`\u0001`) encoded.
    let text = "\\u0001".repeat(1_000);
    let convo = format!(r#"{{"messages":[{{"role":"user","content":"{text}"}}]}}"#);
    cfg.previous_messages = 0;
    cfg.max_input_bytes = 1_000 + "user".len() + 200;
    assert_eq!(
        payload(&view(0, true, Some(&convo), &[]), &cfg),
        Err("input_byte_limit")
    );
}

#[test]
fn classification_preference_never_invents_a_candidate() {
    let cfg = cfg();
    let easy = &cfg.tiers[0];
    let chosen = preferred(&standard(), easy);
    assert_eq!(order_of(&chosen), Some(vec![9]));
    assert_eq!(chosen.abstained, None);
    let only_large = view(0, true, None, &[(2, "large")]);
    let none = preferred(&only_large, easy);
    assert_eq!(none.abstained, Some("no_authorized_candidates"));
    assert_eq!(order_of(&none), None);
    let mut cut = standard();
    cut.truncate(cut.len() - 3);
    assert_eq!(preferred(&cut, easy).abstained, Some("view_malformed"));
}

#[test]
fn classification_preference_checks_nested_records_even_in_unselected_candidates() {
    let cfg = cfg();
    let v = standard();
    let mut candidates = Records::new(&v)
        .map(Result::unwrap)
        .filter(|record| record.tag == tag::CANDIDATE);
    let selected_record = candidates.next().unwrap();
    let other_record = candidates.next().unwrap();
    let (selected, selected_tail) = selected_record.pod_tail::<CandidateRec>().unwrap();
    let (other, _) = other_record.pod_tail::<CandidateRec>().unwrap();
    let with_other_tail = |nested: &[u8]| {
        let mut w = Reply::new();
        w.put_pod_tail(tag::CANDIDATE, &selected, selected_tail)
            .unwrap();
        w.put_pod_tail(tag::CANDIDATE, &other, nested).unwrap();
        preferred(w.as_bytes(), &cfg.tiers[0])
    };

    let mut valid = Reply::new();
    valid.put_text(tag::C_MEMBER, "large").unwrap();
    valid.put(tag::CONTENT, &[0xff]).unwrap();
    assert_eq!(order_of(&with_other_tail(valid.as_bytes())), Some(vec![9]));

    let mut truncated = valid.as_bytes().to_vec();
    truncated.extend_from_slice(&[1, 2, 3]);
    let mut duplicate = Reply::new();
    duplicate.put_text(tag::C_MEMBER, "large").unwrap();
    duplicate.put_text(tag::C_MEMBER, "large").unwrap();
    let mut invalid_text = Reply::new();
    invalid_text.put(tag::C_MEMBER, &[0xff]).unwrap();
    for nested in [
        &[][..],
        truncated.as_slice(),
        duplicate.as_bytes(),
        invalid_text.as_bytes(),
    ] {
        let answer = with_other_tail(nested);
        assert_eq!(answer.abstained, Some("view_malformed"));
        assert_eq!(order_of(&answer), None);
    }
}

#[test]
fn the_opinion_is_one_prioritize_or_one_abstain() {
    let settings = SETTINGS.replace(
        r#""candidates":["small","not-authorized"]"#,
        r#""candidates":["small","medium","small"]"#,
    );
    let (cfg, _) = Config::parse(settings.as_bytes()).unwrap();
    let both = view(0, true, None, &[(9, "small"), (2, "medium")]);
    let out = preferred(&both, &cfg.tiers[0]);
    assert_eq!(order_of(&out), Some(vec![9, 2]));
    assert_eq!(out.opinions, 1);

    let mut out = Answer::default();
    assert_eq!(
        abstain(&mut out, "low_confidence").unwrap(),
        Some("low_confidence")
    );
    assert_eq!((out.opinions, out.order), (1, None));
}

#[test]
fn priority_boundary_indices_are_kept_whole() {
    let cfg = cfg();
    for indices in [vec![u32::MAX], vec![0, u32::MAX, 1]] {
        let candidates: Vec<(u32, &str)> = indices.iter().map(|index| (*index, "small")).collect();
        let out = preferred(&view(0, true, None, &candidates), &cfg.tiers[0]);
        assert_eq!(order_of(&out), Some(indices));
    }
}

#[test]
fn another_content_type_is_the_reason_even_without_a_completeness_attestation() {
    let cfg = cfg();
    let document = conversation(&[("user", "latest")]);
    // A plane that does not project conversation1 has no reason to attest its text complete.
    for complete in [None, Some(&b"0"[..])] {
        let mut w = Reply::new();
        if let Some(complete) = complete {
            w.put_pair(tag::P_FIELD, FIELD_TEXT_COMPLETE, complete)
                .unwrap();
        }
        w.put_fact_text(S_CONTENT_TYPE, "responses1").unwrap();
        w.put(tag::CONTENT, document.as_bytes()).unwrap();
        assert_eq!(
            payload(w.as_bytes(), &cfg),
            Err("unsupported_content_type"),
            "{complete:?}"
        );
    }
}

#[test]
fn an_answer_in_another_schema_is_unsupported_even_when_its_shape_differs() {
    let cfg = cfg();
    for result in [
        r#"{"version":2,"label":"easy","confidence":0.9,"source":"jev","schema":"jev-choice-v2","rationale":"x"}"#,
        r#"{"version":"2","label":"easy","confidence":1,"source":"jev","schema":"jev-choice-v1"}"#,
        r#"{"version":1.5,"label":"easy","confidence":1,"source":"jev","schema":"jev-choice-v1"}"#,
        r#"{"version":1,"label":"easy","confidence":1,"source":"other","schema":"other-v1","extra":true}"#,
    ] {
        assert_eq!(
            classify(result.as_bytes(), &cfg).err(),
            Some("unsupported_result_schema"),
            "{result}"
        );
    }
    // An answer that names this hook's own schema but breaks its shape is still a malformed one.
    for result in [
        r#"{"version":1,"label":"easy","confidence":1,"source":"jev","schema":"jev-choice-v1","rationale":"x"}"#,
        r#"{"version":1,"label":7,"confidence":1,"source":"nanojev","schema":"nanojev-choice-v1"}"#,
        r#"{"label":"easy","confidence":1,"source":"jev","schema":"jev-choice-v1"}"#,
        r#"{"version":2,"label":"easy","confidence":1,"source":"jev"}"#,
        "not json",
    ] {
        assert_eq!(
            classify(result.as_bytes(), &cfg).err(),
            Some("malformed_result"),
            "{result}"
        );
    }
}

#[test]
fn a_preference_keeps_the_view_order_not_the_tier_order() {
    let settings = SETTINGS.replace(
        r#""candidates":["small","not-authorized"]"#,
        r#""candidates":["medium","small"]"#,
    );
    let (cfg, _) = Config::parse(settings.as_bytes()).unwrap();
    let out = preferred(
        &view(0, true, None, &[(9, "small"), (4, "large"), (2, "medium")]),
        &cfg.tiers[0],
    );
    assert_eq!(order_of(&out), Some(vec![9, 2]));
}

#[test]
fn a_label_names_a_tier_only_when_it_matches_exactly() {
    let cfg = cfg();
    for label in ["EASY", "Easy", "easy-ish", "eas", " easy", "easy "] {
        let result = format!(
            r#"{{"version":1,"label":"{label}","confidence":1,"source":"jev","schema":"jev-choice-v1"}}"#
        );
        assert_eq!(
            classify(result.as_bytes(), &cfg).err(),
            Some("unknown_tier"),
            "{label}"
        );
    }
}

#[test]
fn a_request_document_is_read_at_the_depth_limit_and_refused_one_level_past_it() {
    use busbar_plugin_sdk::json::MAX_JSON_DEPTH;

    let cfg = cfg();
    let nested = |depth: usize| {
        // The document object is the first level.
        let arrays = depth - 1;
        let document = format!(
            r#"{{"messages":[{{"role":"user","content":"hi"}}],"x":{}{}}}"#,
            "[".repeat(arrays),
            "]".repeat(arrays)
        );
        payload(&view(0, true, Some(&document), &[]), &cfg)
    };
    let plain = conversation(&[("user", "hi")]);
    let want = payload(&view(0, true, Some(&plain), &[]), &cfg).unwrap();
    assert_eq!(nested(MAX_JSON_DEPTH), Ok(want));
    assert_eq!(
        nested(MAX_JSON_DEPTH + 1),
        Err("unsupported_message_projection")
    );
}

#[test]
fn a_number_beyond_the_f64_range_is_a_malformed_result_not_a_range_error() {
    let cfg = cfg();
    let probabilities = |easy: &str| {
        choice_with_probabilities(&format!(r#"{{"easy":{easy},"hard":0}}"#)).into_bytes()
    };
    for (result, expected) in [
        (answer("1e300"), "invalid_confidence"),
        (answer("1e400"), "malformed_result"),
        (answer("-1e400"), "malformed_result"),
        (probabilities("1e300"), "invalid_probability_schema"),
        (probabilities("1e400"), "malformed_result"),
    ] {
        assert_eq!(
            classify(&result, &cfg).err(),
            Some(expected),
            "{}",
            String::from_utf8_lossy(&result)
        );
    }
}

#[test]
fn positional_array_classifier_response_is_malformed() {
    let cfg = cfg();
    let positional = r#"[1,"easy",0.95,null,"jev","jev-choice-v1"]"#;
    assert_eq!(
        classify(positional.as_bytes(), &cfg).err(),
        Some("malformed_result")
    );
}

#[test]
fn distinct_tiers_early_short_circuit_still_validates_trailing_candidates() {
    let cfg = cfg();
    let tail = cfg.tail().expect("test settings fit the byte limit");
    let doc = conversation(&[("user", "hello")]);
    let mut bad_tail = view(0, true, Some(&doc), &[(1, "small"), (2, "large")]);
    let mut extra = Reply::new();
    let mut c_tail = Reply::new();
    c_tail.put(tag::C_MEMBER, &[0xff]).unwrap();
    extra
        .put_pod_tail(
            tag::CANDIDATE,
            &CandidateRec {
                index: 3,
                flags: 0,
                latency_ms: 0,
                budget_remaining_micros: 0,
                error_rate_ppm: 0,
                breaker: 0,
                rate_headroom_ppm: 0,
                latency_p95_ms: 0,
                weight: 1,
                available_concurrency: 1,
            },
            c_tail.as_bytes(),
        )
        .unwrap();
    bad_tail.extend_from_slice(extra.as_bytes());
    assert_eq!(
        crate::routing::prepare(View::new(&bad_tail), &cfg, &tail).err(),
        Some("view_malformed")
    );

    let ok = view(
        0,
        true,
        Some(&doc),
        &[(1, "small"), (2, "large"), (3, "small"), (4, "large")],
    );
    assert!(crate::routing::prepare(View::new(ok.as_slice()), &cfg, &tail).is_ok());
}

#[test]
fn unparsed_distinguishes_supported_and_unsupported_versions_in_single_parse() {
    let cfg = cfg();
    assert_eq!(
        classify(
            br#"{"version":"1","source":"jev","schema":"jev-choice-v1"}"#,
            &cfg
        )
        .err(),
        Some("unsupported_result_schema")
    );
    assert_eq!(
        classify(
            br#"{"version":1,"source":"jev","schema":"jev-choice-v1","label":123}"#,
            &cfg
        )
        .err(),
        Some("malformed_result")
    );
    assert_eq!(
        classify(
            br#"{"version":1,"source":123,"schema":"jev-choice-v1"}"#,
            &cfg
        )
        .err(),
        Some("malformed_result")
    );
}

#[test]
fn classification_matches_source_probability_sum_tolerance() {
    let cfg = cfg();
    for (body, expected) in [
        (
            br#"{"version":1,"label":"hard","confidence":0.9,"probabilities":{"easy":0.105,"hard":0.905},"source":"gemini-decisions","schema":"gemini-choice-v1"}"#.as_slice(),
            Ok("hard"),
        ),
        (
            br#"{"version":1,"label":"hard","confidence":0.9,"probabilities":{"easy":0.095,"hard":0.895},"source":"gemini-decisions","schema":"gemini-choice-v1"}"#.as_slice(),
            Ok("hard"),
        ),
        (
            br#"{"version":1,"label":"hard","confidence":0.9,"probabilities":{"easy":0.12,"hard":0.9},"source":"gemini-decisions","schema":"gemini-choice-v1"}"#.as_slice(),
            Err("invalid_probability_schema"),
        ),
        (
            br#"{"version":1,"label":"hard","confidence":0.9,"probabilities":{"easy":0.100004,"hard":0.9},"source":"nanojev","schema":"nanojev-choice-v1"}"#.as_slice(),
            Ok("hard"),
        ),
        (
            br#"{"version":1,"label":"hard","confidence":0.9,"probabilities":{"easy":0.100004,"hard":0.9},"source":"jev","schema":"jev-choice-v1"}"#.as_slice(),
            Err("invalid_probability_schema"),
        ),
    ] {
        assert_eq!(classify(body, &cfg).map(|tier| &*tier.label), expected);
    }
}

#[test]
fn nanojev_null_confidence_abstains_by_default_and_routes_when_accepted() {
    let default_cfg = cfg();
    let nanojev_null = br#"{"version":1,"label":"easy","confidence":null,"probabilities":{"easy":0.8,"hard":0.2},"source":"nanojev","schema":"nanojev-choice-v1"}"#;
    assert_eq!(
        classify(nanojev_null, &default_cfg).err(),
        Some("missing_confidence")
    );

    let accept_settings = SETTINGS.replacen(
        r#""previous_messages":1,"#,
        r#""previous_messages":1,"missing_confidence":"accept","#,
        1,
    );
    let (accept_cfg, _) = Config::parse(accept_settings.as_bytes()).unwrap();
    assert_eq!(
        classify(nanojev_null, &accept_cfg).map(|tier| &*tier.label),
        Ok("easy")
    );
}
