// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

use super::{Probabilities, Seen, MAX_TIERS};
use busbar_plugin_sdk::hook::{tag, S_CONTENT_TYPE};
use busbar_plugin_sdk::json;
use busbar_plugin_sdk::records::{Reply, Writer};
use busbar_plugin_sdk::typed::hook::View;
use std::borrow::Cow;

#[test]
fn probability_labels_borrow_literals_and_keep_the_first_decoded_duplicate() {
    let parsed: Probabilities<'_> =
        json::parse_str(r#"{"é":0.25,"h\u0061rd":0.25,"easy":0.5,"hard":0}"#).unwrap();
    assert!(parsed.invalid);
    assert_eq!(parsed.values.len(), 3);
    assert!(matches!(&parsed.values[0].0, Cow::Borrowed("easy")));
    assert!(matches!(&parsed.values[1].0, Cow::Owned(label) if label == "hard"));
    assert!(matches!(&parsed.values[2].0, Cow::Borrowed("é")));
    assert_eq!(parsed.values[1].1, 0.25);
}

#[test]
fn probability_storage_stays_inline_at_the_limit() {
    let mut input = String::from("{");
    for i in (0..MAX_TIERS).rev() {
        use std::fmt::Write as _;
        write!(&mut input, r#""tier-{i:02}":0,"#).unwrap();
    }
    input.pop();
    input.push('}');
    let parsed: Probabilities<'_> = json::parse_str(&input).unwrap();
    assert!(!parsed.invalid);
    assert!(!parsed.values.spilled());
    assert_eq!(parsed.values.len(), MAX_TIERS);
    assert!(parsed
        .values
        .iter()
        .all(|(label, _)| matches!(label, Cow::Borrowed(_))));
    assert!(parsed.values.is_sorted_by(|(a, _), (b, _)| a < b));
}

fn read(bytes: &[u8]) -> Result<(Option<String>, Option<Vec<u8>>), &'static str> {
    Seen::read(View::new(bytes), None).map(|seen| {
        (
            seen.content_type.map(str::to_owned),
            seen.content.map(<[u8]>::to_vec),
        )
    })
}

#[test]
fn rejects_conflicting_content_types_and_documents() {
    let mut types = Reply::new();
    types.put_fact_text(S_CONTENT_TYPE, "text/plain").unwrap();
    types.put_fact_text(S_CONTENT_TYPE, "text/example").unwrap();
    assert_eq!(read(types.as_bytes()).err(), Some("view_malformed"));

    let mut documents = Reply::new();
    documents.put(tag::CONTENT, b"sample a").unwrap();
    documents.put(tag::CONTENT, b"sample b").unwrap();
    assert_eq!(read(documents.as_bytes()).err(), Some("view_malformed"));
}

#[test]
fn accepts_matching_content_types_and_documents() {
    let mut records = Reply::new();
    for _ in 0..2 {
        records.put_fact_text(S_CONTENT_TYPE, "text/plain").unwrap();
        records.put(tag::CONTENT, b"sample").unwrap();
        let (content_type, content) = read(records.as_bytes()).unwrap();
        assert_eq!(content_type.as_deref(), Some("text/plain"));
        assert_eq!(content.as_deref(), Some(&b"sample"[..]));
    }
}

#[test]
fn tool_bearing_views_skip_candidate_inspection_while_keeping_outer_validation() {
    use super::{prepare, FIELD_HAS_TOOLS, FIELD_TEXT_COMPLETE, FIELD_TOOL_COUNT};
    use crate::config::Config;
    use crate::fixture::{conversation, view, SETTINGS};
    use busbar_plugin_sdk::hook::CandidateRec;

    let (cfg, tail) = Config::parse(SETTINGS.as_bytes()).unwrap();
    let doc = conversation(&[("user", "latest")]);

    // When tool_count != 0 appears before candidates, candidate inspection is skipped so
    // Seen::read does not scan candidate parts or search tiers.
    let tool_count_view = view(1, true, Some(&doc), &[(9, "small"), (2, "large")]);
    let seen = Seen::read(View::new(&tool_count_view), Some(&cfg)).unwrap();
    assert_eq!(seen.candidates, Ok(false));
    assert_eq!(
        prepare(View::new(&tool_count_view), &cfg, &tail).err(),
        Some("unsupported_tool_projection")
    );

    // When has_tools != 0 appears before a candidate with a malformed nested tail, nested
    // candidate parts are skipped and tool abstention is still returned.
    let head = CandidateRec {
        index: 9,
        flags: 0,
        latency_ms: 0,
        budget_remaining_micros: 0,
        error_rate_ppm: 0,
        breaker: 0,
        rate_headroom_ppm: 0,
        latency_p95_ms: 0,
        weight: 1,
        available_concurrency: 1,
    };
    let mut has_tools_bad_cand = Reply::new();
    has_tools_bad_cand
        .put_pair(tag::P_FIELD, FIELD_HAS_TOOLS, b"1")
        .unwrap();
    has_tools_bad_cand
        .put_pair(tag::P_FIELD, FIELD_TEXT_COMPLETE, b"1")
        .unwrap();
    has_tools_bad_cand
        .put_pod_tail(tag::CANDIDATE, &head, &[1, 2, 3])
        .unwrap();
    let seen = Seen::read(View::new(has_tools_bad_cand.as_bytes()), Some(&cfg)).unwrap();
    assert_eq!(seen.candidates, Ok(false));
    assert_eq!(
        prepare(View::new(has_tools_bad_cand.as_bytes()), &cfg, &tail).err(),
        Some("unsupported_tool_projection")
    );

    // Outer-view validation after skipped candidates is retained and keeps error precedence.
    let mut conflicting_outer = Reply::new();
    conflicting_outer
        .put_pair(tag::P_FIELD, FIELD_TOOL_COUNT, b"1")
        .unwrap();
    conflicting_outer
        .put_pod_tail(tag::CANDIDATE, &head, &[1, 2, 3])
        .unwrap();
    conflicting_outer
        .put_pair(tag::P_FIELD, FIELD_TOOL_COUNT, b"0")
        .unwrap();
    assert_eq!(
        Seen::read(View::new(conflicting_outer.as_bytes()), Some(&cfg)).err(),
        Some("view_malformed")
    );
    assert_eq!(
        prepare(View::new(conflicting_outer.as_bytes()), &cfg, &tail).err(),
        Some("view_malformed")
    );

    let mut truncated_outer = has_tools_bad_cand.as_bytes().to_vec();
    truncated_outer.extend_from_slice(&[1, 2, 3]);
    assert_eq!(
        prepare(View::new(&truncated_outer), &cfg, &tail).err(),
        Some("view_malformed")
    );
}
