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
