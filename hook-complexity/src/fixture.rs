// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Test fixtures: the hook view as core writes it (IF §8.4), built with the SDK's own writer.

use crate::door::ViewBytes;
use crate::routing::{Answer, FIELD_TEXT_COMPLETE, FIELD_TOOL_COUNT, READS_CONTENT_TYPE};
use busbar_plugin_abi::hook::{tag, CandidateRec, Verdict, S_CONTENT_TYPE, VERB_PRIORITIZE};
use busbar_plugin_abi::records::{Records, Reply, Writer};

/// A test's view is plain bytes; production reads a `ChainBytes`.
impl ViewBytes for &[u8] {
    fn with<R>(&self, f: impl FnOnce(&[u8]) -> R) -> R {
        f(self)
    }
}

/// The ORDER indices of a PRIORITIZE answer (VERDICT, then ORDER, nothing after); `None` for any other answer.
pub(crate) fn order_of(answer: &Answer) -> Option<Vec<u32>> {
    let mut recs = Records::new(answer.records.as_bytes());
    let head = recs.next()?.ok()?;
    let verdict: Verdict = head.pod().ok()?;
    if head.tag != tag::VERDICT || (verdict.verb, verdict.reject_status) != (VERB_PRIORITIZE, 0) {
        return None;
    }
    let order = recs.next()?.ok()?;
    let (words, trailing_bytes) = order.body.as_chunks::<4>();
    if order.tag != tag::ORDER || !trailing_bytes.is_empty() || recs.next().is_some() {
        return None;
    }
    Some(words.iter().map(|word| u32::from_le_bytes(*word)).collect())
}

/// A view with `tools` declared tools and the text-complete field when `complete` (projection fields), the
/// content document of the type this hook reads when given, and one CANDIDATE per `(index, member)`.
pub(crate) fn view(
    tools: u64,
    complete: bool,
    conversation: Option<&str>,
    candidates: &[(u32, &str)],
) -> Vec<u8> {
    let mut w = Reply::new();
    w.put_pair(tag::P_FIELD, FIELD_TOOL_COUNT, tools.to_string().as_bytes())
        .unwrap();
    w.put_pair(
        tag::P_FIELD,
        FIELD_TEXT_COMPLETE,
        u64::from(complete).to_string().as_bytes(),
    )
    .unwrap();
    for (index, member) in candidates {
        let mut tail = Reply::new();
        tail.put_text(tag::C_MEMBER, member).unwrap();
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
            latency_p95_ms: 0,
            weight: 1,
            available_concurrency: 1,
        };
        w.put_pod_tail(tag::CANDIDATE, &rec, tail.as_bytes())
            .unwrap();
    }
    if let Some(conversation) = conversation {
        w.put_fact_text(S_CONTENT_TYPE, READS_CONTENT_TYPE).unwrap();
        w.put(tag::CONTENT, conversation.as_bytes()).unwrap();
    }
    w.as_bytes().to_vec()
}

/// A content document of plain-text messages (no characters that need a JSON escape).
pub(crate) fn conversation(messages: &[(&str, &str)]) -> String {
    let items: Vec<String> = messages
        .iter()
        .map(|(role, text)| format!(r#"{{"role":"{role}","content":"{text}"}}"#))
        .collect();
    format!(r#"{{"messages":[{}]}}"#, items.join(","))
}

/// The two-tier settings every test starts from.
pub(crate) const SETTINGS: &str = r#"{"classifier_model":"classifier","previous_messages":1,"tiers":[{"label":"easy","description":"simple","candidates":["small","not-authorized"]},{"label":"hard","description":"complex","candidates":["large"]}]}"#;

pub(crate) const STANDARD_REQUEST: &[u8] = br#"{"messages":[{"role":"assistant","text":"context"},{"role":"user","text":"latest"}],"model":"classifier","tiers":[{"description":"simple","examples":[],"label":"easy"},{"description":"complex","examples":[],"label":"hard"}],"version":1}"#;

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
