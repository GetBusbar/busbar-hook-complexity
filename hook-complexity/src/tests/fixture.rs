// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Test fixtures: the hook view as core writes it (IF §8.4), built with the SDK's own writer.

use crate::door::ViewBytes;
use crate::routing::{Abstained, Opine, FIELD_TEXT_COMPLETE, FIELD_TOOL_COUNT, READS_CONTENT_TYPE};
use busbar_plugin_sdk::hook::{tag, CandidateRec, S_CONTENT_TYPE};
use busbar_plugin_sdk::records::{Reply, Writer};
use busbar_plugin_sdk::typed::hook::View;
use busbar_plugin_sdk::typed::Full;

/// A test's view is plain bytes; production reads core's lent bytes.
impl ViewBytes for &[u8] {
    fn with<R>(&self, f: impl FnOnce(View<'_>) -> R) -> R {
        f(View::new(self))
    }
}

/// The opinion a test records: what the pure half asked the sink for.
#[derive(Default)]
pub(crate) struct Answer {
    /// The PRIORITIZE order, when one was given.
    pub order: Option<Vec<u32>>,
    /// How many opinions were given (exactly one, or the sink was misused).
    pub opinions: usize,
    pub abstained: Abstained,
}

impl Opine for Answer {
    fn abstain(&mut self) -> Result<(), Full> {
        self.opinions += 1;
        Ok(())
    }
    fn prioritize(&mut self, set: impl IntoIterator<Item = u32>) -> Result<(), Full> {
        self.opinions += 1;
        self.order = Some(set.into_iter().collect());
        Ok(())
    }
}

/// The ORDER indices of a PRIORITIZE answer; `None` for any other answer.
pub(crate) fn order_of(answer: &Answer) -> Option<Vec<u32>> {
    answer.order.clone()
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
