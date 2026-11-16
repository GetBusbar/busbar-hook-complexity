// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

use crate::config::Config;
use crate::fixture::{standard, SETTINGS};
use crate::routing::{payload_tail, Verdict};
use crate::{decide, Child, HostChild};
use std::future::Future;
use std::pin::{pin, Pin};
use std::sync::Mutex;
use std::task::{Context, Poll, Waker};

/// Polls `f` to completion on this thread and counts the polls.
fn block_on<T>(f: impl Future<Output = T>) -> (T, usize) {
    let mut f = pin!(f);
    let mut cx = Context::from_waker(Waker::noop());
    let mut polls = 0;
    loop {
        polls += 1;
        if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return (v, polls);
        }
    }
}

/// Pending once, then ready: a child that parks the call and resumes it.
struct Park(bool);
impl Future for Park {
    type Output = ();
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.0 {
            return Poll::Ready(());
        }
        self.0 = true;
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

/// A scripted classifier: answers `reply` after one park and keeps every payload it was asked.
struct Scripted {
    reply: Result<Vec<u8>, &'static str>,
    asked: Mutex<Vec<Vec<u8>>>,
}
impl Scripted {
    fn answering(body: &str) -> Self {
        Scripted {
            reply: Ok(body.as_bytes().to_vec()),
            asked: Mutex::new(Vec::new()),
        }
    }
}
impl Child for Scripted {
    fn ask<'a>(
        &'a self,
        payload: &'a [u8],
    ) -> impl Future<Output = Result<Vec<u8>, &'static str>> + Send + 'a {
        let reply = self.reply.clone();
        self.asked.lock().unwrap().push(payload.to_vec());
        async move {
            Park(false).await;
            reply
        }
    }
}
const EASY: &str =
    r#"{"version":1,"label":"easy","confidence":0.8,"source":"jev","schema":"jev-choice-v1"}"#;

fn run(child: &impl Child, view: &[u8]) -> (Verdict, usize) {
    let cfg = Config::parse(SETTINGS.as_bytes()).unwrap();
    let tail = payload_tail(&cfg);
    block_on(decide(child, &cfg, &tail, view))
}

#[test]
fn the_child_is_asked_once_and_the_tier_orders_its_candidates() {
    let child = Scripted::answering(EASY);
    let (verdict, polls) = run(&child, &standard());
    assert!(matches!(verdict, Verdict::Prioritize(order) if order == [9]));
    assert_eq!(polls, 2, "parked once, resumed once");
    let asked = child.asked.lock().unwrap();
    assert_eq!(asked.len(), 1, "one child submission despite the park");
    assert!(asked[0].starts_with(br#"{"messages":[{"role":"assistant","text":"context"}"#));
    assert!(asked[0].ends_with(br#""model":"classifier","tiers":[{"description":"simple","examples":[],"label":"easy"},{"description":"complex","examples":[],"label":"hard"}],"version":1}"#));
}

#[test]
fn a_refusal_or_a_bad_answer_abstains_and_a_bad_request_never_reaches_the_child() {
    let refused = Scripted {
        reply: Err("child_refused_or_timed_out"),
        asked: Mutex::new(Vec::new()),
    };
    assert!(matches!(
        run(&refused, &standard()).0,
        Verdict::Abstain("child_refused_or_timed_out")
    ));
    let low = Scripted::answering(&EASY.replace("0.8", "0.2"));
    assert!(matches!(
        run(&low, &standard()).0,
        Verdict::Abstain("low_confidence")
    ));
    let never = Scripted::answering(EASY);
    let tools = crate::fixture::view(1, true, None, &[]);
    assert!(matches!(
        run(&never, &tools).0,
        Verdict::Abstain("unsupported_tool_projection")
    ));
    assert!(never.asked.lock().unwrap().is_empty());
}

#[test]
fn until_core_exposes_child_dispatch_the_hook_abstains() {
    assert!(matches!(
        run(&HostChild, &standard()).0,
        Verdict::Abstain("child_dispatch_unavailable")
    ));
}
