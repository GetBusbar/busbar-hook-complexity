// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE COMPLEXITY HOOK'S `decide` HAS A PER-CALL ALLOCATION BUDGET.
//!
//! The counting-allocator tests core carried per crate (`busbar-plane-*/tests/alloc_gate.rs`,
//! `crates/busbar/tests/door_ready_alloc.rs`) were removed when the planes and hooks moved to their
//! own repos. This is that test brought back here, in the same form: its own test binary, a
//! per-thread counter behind a counting `#[global_allocator]` that forwards to `System`, one warm
//! call outside the window, the measured numbers in every failure message, and committed budgets.
//! A raise is the regression unless the commit says in words why.
//!
//! WHAT IS MEASURED: one inline `Plugin::call(slot::DECIDE)` on the linked door, on the test
//! thread (as `tests/door.rs` `Bound::abstains` and the plugin bench cross it), never
//! `HookInstance::decide` (that runs on a dispatcher worker and this counter would read 0). The
//! instance and the frames are built before the window; call 1 is warm and outside it; call 2 is
//! measured. Inline there is no child grant, so `hook_child` refuses and the hook abstains with
//! `child_refused_or_timed_out`; the 100 KiB request is refused before any child call with
//! `input_byte_limit`. Every row asserts the verdict and that reason, so a budget can never be met
//! by refusing earlier.
//!
//! WHAT THE COUNTER SEES: heap calls only (`alloc`, `alloc_zeroed`, `realloc`). `vec![0; N]` lowers
//! to `alloc_zeroed` and shows in `zeroed`; a fill of a fresh heap buffer shows in `bytes` and
//! `largest`. It does not see a stack array (`[0u8; 65_536]` on every poll), which the small-stack
//! guard below covers, nor an in-place re-zero of a held buffer, which no allocator test can see.

mod support;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use busbar_contract::abi::hook::{slot, DecideIn, DecideOut, VERB_ABSTAIN};
use busbar_contract::abi::host::hook::{DecideFrame, DecideView};
use busbar_contract::abi::mechanism::call::{Blob, Outcome, BLOB_JSON};
use busbar_contract::abi::mechanism::lifecycle::{slot as life, OpenIn, OpenOut};
use busbar_contract::abi::sdk::door::blank_out;
use busbar_contract::hooks::{Candidate, PromptProjection, RoutingContext, RoutingRequest};
use busbar_contract::signal::{Signal, SignalBag, SignalValue};
use busbar_plugin_loader::dispatch::kinds::hook::Hook;
use busbar_plugin_loader::dispatch::{
    in_head, load_linked, out_head, Bind, ConnTable, Diagnostic, DispatchConfig, Dispatcher,
    Dropped, EnvelopeSink, Frame, LinkedRow, Metric, Plugin,
};

// ── the counter ──────────────────────────────────────────────────────────────────────────────

thread_local! {
    /// Whether this thread's allocations are being counted.
    static ARMED: Cell<bool> = const { Cell::new(false) };
    /// `alloc` + `alloc_zeroed` + `realloc` calls.
    static ALLOCS: Cell<u64> = const { Cell::new(0) };
    /// `layout.size()` of each, `new_size` for a `realloc`.
    static BYTES: Cell<u64> = const { Cell::new(0) };
    /// `alloc_zeroed` sizes only.
    static ZEROED: Cell<u64> = const { Cell::new(0) };
    /// The largest single size.
    static LARGEST: Cell<u64> = const { Cell::new(0) };
}

/// The system allocator, counting the armed thread's heap calls.
struct Counting;

fn note(size: usize, zeroed: bool) {
    // `try_with`: an allocation during thread teardown must never panic inside the allocator.
    let _ = ARMED.try_with(|armed| {
        if !armed.get() {
            return;
        }
        let size = size as u64;
        let _ = ALLOCS.try_with(|c| c.set(c.get() + 1));
        let _ = BYTES.try_with(|c| c.set(c.get() + size));
        if zeroed {
            let _ = ZEROED.try_with(|c| c.set(c.get() + size));
        }
        let _ = LARGEST.try_with(|c| c.set(c.get().max(size)));
    });
}

// SAFETY: every call is forwarded verbatim to the system allocator; the counters are thread-local
// `Cell`s of plain values, touched only on the allocating thread, and never read or write the memory
// being handed out.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note(layout.size(), false);
        // SAFETY: forwarded as given.
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        note(layout.size(), true);
        // SAFETY: forwarded as given.
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: forwarded as given.
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        note(new_size, false);
        // SAFETY: forwarded as given.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

/// What one measured call cost on this thread.
#[derive(Debug, Clone, Copy)]
struct Cost {
    allocs: u64,
    bytes: u64,
    zeroed: u64,
    largest: u64,
}

/// The heap calls `f` makes on this thread.
fn measure(f: impl FnOnce()) -> Cost {
    for c in [&ALLOCS, &BYTES, &ZEROED, &LARGEST] {
        c.with(|c| c.set(0));
    }
    ARMED.with(|a| a.set(true));
    f();
    ARMED.with(|a| a.set(false));
    Cost {
        allocs: ALLOCS.with(Cell::get),
        bytes: BYTES.with(Cell::get),
        zeroed: ZEROED.with(Cell::get),
        largest: LARGEST.with(Cell::get),
    }
}

// ── the reason the hook logged, read without allocating ─────────────────────────────────────

/// Every reason the hook abstains with, as it logs it.
const REASONS: &[&str] = &[
    "child_refused_or_timed_out",
    "input_byte_limit",
    "input_encoding_failed",
    "child_service_unavailable",
    "invocation_context_unavailable",
    "classifier_unavailable",
    "unsupported_tool_projection",
    "incomplete_text_projection",
    "prompt_not_granted",
    "missing_user_request",
    "unsupported_message_projection",
];

/// Records the last abstain reason the plugin's log carried, as an index into [`REASONS`] (+1;
/// 0 = none). Matching is in place: the sink runs inside the measured window.
#[derive(Default)]
struct ReasonSink(AtomicUsize);

impl EnvelopeSink for ReasonSink {
    fn metric(&self, _: Metric<'_>) {}
    fn diag(&self, d: Diagnostic<'_>) {
        if let Some(i) = REASONS
            .iter()
            .position(|r| d.text.windows(r.len()).any(|w| w == r.as_bytes()))
        {
            self.0.store(i + 1, Ordering::SeqCst);
        }
    }
    fn dropped(&self, _: Dropped) {}
}

impl ReasonSink {
    fn take(&self) -> Option<&'static str> {
        match self.0.swap(0, Ordering::SeqCst) {
            0 => None,
            i => Some(REASONS[i - 1]),
        }
    }
}

// ── the door ─────────────────────────────────────────────────────────────────────────────────

/// A three-tier classification over the pool's members, two turns of history (the bench's).
const SETTINGS: &str = r#"{"classifier_model":"classifier","previous_messages":2,"min_confidence":0.7,"tiers":[{"label":"easy","description":"Short factual lookups, greetings and simple rewrites.","examples":["What is the capital of France?"],"candidates":["small"]},{"label":"medium","description":"Summaries, explanations and routine code edits.","examples":["Summarise this paragraph in two sentences."],"candidates":["mid"]},{"label":"hard","description":"Multi-step reasoning, design and long-document analysis.","examples":["Find the race in this concurrent queue."],"candidates":["large"]}]}"#;

/// The linked door, bound and opened.
struct Bound {
    plugin: Plugin<Hook>,
    sink: Arc<ReasonSink>,
    _dispatcher: Arc<Dispatcher>,
}

fn open() -> Bound {
    let dispatcher = Arc::new(Dispatcher::with_services(
        DispatchConfig::default(),
        Arc::new(support::NoGeneralServices),
        busbar_contract::services::test_caller_binding(),
    ));
    let sink = Arc::new(ReasonSink::default());
    let bind = Bind {
        instance: Arc::from("complexity"),
        max_inflight_cap: 64,
        sink: sink.clone(),
        dispatcher: dispatcher.adopter(),
        conns: ConnTable::NoNeeds,
    };
    let plugin = load_linked::<Hook>(
        &LinkedRow::of(busbar_hook_complexity::linked::door).expect("the door states itself"),
        bind,
    )
    .expect("the door loads");
    let mut f = Frame::new(
        OpenIn {
            head: in_head(),
            host: std::ptr::null(),
            settings: Blob {
                ptr: SETTINGS.as_ptr(),
                len: SETTINGS.len(),
                fmt: BLOB_JSON,
                flags: 0,
            },
            secrets: std::ptr::null(),
            secrets_len: 0,
            generation: 1,
            err_buf: std::ptr::null_mut(),
            err_cap: 0,
        },
        OpenOut {
            head: out_head(),
            instance: std::ptr::null_mut(),
            err_len: 0,
        },
    );
    assert_eq!(plugin.call(life::OPEN, &mut f).outcome, Outcome::Ready);
    Bound {
        plugin,
        sink,
        _dispatcher: dispatcher,
    }
}

/// Text of about `n` bytes: prose lines with the odd quoted phrase, as prompts carry.
fn prose(n: usize) -> String {
    const LINE: &str = "Please review the function below and explain, step by step, why the \
                        \"retry\" loop never exits when the server answers 503.\n";
    LINE.chars().cycle().take(n).collect()
}

/// One chat request of about `size` bytes (a system prompt, a short earlier exchange, then the
/// user's turn carrying the bulk), and the frame lending its view, built as the router builds it.
struct Request {
    system: String,
    messages: Vec<(String, String)>,
}

impl Request {
    fn chat(size: usize) -> Self {
        let system = "You are a careful senior engineer. Answer precisely.".to_string();
        let mut messages = vec![
            (
                "user".to_string(),
                "I have a flaky integration test.".to_string(),
            ),
            (
                "assistant".to_string(),
                "Share the code and the failing output and I will take a look.".to_string(),
            ),
        ];
        let used = system.len() + messages.iter().map(|(_, t)| t.len()).sum::<usize>();
        messages.push(("user".to_string(), prose(size.saturating_sub(used).max(1))));
        Self { system, messages }
    }

    fn frame(&self) -> Arc<DecideFrame> {
        let total_chars = self.system.chars().count()
            + self
                .messages
                .iter()
                .map(|(_, t)| t.chars().count())
                .sum::<usize>();
        let mut signals = SignalBag::new();
        signals.push(Signal::RequestTextComplete, SignalValue::Bool(true));
        let request = RoutingRequest {
            request_id: 1,
            pool: "bench",
            ingress_protocol: "openai",
            requested_model: Some("auto"),
            message_count: self.messages.len() + 1,
            tool_count: 0,
            has_tools: false,
            total_chars,
            system_chars: self.system.chars().count(),
            max_tokens: Some(1024),
            stream: false,
            prompt: Some(PromptProjection {
                system: Some(self.system.as_str().into()),
                messages: self
                    .messages
                    .iter()
                    .map(|(r, t)| (r.as_str().into(), t.as_str().into()))
                    .collect(),
            }),
            identity: None,
            signals,
            session: None,
        };
        let candidates: Vec<Candidate<'_>> = [("small", "oai"), ("mid", "oai"), ("large", "ant")]
            .iter()
            .enumerate()
            .map(|(idx, &(model, provider))| Candidate {
                idx,
                model,
                provider,
                weight: 1,
                context_max: Some(200_000),
                tier: None,
                cost_per_mtok: Some([0.15, 1.0, 15.0][idx]),
                tags: &[],
                latency_ms: Some([180.0, 420.0, 900.0][idx]),
                available_concurrency: 64,
                budget_remaining: None,
                rate_headroom: None,
                signals: SignalBag::new(),
            })
            .collect();
        let ctx = RoutingContext {
            pool: "bench",
            budget_remaining: None,
            budget: &[],
        };
        DecideFrame::first(DecideView::build(&request, &candidates, &ctx))
    }
}

/// One request shape, ready to cross: the frame that owns the view, and two `decide` frames with
/// distinct request ids (call 1 warm, call 2 measured), all built before any window.
struct Prepared {
    _frame: Arc<DecideFrame>,
    calls: [Frame<DecideIn, DecideOut>; 2],
}

fn prepare(size: usize) -> Prepared {
    let frame = Request::chat(size).frame();
    let calls = [1, 2].map(|id| {
        let mut input = frame.input();
        input.request.request_id = id;
        Frame::new(input, blank_out::<DecideOut>())
    });
    Prepared {
        _frame: frame,
        calls,
    }
}

impl Bound {
    /// One inline `decide`; asserts it abstained, and with `reason`.
    fn decide(&self, f: &mut Frame<DecideIn, DecideOut>, reason: &str) {
        let outcome = self.plugin.call(slot::DECIDE, f).outcome;
        assert_eq!(outcome, Outcome::Ready, "decide answered {outcome:?}");
        assert_eq!(
            f.out.verbs, VERB_ABSTAIN,
            "decide answered verbs={:#x}",
            f.out.verbs
        );
        assert_eq!(f.out.order_written, 0);
        assert_eq!(
            self.sink.take(),
            Some(reason),
            "the hook abstained for another reason than the row measures"
        );
    }
}

// ── the budgets ──────────────────────────────────────────────────────────────────────────────

/// A row's ceilings for call 2.
struct Budget {
    allocs: u64,
    bytes: u64,
    largest: u64,
    zeroed: u64,
}

fn row(name: &str, size: usize, reason: &str, budget: &Budget) {
    let bound = open();
    let mut prepared = prepare(size);
    let [warm, measured] = &mut prepared.calls;
    bound.decide(warm, reason);
    let cost = measure(|| {
        let _ = bound.plugin.call(slot::DECIDE, measured);
    });
    // The verdict of the measured call, checked outside the window.
    assert_eq!(measured.out.verbs, VERB_ABSTAIN, "{name}: measured call");
    assert_eq!(bound.sink.take(), Some(reason), "{name}: measured call");
    eprintln!("[alloc] {name}: {cost:?}");
    let over: Vec<String> = [
        ("allocs", cost.allocs, budget.allocs),
        ("bytes", cost.bytes, budget.bytes),
        ("largest", cost.largest, budget.largest),
        ("zeroed", cost.zeroed, budget.zeroed),
    ]
    .iter()
    .filter(|(_, got, max)| got > max)
    .map(|(what, got, max)| format!("{what} {got} > {max}"))
    .collect();
    assert!(
        over.is_empty(),
        "{name}: decide call 2 is over its budget: {} (measured {cost:?})",
        over.join(", ")
    );
}

#[test]
fn decide_1kib_user_message_within_budget() {
    row(
        "1 KiB",
        1024,
        "child_refused_or_timed_out",
        &Budget {
            allocs: 110,
            bytes: 18_432,
            largest: 5_120,
            zeroed: 1_024,
        },
    );
}

#[test]
fn decide_8kib_user_message_within_budget() {
    row(
        "8 KiB",
        8 * 1024,
        "child_refused_or_timed_out",
        &Budget {
            allocs: 113,
            bytes: 32_768,
            largest: 12_288,
            zeroed: 1_024,
        },
    );
}

#[test]
fn decide_100kib_refused_within_budget() {
    row(
        "100 KiB",
        100 * 1024,
        "input_byte_limit",
        &Budget {
            allocs: 114,
            bytes: 16_384,
            largest: 4_096,
            zeroed: 1_024,
        },
    );
}

// ── the small-stack guard ────────────────────────────────────────────────────────────────────
//
// The counter cannot see a stack array: `let mut output = [0u8; 65_536];` zero-fills 64 KiB per
// poll with no heap call. The measured call therefore also runs on a thread whose stack is below
// the 64 KiB such an array needs, so that edit overflows it and the binary aborts ("has overflowed
// its stack"). The canary proves the guard bites without a code change.

#[cfg(target_os = "linux")]
mod small_stack {
    use super::*;

    /// Below the 64 KiB a stack-array output buffer needs, above the inline crossing's own depth.
    const STACK: usize = 48 * 1024;

    /// Lends `T` to one scoped thread. Only the method is used inside the closure, so the closure
    /// captures the whole wrapper (edition 2021 captures fields disjointly otherwise).
    struct Across<T>(T);
    // SAFETY: the borrowed door and frame are used by exactly one thread at a time: the test thread
    // is blocked in `join` for the whole life of the scoped thread.
    unsafe impl<T> Send for Across<T> {}
    impl<T> Across<T> {
        fn get(self) -> T {
            self.0
        }
    }

    /// Call 2 of the 1 KiB row on a `stack` byte stack.
    fn run_on(stack: usize) {
        let bound = open();
        let mut prepared = prepare(1024);
        let [warm, measured] = &mut prepared.calls;
        bound.decide(warm, "child_refused_or_timed_out");
        let lent = Across((&bound, measured));
        std::thread::scope(|s| {
            std::thread::Builder::new()
                .stack_size(stack)
                .spawn_scoped(s, move || {
                    let (bound, measured) = lent.get();
                    bound.decide(measured, "child_refused_or_timed_out");
                })
                .expect("spawn the small-stack thread")
                .join()
                .expect("the small-stack call");
        });
    }

    #[test]
    fn decide_runs_on_a_stack_smaller_than_its_output_buffer() {
        run_on(STACK);
    }

    /// Re-run this binary on one exact `#[ignore]` test; whether it exited cleanly.
    fn child(test: &str, env: Option<(&str, String)>) -> bool {
        let mut cmd = std::process::Command::new(std::env::current_exe().expect("this binary"));
        cmd.args(["--ignored", "--exact", test, "--test-threads=1"]);
        if let Some((k, v)) = env {
            cmd.env(k, v);
        }
        cmd.stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .expect("re-run the test binary")
            .success()
    }

    /// 64 nested 1 KiB frames (64 KiB of stack, no single large local): each level keeps its
    /// own array live across the call below it.
    #[inline(never)]
    fn grow_frames(depth: usize) -> u8 {
        let frame = std::hint::black_box([depth as u8; 1024]);
        let below = if depth == 0 {
            0
        } else {
            grow_frames(depth - 1)
        };
        std::hint::black_box(&frame);
        below.wrapping_add(frame[0])
    }

    /// The canary: a 64 KiB stack frame on the same `STACK`. Must abort.
    #[test]
    #[ignore = "re-executed by small_stack::canary_overflows; aborts the process by design"]
    fn canary() {
        std::thread::Builder::new()
            .stack_size(STACK)
            .spawn(|| {
                std::hint::black_box(grow_frames(64));
            })
            .expect("spawn the canary")
            .join()
            .expect("the canary returned");
    }

    #[test]
    fn canary_overflows() {
        assert!(
            !child("small_stack::canary", None),
            "a 64 KiB stack frame fit on a {STACK}-byte stack: the small-stack guard does not bite"
        );
    }

    /// One probe size, from `BUSBAR_STACK_PROBE`.
    #[test]
    #[ignore = "re-executed by small_stack::stack_depth_is_recorded"]
    fn stack_probe() {
        let kib: usize = std::env::var("BUSBAR_STACK_PROBE")
            .expect("BUSBAR_STACK_PROBE")
            .parse()
            .expect("KiB");
        run_on(kib * 1024);
    }

    /// Records the smallest stack the inline crossing runs on, in the CI log.
    #[test]
    fn stack_depth_is_recorded() {
        let fits: Vec<usize> = [16, 24, 32, 48]
            .into_iter()
            .filter(|kib| {
                child(
                    "small_stack::stack_probe",
                    Some(("BUSBAR_STACK_PROBE", kib.to_string())),
                )
            })
            .collect();
        eprintln!(
            "[stack] the 1 KiB decide crossing fits on: {fits:?} KiB (guard STACK = {} KiB)",
            STACK / 1024
        );
    }
}
