// SPDX-License-Identifier: Apache-2.0
//! The classification child call parks and resumes once, through the linked door and the dropped-in
//! cdylib, driven through the safe test host (`busbar_plugin_test`). Moved here unchanged in its
//! assertions from `tests/door.rs`, whose other test still needs rows the host does not have yet.
use std::sync::Arc;
mod support;

use busbar_contract::abi::host::hook::{DecideFrame, DecideView};
use busbar_contract::abi::mechanism::call::Outcome;
use busbar_contract::hooks::{Candidate, RoutingContext, RoutingRequest};
use busbar_contract::SignalBag;
use busbar_plugin_test::{Host, Image};

/// The linked door (`false`) or the dropped-in cdylib (`true`), as an image.
fn image(dropped: bool) -> Image<busbar_plugin_test::Hook> {
    if dropped {
        Image::cdylib(
            "busbar_hook_complexity_plugin",
            busbar_hook_complexity::linked::door,
        )
    } else {
        Image::linked(busbar_hook_complexity::linked::door)
    }
}

/// A host whose dispatcher serves no general host service.
fn host() -> Host {
    Host::new(busbar_contract::services::test_caller_binding())
        .services(Arc::new(support::NoGeneralServices))
}

/// One `decide` over two candidates, idx 0 cheaper and idx 1 faster: the order written.
fn request_frame(complete: bool) -> Arc<DecideFrame> {
    let request = RoutingRequest {
        request_id: 1,
        pool: "p",
        ingress_protocol: "wire-a",
        requested_model: None,
        message_count: 1,
        tool_count: 0,
        has_tools: false,
        total_chars: 10,
        system_chars: 0,
        max_tokens: None,
        stream: false,
        prompt: complete.then(|| busbar_contract::hooks::PromptProjection {
            system: None,
            messages: vec![("user".into(), "hello".into())],
        }),
        identity: None,
        signals: {
            let mut signals = SignalBag::new();
            if complete {
                signals.push(
                    busbar_contract::signal::Signal::RequestTextComplete,
                    busbar_contract::signal::SignalValue::Bool(true),
                );
            }
            signals
        },
        session: None,
    };
    let candidate = |idx, cost, latency| Candidate {
        idx,
        model: if idx == 0 { "small" } else { "large" },
        provider: "p",
        weight: 1,
        context_max: None,
        tier: None,
        cost_per_mtok: Some(cost),
        tags: &[],
        latency_ms: Some(latency),
        available_concurrency: 1,
        budget_remaining: None,
        rate_headroom: None,
        signals: {
            use busbar_contract::signal::route_cost::{append, Term};
            let mut signals = SignalBag::new();
            append(
                &mut signals,
                [Term {
                    class: "work",
                    price_per_unit: Some(cost),
                    expected_units: 1.0,
                }],
            );
            signals
        },
    };
    let candidates = [candidate(0, 1.0, 900.0), candidate(1, 9.0, 10.0)];
    let ctx = RoutingContext {
        pool: "p",
        budget_remaining: None,
        budget: &[],
    };
    DecideFrame::first(DecideView::build(&request, &candidates, &ctx))
}

const SETTINGS: &str = r#"{"classifier_model":"classifier","tiers":[{"label":"easy","description":"simple","candidates":["small"]},{"label":"hard","description":"complex","candidates":["large"]}]}"#;

#[derive(Debug, Default)]
struct PendingClassification(std::sync::atomic::AtomicUsize);
impl busbar_contract::services::HookChildInvocation for PendingClassification {
    fn request(
        &self,
        caller: &busbar_contract::services::Caller,
        payload: Vec<u8>,
        later: busbar_contract::services::Later,
    ) -> busbar_contract::services::Ran {
        assert_eq!(
            caller.kind(),
            busbar_contract::abi::mechanism::KindCode::Hook
        );
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let request: serde_json::Value = serde_json::from_slice(&payload).unwrap();
        assert_eq!(request["model"], "classifier");
        assert_eq!(
            request["messages"],
            serde_json::json!([{"role":"user","text":"hello"}])
        );
        let mut answer = busbar_contract::services::Stored::ready(200);
        answer.bytes=br#"{"version":1,"label":"easy","confidence":0.8,"source":"jev","schema":"jev-choice-v1"}"#.to_vec();
        std::thread::spawn(move || {
            later(answer);
        });
        busbar_contract::services::Ran::Later
    }
}
#[tokio::test]
async fn classification_child_parks_and_resumes_once_through_both_doors() {
    use busbar_contract::hook_calls::{Answered, HookCalls};
    for dropped in [false, true] {
        let hook = host()
            .hook(image(dropped), "complexity", SETTINGS.as_bytes())
            .unwrap();
        let child = Arc::new(PendingClassification::default());
        let frame = request_frame(true).with_child(Some(child.clone()));
        match hook.decide(frame, std::time::Duration::from_secs(2)).await {
            Answered::Answer {
                outcome,
                out,
                frame,
                ..
            } => {
                assert_eq!(outcome, Outcome::Ready);
                assert_eq!(
                    out.verbs,
                    busbar_contract::abi::hook::VERB_PRIORITIZE,
                    "dropped={dropped} child calls={}",
                    child.0.load(std::sync::atomic::Ordering::SeqCst)
                );
                assert_eq!(frame.order(out.order_written), vec![0]);
            }
            other => panic!("classification did not complete: {other:?}"),
        }
        assert_eq!(
            child.0.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "one child service submission despite pending/resume"
        );
    }
}
