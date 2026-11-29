// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

use super::Seen;
use busbar_plugin_sdk::hook::{tag, S_CONTENT_TYPE};
use busbar_plugin_sdk::records::{Reply, Writer};
use busbar_plugin_sdk::typed::hook::View;

fn read(bytes: &[u8]) -> Result<(Option<String>, Option<Vec<u8>>), &'static str> {
    Seen::read(View::new(bytes)).map(|seen| {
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
