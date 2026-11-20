// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

use crate::config::Config;
use crate::door::ViewBytes;
use crate::fixture::{order_of, standard, SETTINGS};
use crate::routing::Answer;
use crate::{decide, Child};
use busbar_plugin_abi::need::need::{ChildAnswer, NeedErr};
use busbar_plugin_abi::secure::SecureVec;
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

/// A scripted core CHILD step: answers `reply` (the child route's status and body, or the Need error) after one
/// park and keeps every payload it was asked.
struct Scripted {
    reply: Result<(u16, Vec<u8>), NeedErr>,
    asked: Mutex<Vec<Vec<u8>>>,
}
impl Scripted {
    fn answering(body: &str) -> Self {
        Self::status(200, body)
    }
    fn status(status: u16, body: &str) -> Self {
        Scripted {
            reply: Ok((status, body.as_bytes().to_vec())),
            asked: Mutex::new(Vec::new()),
        }
    }
    fn failing(err: NeedErr) -> Self {
        Scripted {
            reply: Err(err),
            asked: Mutex::new(Vec::new()),
        }
    }
}
impl Child for Scripted {
    fn ask<'a>(
        &'a self,
        payload: &'a [u8],
    ) -> impl Future<Output = Result<ChildAnswer, NeedErr>> + Send + 'a {
        let reply = self.reply.clone().map(|(status, body)| ChildAnswer {
            status,
            body: SecureVec::from(body),
        });
        self.asked.lock().unwrap().push(payload.to_vec());
        async move {
            Park(false).await;
            reply
        }
    }
}
const EASY: &str =
    r#"{"version":1,"label":"easy","confidence":0.8,"source":"jev","schema":"jev-choice-v1"}"#;

fn run<C: Child>(child: &C, view: impl ViewBytes) -> (Answer, usize) {
    let (cfg, tail) = Config::parse(SETTINGS.as_bytes()).unwrap();
    let (answer, polls) = block_on(decide(child, &cfg, &tail, view));
    (answer.unwrap(), polls)
}

#[test]
fn the_child_is_asked_once_and_the_tier_orders_its_candidates() {
    let child = Scripted::answering(EASY);
    let (answer, polls) = run(&child, standard().as_slice());
    assert_eq!(order_of(&answer), Some(vec![9]));
    assert_eq!(answer.abstained, None);
    assert_eq!(polls, 2, "parked once, resumed once");
    let asked = child.asked.lock().unwrap();
    assert_eq!(asked.len(), 1, "one child submission despite the park");
    assert!(asked[0].starts_with(br#"{"messages":[{"role":"assistant","text":"context"}"#));
    assert!(asked[0].ends_with(br#""model":"classifier","tiers":[{"description":"simple","examples":[],"label":"easy"},{"description":"complex","examples":[],"label":"hard"}],"version":1}"#));
}

#[test]
fn the_hook_decides_an_easy_request_to_the_small_pool_and_a_hard_one_not() {
    let easy = Scripted::answering(EASY);
    let (answer, _) = run(&easy, standard().as_slice());
    assert_eq!(answer.abstained, None);
    assert_eq!(
        order_of(&answer),
        Some(vec![9]),
        "easy: the small member only"
    );
    let hard = Scripted::answering(&EASY.replace("easy", "hard"));
    let (answer, _) = run(&hard, standard().as_slice());
    assert_eq!(answer.abstained, None);
    assert_eq!(
        order_of(&answer),
        Some(vec![2]),
        "hard: never the small member"
    );
}

#[test]
fn a_refusal_or_a_bad_answer_abstains_and_a_bad_request_never_reaches_the_child() {
    for err in [
        NeedErr::Denied,
        NeedErr::Limit,
        NeedErr::Timeout,
        NeedErr::Unavailable,
    ] {
        let refused = Scripted::failing(err);
        let (answer, _) = run(&refused, standard().as_slice());
        assert_eq!(
            answer.abstained,
            Some("child_refused_or_timed_out"),
            "{err:?}"
        );
        assert_eq!(order_of(&answer), None, "{err:?}");
        assert_eq!(refused.asked.lock().unwrap().len(), 1, "{err:?}");
    }
    let low = Scripted::answering(&EASY.replace("0.8", "0.2"));
    assert_eq!(
        run(&low, standard().as_slice()).0.abstained,
        Some("low_confidence")
    );
    let never = Scripted::answering(EASY);
    let tools = crate::fixture::view(1, true, None, &[]);
    assert_eq!(
        run(&never, tools.as_slice()).0.abstained,
        Some("unsupported_tool_projection")
    );
    assert!(never.asked.lock().unwrap().is_empty());
}

/// Only a 200 from the child route is a classification: an easy body under any other status never routes to
/// the small member.
#[test]
fn the_hook_decides_only_on_a_200_child_answer() {
    for status in [201, 204, 400, 429, 500, 503] {
        let child = Scripted::status(status, EASY);
        let (answer, _) = run(&child, standard().as_slice());
        assert_eq!(
            answer.abstained,
            Some("classifier_unavailable"),
            "status {status}"
        );
        assert_eq!(order_of(&answer), None, "status {status}");
    }
}

/// A host whose binding carries no `child_dispatch` grant answers DENIED: the hook abstains with the VERDICT
/// alone and orders nothing.
#[test]
fn a_host_with_no_child_grant_decides_nothing() {
    let (answer, polls) = run(&Scripted::failing(NeedErr::Denied), standard().as_slice());
    assert_eq!(answer.abstained, Some("child_refused_or_timed_out"));
    assert_eq!(answer.records.as_bytes().len(), 16, "VERDICT alone");
    assert_eq!(polls, 2, "parked once at the child, resumed once");
}
