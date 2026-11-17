// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

use crate::config::{Config, MissingConfidence};
use crate::fixture::{conversation, standard, view, SETTINGS};
use crate::routing::{classify, payload_from_view, payload_tail, reply, verdict, Bounded, Verdict};
use busbar_plugin_abi::hook::{tag, Verdict as VerdictRec, VERB_ABSTAIN, VERB_PRIORITIZE};
use busbar_plugin_abi::records::Records;

fn cfg() -> Config {
    Config::parse(SETTINGS.as_bytes()).unwrap()
}

fn payload(view: &[u8], cfg: &Config) -> Result<Vec<u8>, &'static str> {
    payload_from_view(view, cfg, &payload_tail(cfg))
}

fn answer(confidence: &str) -> Vec<u8> {
    format!(
        r#"{{"version":1,"label":"easy","confidence":{confidence},"source":"jev","schema":"jev-choice-v1"}}"#
    )
    .into_bytes()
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
}

#[test]
fn classification_malformed_probability_schema_never_becomes_confidence() {
    let mut cfg = cfg();
    cfg.missing_confidence = MissingConfidence::Accept;
    for (probabilities, accepted) in [
        (r#"{"easy":0.9,"hard":0.1}"#, true),
        (r#"{"easy":0.9}"#, false),
        (r#"{"easy":0.9,"hard":0.9}"#, false),
        (r#"{"easy":0.1,"hard":0.9}"#, false),
    ] {
        let bytes = format!(
            r#"{{"version":1,"label":"easy","probabilities":{probabilities},"source":"jev","schema":"jev-choice-v1"}}"#
        );
        assert_eq!(
            classify(bytes.as_bytes(), &cfg).is_ok(),
            accepted,
            "{probabilities}"
        );
    }
    let unknown = br#"{"version":1,"label":"../../arbitrary","confidence":1,"source":"jev","schema":"jev-choice-v1"}"#;
    assert_eq!(classify(unknown, &cfg).unwrap_err(), "unknown_tier");
}

#[test]
fn classification_window_is_latest_user_and_bounded_history() {
    let want = r#"{"messages":[{"role":"assistant","text":"context"},{"role":"user","text":"latest"}],"model":"classifier","tiers":[{"description":"simple","examples":[],"label":"easy"},{"description":"complex","examples":[],"label":"hard"}],"version":1}"#;
    assert_eq!(payload(&standard(), &cfg()).unwrap(), want.as_bytes());
}

#[test]
fn classification_skips_ungranted_incomplete_tool_and_oversize_projections() {
    let cfg = cfg();
    let convo = conversation(&[("user", "latest")]);
    assert_eq!(
        payload(&view(0, true, None, &[]), &cfg),
        Err("prompt_not_granted")
    );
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

const ESCAPES_IN: &str = r#"{"messages":[{"role":"user","content":"a \"quoted\" word\nnext\tline \\ back \u0001\u001f del \u007f café 日本 🎉 </tag>"}]}"#;
const ESCAPES_OUT: &str = "a \\\"quoted\\\" word\\nnext\\tline \\\\ back \\u0001\\u001f del \u{7f} caf\u{e9} \u{65e5}\u{672c} \u{1f389} </tag>";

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
    // The writer never holds more than its bound, however the encoding grows.
    for start in [0, 1, 64, 4_096] {
        let mut out = Bounded::new(start.min(100), 100);
        assert!(out.string(&"\u{1}".repeat(50)).is_err());
        assert!(out.buf.len() <= 100);
        assert!(out.buf.capacity() <= 100);
    }
}

#[test]
fn classification_preference_never_invents_a_candidate() {
    let cfg = cfg();
    let easy = &cfg.tiers[0];
    assert!(matches!(
        verdict(&standard(), easy),
        Verdict::Prioritize(order) if order == [9]
    ));
    let only_large = view(0, true, None, &[(2, "large")]);
    assert!(matches!(
        verdict(&only_large, easy),
        Verdict::Abstain("no_authorized_candidates")
    ));
}

#[test]
fn the_verdict_goes_out_as_verdict_then_order_and_an_abstain_as_verdict_alone() {
    let out = reply(&Verdict::Prioritize(vec![9, 2])).unwrap();
    let mut recs = Records::new(out.as_bytes());
    let head = recs.next().unwrap().unwrap();
    assert_eq!(head.tag, tag::VERDICT);
    let v: VerdictRec = head.pod().unwrap();
    assert_eq!((v.verb, v.reject_status), (VERB_PRIORITIZE, 0));
    let order = recs.next().unwrap().unwrap();
    assert_eq!(order.tag, tag::ORDER);
    assert_eq!(order.body, [9, 0, 0, 0, 2, 0, 0, 0]);
    assert!(recs.next().is_none());

    let out = reply(&Verdict::Abstain("low_confidence")).unwrap();
    let mut recs = Records::new(out.as_bytes());
    let v: VerdictRec = recs.next().unwrap().unwrap().pod().unwrap();
    assert_eq!(v.verb, VERB_ABSTAIN);
    assert!(recs.next().is_none());
}

#[test]
fn priority_boundary_indices_keep_a_flat_order_body() {
    for indices in [vec![], vec![u32::MAX], vec![0, u32::MAX, 1]] {
        let out = reply(&Verdict::Prioritize(indices.clone())).unwrap();
        let mut records = Records::new(out.as_bytes());
        let head = records.next().unwrap().unwrap();
        assert_eq!(head.tag, tag::VERDICT);
        let verdict: VerdictRec = head.pod().unwrap();
        assert_eq!((verdict.verb, verdict.reject_status), (VERB_PRIORITIZE, 0));
        let order = records.next().unwrap().unwrap();
        assert_eq!(order.tag, tag::ORDER);
        let expected: Vec<u8> = indices.iter().flat_map(|i| i.to_le_bytes()).collect();
        assert_eq!(order.body, expected);
        assert!(records.next().is_none());
        assert_eq!(out.as_bytes().len() % 8, 0);
    }
}
