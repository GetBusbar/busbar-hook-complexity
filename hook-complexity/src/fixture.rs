// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Test fixtures: the hook view as core writes it (IF §8.4), built with the SDK's own writer.

use busbar_plugin_abi::fail::fact::{PJ_TEXT_COMPLETE, PJ_TOOL_COUNT};
use busbar_plugin_abi::hook::{tag, CandidateRec};
use busbar_plugin_abi::records::{tag as generic, Reply, Writer};

/// A view with `tools` declared tools, the text-complete fact when `complete`, the CONVERSATION document when
/// given, and one CANDIDATE per `(index, model)`.
pub(crate) fn view(
    tools: u64,
    complete: bool,
    conversation: Option<&str>,
    candidates: &[(u32, &str)],
) -> Vec<u8> {
    let mut w = Reply::new();
    w.put_fact(PJ_TOOL_COUNT, tools).unwrap();
    w.put_fact(PJ_TEXT_COMPLETE, u64::from(complete)).unwrap();
    for (index, model) in candidates {
        let mut tail = Reply::new();
        tail.put_text(tag::C_MODEL, model).unwrap();
        tail.put_text(tag::C_PROVIDER, "provider").unwrap();
        let rec = CandidateRec {
            index: *index,
            flags: 0,
            context_max: 0,
            cost_per_mtok_micros: 0,
            latency_ms: 0,
            budget_remaining_micros: 0,
            error_rate_ppm: 0,
            breaker: 0,
            rate_headroom_ppm: 0,
            _r: 0,
            weight: 1,
            available_concurrency: 1,
        };
        w.put_pod_tail(tag::CANDIDATE, &rec, tail.as_bytes())
            .unwrap();
    }
    if let Some(conversation) = conversation {
        w.put(generic::CONVERSATION, conversation.as_bytes())
            .unwrap();
    }
    w.as_bytes().to_vec()
}

/// A CONVERSATION document of plain-text messages (no characters that need a JSON escape).
pub(crate) fn conversation(messages: &[(&str, &str)]) -> String {
    let items: Vec<String> = messages
        .iter()
        .map(|(role, text)| format!(r#"{{"role":"{role}","content":"{text}"}}"#))
        .collect();
    format!(r#"{{"messages":[{}]}}"#, items.join(","))
}

/// The two-tier settings every test starts from.
pub(crate) const SETTINGS: &str = r#"{"classifier_model":"classifier","previous_messages":1,"tiers":[{"label":"easy","description":"simple","candidates":["small","not-authorized"]},{"label":"hard","description":"complex","candidates":["large"]}]}"#;

/// A complete, tool-free view whose four messages end `user: latest`, `assistant: after`, with two candidates.
pub(crate) fn standard() -> Vec<u8> {
    view(
        0,
        true,
        Some(&conversation(&[
            ("user", "old"),
            ("assistant", "context"),
            ("user", "latest"),
            ("assistant", "after"),
        ])),
        &[(9, "small"), (2, "large")],
    )
}
