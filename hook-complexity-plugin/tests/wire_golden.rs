// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The plugin's wire, byte for byte: the golden transcript (`wire_golden.txt`) of every crossing core makes into this
//! image (describe, check, open under valid and refused settings, every `on_io` over typical, empty and malformed
//! views at every point, and each answer the CHILD step can give) was recorded from the image before its port to the
//! typed interface, and the image must answer exactly it. A changed byte fails here with the transcript.

mod golden;

use busbar_plugin_sdk::hook::{self as wire, tag, CandidateRec, S_CONTENT_TYPE};
use busbar_plugin_sdk::need::{need_status, op};
use busbar_plugin_sdk::records::{Reply, Writer};

const SETTINGS: &str = r#"{"classifier_model":"classifier","previous_messages":1,"tiers":[{"label":"easy","description":"simple","candidates":["small","not-authorized"]},{"label":"hard","description":"complex","candidates":["large"]}]}"#;

fn head(index: u32) -> CandidateRec {
    CandidateRec {
        index,
        flags: 0,
        latency_ms: 0,
        budget_remaining_micros: 0,
        error_rate_ppm: 0,
        breaker: 0,
        rate_headroom_ppm: 0,
        latency_p95_ms: 0,
        weight: 1,
        available_concurrency: 1,
    }
}

/// A view: the projection fields, the content, then one CANDIDATE per `(index, member)`.
fn view(
    tools: &str,
    complete: &str,
    conversation: Option<&str>,
    candidates: &[(u32, &str)],
) -> Reply {
    let mut w = Reply::new();
    w.put_pair(tag::P_FIELD, "tool_count", tools.as_bytes())
        .unwrap();
    w.put_pair(tag::P_FIELD, "request_text_complete", complete.as_bytes())
        .unwrap();
    for (index, member) in candidates {
        let mut tail = Reply::new();
        tail.put_text(tag::C_MEMBER, member).unwrap();
        tail.put_text(tag::C_PROVIDER, "provider").unwrap();
        w.put_pod_tail(tag::CANDIDATE, &head(*index), tail.as_bytes())
            .unwrap();
    }
    if let Some(conversation) = conversation {
        w.put_fact_text(S_CONTENT_TYPE, "conversation1").unwrap();
        w.put(tag::CONTENT, conversation.as_bytes()).unwrap();
    }
    w
}

fn convo(messages: &[(&str, &str)]) -> String {
    let items: Vec<String> = messages
        .iter()
        .map(|(role, text)| format!(r#"{{"role":"{role}","content":"{text}"}}"#))
        .collect();
    format!(r#"{{"messages":[{}]}}"#, items.join(","))
}

const TWO: [(u32, &str); 2] = [(9, "small"), (2, "large")];

/// Every shape of view the plugin is called with.
fn views() -> Vec<(u32, Vec<u8>)> {
    let standard = convo(&[
        ("user", "old"),
        ("assistant", "context"),
        ("user", "latest"),
        ("assistant", "after"),
    ]);
    let ok = |document: &str| view("0", "1", Some(document), &TWO).as_bytes().to_vec();
    let route = wire::POINT_ROUTE;
    let mut out = vec![
        (route, ok(&standard)),
        (route, ok(&convo(&[("user", "latest")]))),
        (route, ok(&convo(&[("assistant", "only")]))),
        (route, ok(&convo(&[("system", "x"), ("user", "y")]))),
        (route, ok(&convo(&[("user", "")]))),
        (
            route,
            ok(r#"{"messages":[{"role":"user","content":[{"type":"image"}]}]}"#),
        ),
        (
            route,
            ok(
                r#"{"messages":[{"role":"user","content":[{"type":"image"}]},{"role":"user","content":"b"}]}"#,
            ),
        ),
        (
            route,
            ok(r#"{"messages":[{"role":"user","content":"a\n\"q\"\\ \u0001 é 😀"}]}"#),
        ),
        (
            route,
            ok(r#"{"tools":[],"messages":[{"role":"user","content":"latest"}]}"#),
        ),
        (
            route,
            ok(r#"{"messages":[{"role":"user","content":"latest"}],"tools":[{"name":"x"}]}"#),
        ),
        (
            route,
            ok(r#"{"messages":[{"role":"user","content":"a","role":"user"}]}"#),
        ),
        (
            route,
            ok(r#"{"messages":[{"role":"user","content":"a"}],"messages":[]}"#),
        ),
        (
            route,
            ok(r#"{"messages":[{"role":"user","content":"a"}]} trailing"#),
        ),
        (route, ok("not json")),
        (route, ok("")),
        (route, ok(&convo(&[("user", &"a".repeat(300))]))),
        (route, ok(&convo(&[("user", &"b".repeat(16_300))]))),
        (route, ok(&convo(&[("user", &"c".repeat(70_000))]))),
        (
            route,
            ok(&convo(&[
                ("user", "1"),
                ("user", "2"),
                ("user", "3"),
                ("assistant", "4"),
            ])),
        ),
        // The projection around the content.
        (route, view("0", "1", None, &TWO).as_bytes().to_vec()),
        (
            route,
            view("0", "0", Some(&standard), &TWO).as_bytes().to_vec(),
        ),
        (
            route,
            view("2", "1", Some(&standard), &TWO).as_bytes().to_vec(),
        ),
        (
            route,
            view("x", "1", Some(&standard), &TWO).as_bytes().to_vec(),
        ),
        (
            route,
            view("0", "1", Some(&standard), &[]).as_bytes().to_vec(),
        ),
        (
            route,
            view("0", "1", Some(&standard), &[(1, "medium"), (8, "large")])
                .as_bytes()
                .to_vec(),
        ),
        (
            route,
            view(
                "0",
                "1",
                Some(&standard),
                &[(1, "small"), (8, "small"), (3, "not-authorized")],
            )
            .as_bytes()
            .to_vec(),
        ),
        (
            route,
            view(
                "0",
                "1",
                Some(&standard),
                &[(u32::MAX, "small"), (0, "small")],
            )
            .as_bytes()
            .to_vec(),
        ),
    ];
    // Duplicate and conflicting fields, a second content, another content type.
    let mut dup = view("0", "1", Some(&standard), &TWO);
    dup.put_pair(tag::P_FIELD, "tool_count", b"0").unwrap();
    out.push((route, dup.as_bytes().to_vec()));
    let mut clash = view("0", "1", Some(&standard), &TWO);
    clash.put_pair(tag::P_FIELD, "tool_count", b"1").unwrap();
    out.push((route, clash.as_bytes().to_vec()));
    let mut two_docs = view("0", "1", Some(&standard), &TWO);
    two_docs.put(tag::CONTENT, b"{}").unwrap();
    out.push((route, two_docs.as_bytes().to_vec()));
    let mut same_doc = view("0", "1", Some(&standard), &TWO);
    same_doc.put(tag::CONTENT, standard.as_bytes()).unwrap();
    out.push((route, same_doc.as_bytes().to_vec()));
    let mut other_type = view("0", "1", None, &TWO);
    other_type
        .put_fact_text(S_CONTENT_TYPE, "text/plain")
        .unwrap();
    other_type.put(tag::CONTENT, standard.as_bytes()).unwrap();
    out.push((route, other_type.as_bytes().to_vec()));
    let mut two_types = view("0", "1", Some(&standard), &TWO);
    two_types
        .put_fact_text(S_CONTENT_TYPE, "text/plain")
        .unwrap();
    out.push((route, two_types.as_bytes().to_vec()));
    let mut has_tools = view("0", "1", Some(&standard), &TWO);
    has_tools.put_pair(tag::P_FIELD, "has_tools", b"1").unwrap();
    out.push((route, has_tools.as_bytes().to_vec()));
    let mut other_field = view("0", "1", Some(&standard), &TWO);
    other_field.put_pair(tag::P_FIELD, "other", b"zz").unwrap();
    other_field.put_fact(wire::S_ATTEMPT, 2).unwrap();
    out.push((route, other_field.as_bytes().to_vec()));
    // A candidate with two members, none, bad text, and a bad frame.
    for nested in [
        vec![("m", "small"), ("m", "small")],
        vec![("p", "provider")],
    ] {
        let mut w = view("0", "1", Some(&standard), &[(2, "large")]);
        let mut tail = Reply::new();
        for (kind, text) in nested {
            let t = if kind == "m" {
                tag::C_MEMBER
            } else {
                tag::C_PROVIDER
            };
            tail.put_text(t, text).unwrap();
        }
        w.put_pod_tail(tag::CANDIDATE, &head(9), tail.as_bytes())
            .unwrap();
        out.push((route, w.as_bytes().to_vec()));
    }
    let mut bad_member = view("0", "1", Some(&standard), &[(2, "large")]);
    let mut tail = Reply::new();
    tail.put(tag::C_MEMBER, &[0xff]).unwrap();
    bad_member
        .put_pod_tail(tag::CANDIDATE, &head(9), tail.as_bytes())
        .unwrap();
    out.push((route, bad_member.as_bytes().to_vec()));
    let mut cut = view("0", "1", Some(&standard), &TWO).as_bytes().to_vec();
    cut.truncate(cut.len() - 3);
    out.push((route, cut));
    let mut bad_tail = view("0", "1", Some(&standard), &[(2, "large")]);
    let mut tail = Reply::new();
    tail.put_text(tag::C_MEMBER, "small").unwrap();
    let mut tail = tail.as_bytes().to_vec();
    tail.extend_from_slice(&[1, 2, 3]);
    bad_tail
        .put_pod_tail(tag::CANDIDATE, &head(9), &tail)
        .unwrap();
    out.push((route, bad_tail.as_bytes().to_vec()));
    out.push((route, vec![1, 2, 3]));
    out.push((route, Vec::new()));
    let mut bad_content_type = Reply::new();
    bad_content_type
        .put(busbar_plugin_sdk::records::tag::FACT_TEXT, &[0xff; 16])
        .unwrap();
    out.push((route, bad_content_type.as_bytes().to_vec()));
    let mut bad_utf8_doc = view("0", "1", None, &TWO);
    bad_utf8_doc
        .put_fact_text(S_CONTENT_TYPE, "conversation1")
        .unwrap();
    bad_utf8_doc.put(tag::CONTENT, &[b'{', 0xff, b'}']).unwrap();
    out.push((route, bad_utf8_doc.as_bytes().to_vec()));
    // The other points and an unknown one: no opinion.
    for point in [wire::POINT_REWRITE, wire::POINT_NOTIFY, 9] {
        out.push((point, ok(&standard)));
        out.push((point, Vec::new()));
    }
    out
}

/// Settings core can bind.
fn settings() -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> = vec![SETTINGS.as_bytes().to_vec()];
    for (from, to) in [
        (r#""previous_messages":1,"#, ""),
        (r#""previous_messages":1,"#, r#""previous_messages":0,"#),
        (
            r#""previous_messages":1,"#,
            r#""previous_messages":32,"max_input_bytes":600,"#,
        ),
        (
            r#""previous_messages":1,"#,
            r#""previous_messages":2,"max_input_bytes":65536,"missing_confidence":"accept","min_confidence":0.9,"#,
        ),
    ] {
        out.push(SETTINGS.replacen(from, to, 1).into_bytes());
    }
    for bad in [
        "{}",
        "",
        "{ not json",
        r#"{"classifier_model":"c","a_newer_setting":true,"tiers":[{"label":"a","description":"d","candidates":["x"]},{"label":"b","description":"d","candidates":["y"]}]}"#,
        r#"{"classifier_model":"c","tiers":[{"label":"a","description":"d","candidates":["x"]}]}"#,
        r#"{"classifier_model":"","tiers":[{"label":"a","description":"d","candidates":["x"]},{"label":"b","description":"d","candidates":["y"]}]}"#,
        r#"{"classifier_model":"c","max_input_bytes":255,"tiers":[{"label":"a","description":"d","candidates":["x"]},{"label":"b","description":"d","candidates":["y"]}]}"#,
        r#"{"classifier_model":"c","max_input_bytes":260,"tiers":[{"label":"a","description":"dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd","candidates":["x"]},{"label":"b","description":"d","candidates":["y"]}]}"#,
        r#"{"classifier_model":"c","min_confidence":2,"tiers":[{"label":"a","description":"d","candidates":["x"]},{"label":"b","description":"d","candidates":["y"]}]}"#,
        r#"{"classifier_model":"c","previous_messages":33,"tiers":[{"label":"a","description":"d","candidates":["x"]},{"label":"b","description":"d","candidates":["y"]}]}"#,
        r#"{"classifier_model":"c","tiers":[{"label":"a","description":"d","candidates":["x"]},{"label":"a","description":"d","candidates":["y"]}]}"#,
        r#"{"classifier_model":"c","tiers":[{"label":"a","description":"d","candidates":[]},{"label":"b","description":"d","candidates":["y"]}]}"#,
        "[1]",
    ] {
        out.push(bad.as_bytes().to_vec());
    }
    out
}

/// The classifier answers the CHILD step can give: a body under a route status, or a step that failed.
fn answers() -> Vec<Vec<u8>> {
    let choice = |label: &str, confidence: &str| {
        format!(
            r#"{{"version":1,"label":"{label}","confidence":{confidence},"source":"jev","schema":"jev-choice-v1"}}"#
        )
    };
    let body = |status: u64, text: &str| {
        golden::need_res(op::CHILD, need_status::OK, status, text.as_bytes(), &[])
    };
    let mut out = vec![
        body(200, &choice("easy", "0.8")),
        body(200, &choice("hard", "0.8")),
        body(200, &choice("easy", "0.2")),
        body(200, &choice("easy", "0.7")),
        body(200, &choice("easy", "1.5")),
        body(200, &choice("medium", "0.9")),
        body(
            200,
            r#"{"version":1,"label":"easy","source":"jev","schema":"jev-choice-v1"}"#,
        ),
        body(
            200,
            r#"{"version":1,"label":"hard","confidence":0.95,"probabilities":{"easy":0.05,"hard":0.95},"source":"nanojev","schema":"nanojev-choice-v1"}"#,
        ),
        body(
            200,
            r#"{"version":1,"label":"easy","confidence":0.95,"probabilities":{"easy":0.05,"hard":0.95},"source":"jev","schema":"jev-choice-v1"}"#,
        ),
        body(
            200,
            r#"{"version":1,"label":"easy","confidence":0.9,"probabilities":{"easy":0.9},"source":"jev","schema":"jev-choice-v1"}"#,
        ),
        body(
            200,
            r#"{"version":2,"label":"easy","confidence":0.9,"source":"jev","schema":"jev-choice-v1"}"#,
        ),
        body(
            200,
            r#"{"version":1,"label":"easy","confidence":0.9,"source":"jev","schema":"nanojev-choice-v1"}"#,
        ),
        body(
            200,
            r#"{"version":1,"label":"easy","confidence":0.9,"source":"jev","schema":"jev-choice-v1","extra":1}"#,
        ),
        body(200, "not json"),
        body(200, ""),
        body(204, &choice("easy", "0.9")),
        body(429, &choice("easy", "0.9")),
        body(500, ""),
    ];
    for status in [
        need_status::DENIED,
        need_status::UNAVAILABLE,
        need_status::TIMEOUT,
        need_status::LIMIT,
        need_status::INVALID,
    ] {
        out.push(golden::need_res(op::CHILD, status, 0, &[], &[]));
    }
    out
}

#[test]
fn the_wire_is_the_recorded_golden() {
    let views = views();
    let calls: Vec<(u32, &[u8])> = views.iter().map(|(p, v)| (*p, v.as_slice())).collect();
    let mut wire = String::new();
    // Every settings document is described, checked and opened; the refused ones stop there.
    for settings in settings() {
        wire.push_str("# settings ");
        wire.push_str(&String::from_utf8_lossy(&settings));
        wire.push('\n');
        wire += &golden::hook(&busbar_hook_complexity::PLUGIN, &settings, &[], |_| {
            Vec::new()
        });
    }
    // Every view under the first two answers, and the views that reach the child under every answer.
    let few: Vec<(u32, &[u8])> = [0, 1, 7, 24, 25].iter().map(|&n| calls[n]).collect();
    for (n, answer) in answers().iter().enumerate() {
        wire.push_str("# child answer ");
        wire.push_str(&n.to_string());
        wire.push('\n');
        let picked = if n < 2 { &calls } else { &few };
        wire += &golden::hook(
            &busbar_hook_complexity::PLUGIN,
            SETTINGS.as_bytes(),
            picked,
            |_| answer.clone(),
        );
    }
    // The other settings under one answer, for the window and the byte limit.
    for settings in settings().iter().skip(1).take(4) {
        wire.push_str("# window ");
        wire.push_str(&String::from_utf8_lossy(settings));
        wire.push('\n');
        wire += &golden::hook(&busbar_hook_complexity::PLUGIN, settings, &calls, |_| {
            answers()[0].clone()
        });
    }
    assert!(
        wire == std::hint::black_box(include_str!("wire_golden.txt")),
        "the wire moved; this image answers:\n<<<GOLDEN\n{wire}GOLDEN>>>"
    );
}

#[test]
fn mixed_tier_wire_records_two_index_order() {
    let standard = convo(&[
        ("user", "old"),
        ("assistant", "context"),
        ("user", "latest"),
        ("assistant", "after"),
    ]);
    let mixed = view(
        "0",
        "1",
        Some(&standard),
        &[(1, "small"), (3, "large"), (8, "small")],
    );
    let wire = golden::hook(
        &busbar_hook_complexity::PLUGIN,
        SETTINGS.as_bytes(),
        &[(wire::POINT_ROUTE, mixed.as_bytes())],
        |_| answers()[0].clone(),
    );
    assert!(
        wire.contains(
            "\non_io.0.1 0 1001000008000000020000000000000011010000080000000100000008000000\n"
        ),
        "expected two-index ORDER [1, 8] in wire:\n{wire}"
    );
}

#[test]
fn out_lease_accepts_max_capacity_buffer() {
    use busbar_plugin_sdk::ffi::host::OutLease;
    use busbar_plugin_sdk::ffi::image::Admitted;
    use busbar_plugin_sdk::host::Host;
    use busbar_plugin_sdk::host_side::host_vt::{host, CryptoOut, HostCrypto, Req, StreamDigest};
    use busbar_plugin_sdk::types::Status;

    struct DummyCrypto;
    impl HostCrypto for DummyCrypto {
        fn crypto(_: &Req<'_>) -> CryptoOut {
            CryptoOut::written(0, |_| Err(1))
        }
        fn random(_: &mut [u8]) -> Result<(), u32> {
            Err(1)
        }
        fn hmac_sha256_parts(_: &[u8], _: &[&[u8]]) -> Result<[u8; 32], u32> {
            Err(1)
        }
        fn digest_stream(_: u32) -> Result<Box<dyn StreamDigest>, u32> {
            Err(1)
        }
    }
    static TEST_HOST: Host = host::<DummyCrypto>();
    let image = Admitted::linked(&busbar_hook_complexity::PLUGIN).expect("a linked image");
    let mut lease = OutLease::new(vec![0; golden::MAX_OUT], golden::MAX_OUT).expect("max lease");
    assert_eq!(image.describe(&TEST_HOST, &mut lease), Status::OK);
    let (_, len) = lease.into_buf();
    assert!(len > 0);
}
