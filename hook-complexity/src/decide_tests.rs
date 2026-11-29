// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

use crate::config::Config;
use crate::door::ViewBytes;
use crate::fixture::{conversation, order_of, standard, view, Answer, SETTINGS, STANDARD_REQUEST};
use crate::{decide, Child};
use busbar_plugin_sdk::hook::{tag, CandidateRec};
use busbar_plugin_sdk::records::{Records, Reply, Writer};
use busbar_plugin_sdk::secure::SecureVec;
use busbar_plugin_sdk::typed::{ChildAnswer, NeedErr};
use std::future::Future;
use std::pin::{pin, Pin};
use std::sync::Mutex;
use std::task::{Context, Poll, Waker};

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
    let mut answer = Answer::default();
    let (abstained, polls) = block_on(decide(child, &cfg, &tail, view, &mut answer));
    answer.abstained = abstained.unwrap();
    assert_eq!(answer.opinions, 1, "exactly one opinion");
    (answer, polls)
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
    assert_eq!(asked[0].as_slice(), STANDARD_REQUEST);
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
fn the_child_is_unneeded_without_any_candidate_named_by_a_tier() {
    let child = Scripted::answering(EASY);
    let document = conversation(&[("user", "latest")]);
    for members in [&[][..], &[(0, "medium"), (1, "other")][..]] {
        let bytes = view(0, true, Some(&document), members);
        let (answer, polls) = run(&child, bytes.as_slice());
        assert_eq!(answer.abstained, Some("no_candidates_match_any_tier"));
        assert_eq!(order_of(&answer), None);
        assert_eq!(polls, 1);
    }
    assert!(child.asked.lock().unwrap().is_empty());
}

#[test]
fn the_child_can_choose_a_tier_after_an_unrelated_candidate() {
    let document = conversation(&[("user", "latest")]);
    let bytes = view(0, true, Some(&document), &[(1, "medium"), (8, "large")]);
    let hard = Scripted::answering(&EASY.replace("easy", "hard"));
    let (answer, polls) = run(&hard, bytes.as_slice());
    assert_eq!(answer.abstained, None);
    assert_eq!(order_of(&answer), Some(vec![8]));
    assert_eq!(polls, 2);
    assert_eq!(hard.asked.lock().unwrap().len(), 1);

    let easy = Scripted::answering(EASY);
    let (answer, _) = run(&easy, bytes.as_slice());
    assert_eq!(answer.abstained, Some("no_authorized_candidates"));
    assert_eq!(order_of(&answer), None);
    assert_eq!(easy.asked.lock().unwrap().len(), 1);
}

#[test]
fn the_child_can_choose_a_tier_before_an_unrelated_candidate() {
    let document = conversation(&[("user", "latest")]);
    let bytes = view(0, true, Some(&document), &[(9, "small"), (1, "medium")]);
    let easy = Scripted::answering(EASY);
    let (answer, polls) = run(&easy, bytes.as_slice());
    assert_eq!(answer.abstained, None);
    assert_eq!(order_of(&answer), Some(vec![9]));
    assert_eq!(polls, 2);
    assert_eq!(easy.asked.lock().unwrap().len(), 1);
}

#[test]
fn a_candidate_without_a_member_abstains_before_the_child_even_before_a_match() {
    let child = Scripted::answering(EASY);
    let document = conversation(&[("user", "latest")]);
    let source = view(0, true, Some(&document), &[(2, "large"), (9, "small")]);
    let mut bytes = Reply::new();
    for record in Records::new(&source) {
        let record = record.unwrap();
        if record.tag == tag::CANDIDATE {
            let (head, _) = record.pod_tail::<CandidateRec>().unwrap();
            if head.index == 2 {
                bytes.put_pod(tag::CANDIDATE, &head).unwrap();
                continue;
            }
        }
        bytes.put(record.tag, record.body).unwrap();
    }
    let (answer, polls) = run(&child, bytes.as_bytes());
    assert_eq!(answer.abstained, Some("view_malformed"));
    assert_eq!(order_of(&answer), None);
    assert_eq!(polls, 1);
    assert!(child.asked.lock().unwrap().is_empty());
}

#[test]
fn a_candidate_without_a_member_abstains_before_the_child_even_after_a_match() {
    let child = Scripted::answering(EASY);
    let source = standard();
    let mut bytes = Reply::new();
    for record in Records::new(&source) {
        let record = record.unwrap();
        if record.tag == tag::CANDIDATE {
            let (head, _) = record.pod_tail::<CandidateRec>().unwrap();
            if head.index == 2 {
                bytes.put_pod(tag::CANDIDATE, &head).unwrap();
                continue;
            }
        }
        bytes.put(record.tag, record.body).unwrap();
    }
    let (answer, polls) = run(&child, bytes.as_bytes());
    assert_eq!(answer.abstained, Some("view_malformed"));
    assert_eq!(order_of(&answer), None);
    assert_eq!(polls, 1);
    assert!(child.asked.lock().unwrap().is_empty());
}

#[test]
fn the_request_size_limit_takes_precedence_over_a_disjoint_candidate_set() {
    let child = Scripted::answering(EASY);
    // The message window fits. Appending the classifier model and tiers exceeds the default limit.
    let document = conversation(&[("user", &"a".repeat(16_300))]);
    let bytes = view(0, true, Some(&document), &[(1, "medium")]);
    let (answer, polls) = run(&child, bytes.as_slice());
    assert_eq!(answer.abstained, Some("input_byte_limit"));
    assert_eq!(order_of(&answer), None);
    assert_eq!(polls, 1);
    assert!(child.asked.lock().unwrap().is_empty());
}

#[test]
fn default_max_input_bytes_admits_16384_refuses_16385_and_matches_schema() {
    use busbar_plugin_sdk::json;

    let (cfg, tail) = Config::parse(SETTINGS.as_bytes()).unwrap();
    assert_eq!(cfg.max_input_bytes, 16_384);
    let schema = json::parse_value(include_bytes!("../settings.schema.json"))
        .expect("settings schema must be valid JSON");
    assert_eq!(
        schema
            .get("properties")
            .and_then(|p| p.get("max_input_bytes"))
            .and_then(|p| p.get("default"))
            .and_then(|v| v.as_u64()),
        Some(u64::try_from(cfg.max_input_bytes).unwrap())
    );

    let max_text = cfg.max_input_bytes - tail.len() - (crate::routing::MIN_MESSAGES_BYTES - 1);
    let exact_doc = conversation(&[("user", &"a".repeat(max_text))]);
    let exact_view = view(0, true, Some(&exact_doc), &[(9, "small"), (2, "large")]);
    let child = Scripted::answering(EASY);
    let (answer, polls) = run(&child, exact_view.as_slice());
    assert_eq!(answer.abstained, None);
    assert_eq!(order_of(&answer), Some(vec![9]));
    assert_eq!(polls, 2);
    {
        let asked = child.asked.lock().unwrap();
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].len(), 16_384);
    }

    let over_doc = conversation(&[("user", &"a".repeat(max_text + 1))]);
    let over_view = view(0, true, Some(&over_doc), &[(9, "small"), (2, "large")]);
    let child = Scripted::answering(EASY);
    let (answer, polls) = run(&child, over_view.as_slice());
    assert_eq!(answer.abstained, Some("input_byte_limit"));
    assert_eq!(order_of(&answer), None);
    assert_eq!(polls, 1);
    assert!(child.asked.lock().unwrap().is_empty());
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
    let tools = view(1, true, None, &[]);
    assert_eq!(
        run(&never, tools.as_slice()).0.abstained,
        Some("unsupported_tool_projection")
    );
    assert!(never.asked.lock().unwrap().is_empty());
}

#[test]
fn the_hook_decides_only_on_a_200_child_answer() {
    // Core maps upstream 402, 403, and 429 to NeedErr::Denied (covered above); other non-200
    // statuses reach the hook as ChildAnswer and abstain with classifier_unavailable.
    for status in [201, 204, 400, 500, 502, 503] {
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

#[test]
fn a_host_with_no_child_grant_decides_nothing() {
    let (answer, polls) = run(&Scripted::failing(NeedErr::Denied), standard().as_slice());
    assert_eq!(answer.abstained, Some("child_refused_or_timed_out"));
    assert_eq!(answer.order, None, "no ORDER");
    assert_eq!(polls, 2, "parked once at the child, resumed once");
}

fn run_with<C: Child>(settings: &str, child: &C, view: impl ViewBytes) -> Answer {
    let (cfg, tail) = Config::parse(settings.as_bytes()).unwrap();
    let mut answer = Answer::default();
    let (abstained, _) = block_on(decide(child, &cfg, &tail, view, &mut answer));
    answer.abstained = abstained.unwrap();
    assert_eq!(answer.opinions, 1, "exactly one opinion");
    answer
}

#[test]
fn promise_complexity_classification_prefers_the_operator_mapped_tier_swapped_mapping() {
    let swapped = r#"{"classifier_model":"classifier","previous_messages":1,"tiers":[{"label":"easy","description":"simple","candidates":["large"]},{"label":"hard","description":"complex","candidates":["small"]}]}"#;
    let easy = Scripted::answering(EASY);
    let answer = run_with(swapped, &easy, standard().as_slice());
    assert_eq!(answer.abstained, None);
    assert_eq!(
        order_of(&answer),
        Some(vec![2]),
        "easy -> the mapped member"
    );
    assert_eq!(
        easy.asked.lock().unwrap().len(),
        1,
        "the request is classified"
    );
    let hard = Scripted::answering(&EASY.replace("easy", "hard"));
    let answer = run_with(swapped, &hard, standard().as_slice());
    assert_eq!(answer.abstained, None);
    assert_eq!(
        order_of(&answer),
        Some(vec![9]),
        "hard -> the mapped member"
    );
}

#[test]
fn promise_complexity_classification_each_class_maps_to_its_own_tier_classes_sent_to_classifier() {
    let child = Scripted::answering(EASY);
    let (answer, _) = run(&child, standard().as_slice());
    assert_eq!(order_of(&answer), Some(vec![9]));
    let asked = child.asked.lock().unwrap();
    let body = std::str::from_utf8(&asked[0]).unwrap();
    assert!(body.contains(r#""label":"easy""#) && body.contains(r#""label":"hard""#));
    assert!(
        body.contains(r#""description":"simple""#) && body.contains(r#""description":"complex""#)
    );
}

/// Stub child that replays its first response to model host memoization across failover.
struct Memoised {
    first: Mutex<Option<(u16, String)>>,
    live: Mutex<(u16, String)>,
    asked: Mutex<Vec<Vec<u8>>>,
}
impl Child for Memoised {
    fn ask<'a>(
        &'a self,
        payload: &'a [u8],
    ) -> impl Future<Output = Result<ChildAnswer, NeedErr>> + Send + 'a {
        self.asked.lock().unwrap().push(payload.to_vec());
        let mut first = self.first.lock().unwrap();
        let (status, body) = first
            .get_or_insert_with(|| self.live.lock().unwrap().clone())
            .clone();
        async move {
            Ok(ChildAnswer {
                status,
                body: SecureVec::from(body.into_bytes()),
            })
        }
    }
}

#[test]
fn failover_emits_identical_child_payload_and_reproduces_the_decision() {
    let child = Memoised {
        first: Mutex::new(None),
        live: Mutex::new((200, EASY.to_owned())),
        asked: Mutex::new(Vec::new()),
    };
    let view = standard();
    let (first, _) = run(&child, view.as_slice());
    *child.live.lock().unwrap() = (200, EASY.replace("easy", "hard"));
    let (failover, _) = run(&child, view.as_slice());
    assert_eq!(order_of(&first), Some(vec![9]));
    assert_eq!(
        order_of(&failover),
        order_of(&first),
        "the failover attempt decides as the first did"
    );
    let asked = child.asked.lock().unwrap();
    assert_eq!(asked.len(), 2, "each decision asks once");
    assert_eq!(
        asked[0], asked[1],
        "identical request payload so core's memoization slot applies"
    );
    assert_eq!(asked[0].as_slice(), STANDARD_REQUEST);
}

#[test]
fn admitted_decision_reads_the_view_once_before_dispatch_and_preserves_precedence() {
    use busbar_plugin_sdk::typed::hook::View;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingView<'a> {
        bytes: &'a [u8],
        reads: &'a AtomicUsize,
    }
    impl ViewBytes for CountingView<'_> {
        fn with<R>(&self, f: impl FnOnce(View<'_>) -> R) -> R {
            self.reads.fetch_add(1, Ordering::Relaxed);
            f(View::new(self.bytes))
        }
    }

    let bytes = standard();
    let reads = AtomicUsize::new(0);
    let child = Scripted::answering(EASY);
    let (answer, _) = run(
        &child,
        CountingView {
            bytes: &bytes,
            reads: &reads,
        },
    );
    assert_eq!(order_of(&answer), Some(vec![9]));
    // Once before dispatch (projection + candidate check), once after to write the preference.
    assert_eq!(reads.load(Ordering::Relaxed), 2);

    // A request validation failure still takes precedence over a malformed candidate tail.
    let document = conversation(&[("user", &"a".repeat(16_300))]);
    let source = view(0, true, Some(&document), &[(2, "large")]);
    let mut bad = Reply::new();
    for record in Records::new(&source) {
        let record = record.unwrap();
        if record.tag == tag::CANDIDATE {
            let (head, _) = record.pod_tail::<CandidateRec>().unwrap();
            bad.put_pod(tag::CANDIDATE, &head).unwrap();
            continue;
        }
        bad.put(record.tag, record.body).unwrap();
    }
    let reads = AtomicUsize::new(0);
    let child = Scripted::answering(EASY);
    let (answer, polls) = run(
        &child,
        CountingView {
            bytes: bad.as_bytes(),
            reads: &reads,
        },
    );
    assert_eq!(answer.abstained, Some("input_byte_limit"));
    assert_eq!(polls, 1);
    assert_eq!(reads.load(Ordering::Relaxed), 1);
    assert!(child.asked.lock().unwrap().is_empty());
}

#[test]
fn a_candidate_in_two_tiers_still_differs_from_one_in_a_single_tier() {
    let overlapping = r#"{"classifier_model":"classifier","previous_messages":1,"tiers":[{"label":"easy","description":"simple","candidates":["small","large"]},{"label":"hard","description":"complex","candidates":["large"]}]}"#;
    let hard = Scripted::answering(&EASY.replace("easy", "hard"));
    let answer = run_with(overlapping, &hard, standard().as_slice());
    assert_eq!(answer.abstained, None);
    assert_eq!(order_of(&answer), Some(vec![2]), "hard: only the large one");
    assert_eq!(hard.asked.lock().unwrap().len(), 1);

    let easy = Scripted::answering(EASY);
    let answer = run_with(overlapping, &easy, standard().as_slice());
    assert_eq!(answer.abstained, None);
    assert_eq!(order_of(&answer), Some(vec![9, 2]), "easy: both");
    assert_eq!(easy.asked.lock().unwrap().len(), 1);
}

#[test]
fn uniform_and_single_candidate_views_skip_billable_classifier_dispatch() {
    let doc = conversation(&[("user", "latest")]);
    for candidates in [
        &[(9, "small")][..],
        &[(9, "small"), (2, "small")][..],
        &[(9, "small"), (2, "not-authorized")][..],
    ] {
        let child = Scripted::answering(EASY);
        let bytes = view(0, true, Some(&doc), candidates);
        let (answer, polls) = run(&child, bytes.as_slice());
        assert_eq!(answer.abstained, Some("uniform_candidate_tiers"));
        assert_eq!(order_of(&answer), None);
        assert_eq!(polls, 1);
        assert!(
            child.asked.lock().unwrap().is_empty(),
            "uniform candidate set must not invoke child: {candidates:?}"
        );
    }
}

#[test]
fn request_buffer_is_dropped_before_writing_any_opinion() {
    use crate::routing::Opine;
    use busbar_plugin_sdk::typed::Full;

    struct WipeCheck {
        saw_live_on_write: bool,
        writes: usize,
    }
    impl Opine for WipeCheck {
        fn abstain(&mut self) -> Result<(), Full> {
            self.writes += 1;
            self.saw_live_on_write |= crate::door::request_is_live();
            Ok(())
        }
        fn prioritize(&mut self, _set: impl IntoIterator<Item = u32>) -> Result<(), Full> {
            self.writes += 1;
            self.saw_live_on_write |= crate::door::request_is_live();
            Ok(())
        }
    }

    let (cfg, tail) = Config::parse(SETTINGS.as_bytes()).unwrap();
    for child in [
        Scripted::answering(EASY),
        Scripted::failing(NeedErr::Timeout),
    ] {
        let mut sink = WipeCheck {
            saw_live_on_write: false,
            writes: 0,
        };
        let (res, _) = block_on(decide(
            &child,
            &cfg,
            &tail,
            standard().as_slice(),
            &mut sink,
        ));
        res.unwrap();
        assert_eq!(sink.writes, 1);
        assert!(
            !sink.saw_live_on_write,
            "request SecureVec must be dropped before writing the opinion"
        );
        assert!(!crate::door::request_is_live());
    }
}

#[test]
fn full_opinion_sink_propagates_error_without_swallowing() {
    use crate::routing::Opine;
    use busbar_plugin_sdk::typed::Full;

    struct FullSink;
    impl Opine for FullSink {
        fn abstain(&mut self) -> Result<(), Full> {
            Err(Full)
        }
        fn prioritize(&mut self, _set: impl IntoIterator<Item = u32>) -> Result<(), Full> {
            Err(Full)
        }
    }

    let (cfg, tail) = Config::parse(SETTINGS.as_bytes()).unwrap();
    // Pre-dispatch abstain path.
    let tools = view(1, true, None, &[]);
    let (res, _) = block_on(decide(
        &Scripted::answering(EASY),
        &cfg,
        &tail,
        tools.as_slice(),
        &mut FullSink,
    ));
    assert!(res.is_err(), "pre-dispatch Full must propagate");

    // Post-dispatch abstain path.
    let (res, _) = block_on(decide(
        &Scripted::failing(NeedErr::Timeout),
        &cfg,
        &tail,
        standard().as_slice(),
        &mut FullSink,
    ));
    assert!(res.is_err(), "post-dispatch abstain Full must propagate");

    // Prioritize path.
    let (res, _) = block_on(decide(
        &Scripted::answering(EASY),
        &cfg,
        &tail,
        standard().as_slice(),
        &mut FullSink,
    ));
    assert!(res.is_err(), "prioritize Full must propagate");
}
