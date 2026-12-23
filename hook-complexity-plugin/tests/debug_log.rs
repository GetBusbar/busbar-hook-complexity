// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Verifies that an abstain logs its reason code at `DEBUG` and nothing else is ever logged.
//! One test in its own binary: the host's log sink and level are process-wide.

mod golden;

use busbar_plugin_sdk::hook::{self as wire, tag, CandidateRec, S_CONTENT_TYPE};
use busbar_plugin_sdk::host::level;
use busbar_plugin_sdk::host_side::host_vt::{set_log_level, set_log_sink};
use busbar_plugin_sdk::need::{need_status, op};
use busbar_plugin_sdk::records::{Reply, Writer};
use std::sync::Mutex;

const SETTINGS: &str = r#"{"classifier_model":"classifier","tiers":[{"label":"easy","description":"simple","candidates":["small"]},{"label":"hard","description":"complex","candidates":["large"]}]}"#;

type Line = (u32, u32, String);

static LINES: Mutex<Vec<Line>> = Mutex::new(Vec::new());

fn record(_slot: Option<u32>, level: u32, error: u32, msg: &str) {
    LINES.lock().unwrap().push((level, error, msg.to_owned()));
}

fn view(candidates: &[(u32, &str)]) -> Vec<u8> {
    let mut w = Reply::new();
    w.put_pair(tag::P_FIELD, "request_text_complete", b"1")
        .unwrap();
    for (index, member) in candidates {
        let mut tail = Reply::new();
        tail.put_text(tag::C_MEMBER, member).unwrap();
        let head = CandidateRec {
            index: *index,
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
        w.put_pod_tail(tag::CANDIDATE, &head, tail.as_bytes())
            .unwrap();
    }
    w.put_fact_text(S_CONTENT_TYPE, "conversation1").unwrap();
    w.put(
        tag::CONTENT,
        br#"{"messages":[{"role":"user","content":"latest"}]}"#,
    )
    .unwrap();
    w.as_bytes().to_vec()
}

/// The lines one call logs with the host at `level`, and the wire it answered.
fn logged(level: u32, point: u32, view: &[u8], confidence: &str) -> (Vec<Line>, String) {
    set_log_level(level);
    LINES.lock().unwrap().clear();
    let body = format!(
        r#"{{"version":1,"label":"easy","confidence":{confidence},"source":"jev","schema":"jev-choice-v1"}}"#
    );
    let wire = golden::hook(
        &busbar_hook_complexity::PLUGIN,
        SETTINGS.as_bytes(),
        &[(point, view)],
        |_| golden::need_res(op::CHILD, need_status::OK, 200, body.as_bytes(), &[]),
    );
    (std::mem::take(&mut *LINES.lock().unwrap()), wire)
}

#[test]
fn an_abstain_logs_its_reason_at_debug_and_an_order_logs_nothing() {
    set_log_sink(record);
    let two = view(&[(9, "small"), (2, "large")]);
    let uniform = view(&[(9, "small")]);

    for (point, view, confidence, reason) in [
        (
            wire::POINT_ROUTE,
            &uniform,
            "0.9",
            "uniform_candidate_tiers",
        ),
        (wire::POINT_ROUTE, &two, "0.2", "low_confidence"),
        (wire::POINT_NOTIFY, &two, "0.9", "point_not_served"),
    ] {
        let (lines, wire) = logged(level::DEBUG, point, view, confidence);
        assert_eq!(
            lines,
            [(level::DEBUG, 0, reason.to_owned())],
            "one line, the reason alone:\n{wire}"
        );
        let (lines, _) = logged(level::INFO, point, view, confidence);
        assert!(lines.is_empty(), "{reason} below DEBUG: {lines:?}");
    }

    let (lines, wire) = logged(level::DEBUG, wire::POINT_ROUTE, &two, "0.9");
    assert!(
        wire.contains(
            "\non_io.0.1 0 1001000008000000020000000000000011010000040000000900000000000000\n"
        ),
        "expected ORDER [9]:\n{wire}"
    );
    assert!(lines.is_empty(), "an ORDER has no reason to log: {lines:?}");
}
