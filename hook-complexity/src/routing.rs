// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

use crate::config::{Config, MissingConfidence};
use busbar_contract::abi::sdk::hook::{Decoded, Verdict};
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeMap;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Classification {
    version: u32,
    label: String,
    confidence: Option<f64>,
    probabilities: Option<BTreeMap<String, f64>>,
    source: String,
    schema: String,
}
/// The serialised part of every payload that is fixed for an instance: the
/// classifier model, the tiers and the version, written after the messages
/// (`serde_json` writes object keys in sorted order: messages, model, tiers,
/// version). Built once at open; settings are immutable per instance.
pub(crate) fn payload_tail(cfg: &Config) -> Result<Vec<u8>, &'static str> {
    let tiers: Vec<_> = cfg
        .tiers
        .iter()
        .map(|t| json!({"label":t.label,"description":t.description,"examples":t.examples}))
        .collect();
    let mut tail =
        serde_json::to_vec(&json!({"version":1,"model":cfg.classifier_model,"tiers":tiers}))
            .map_err(|_| "input_encoding_failed")?;
    // `{"model":...}` becomes `,"model":...}` after the messages array.
    *tail.first_mut().ok_or("input_encoding_failed")? = b',';
    Ok(tail)
}

pub(crate) fn payload(
    view: &Decoded<'_>,
    cfg: &Config,
    tail: &[u8],
) -> Result<Vec<u8>, &'static str> {
    if view.has_tools {
        return Err("unsupported_tool_projection");
    }
    if view
        .signals
        .get(busbar_contract::signal::Signal::RequestTextComplete)
        != Some(&busbar_contract::signal::SignalValue::Bool(true))
    {
        return Err("incomplete_text_projection");
    }
    let prompt = view.prompt.as_ref().ok_or("prompt_not_granted")?;
    let last = prompt
        .messages
        .iter()
        .rposition(|(role, _)| role == "user")
        .ok_or("missing_user_request")?;
    let start = last.saturating_sub(cfg.previous_messages);
    let selected = &prompt.messages[start..=last];
    if selected
        .iter()
        .any(|(role, text)| !matches!(role.as_ref(), "user" | "assistant") || text.is_empty())
    {
        return Err("unsupported_message_projection");
    }
    let estimate: usize = selected.iter().map(|(r, t)| r.len() + t.len() + 20).sum();
    let mut bytes = Vec::with_capacity(16 + estimate + estimate / 8 + tail.len());
    bytes.extend_from_slice(br#"{"messages":["#);
    for (n, (role, text)) in selected.iter().enumerate() {
        if n > 0 {
            bytes.push(b',');
        }
        bytes.extend_from_slice(br#"{"role":"#);
        serde_json::to_writer(&mut bytes, &**role).map_err(|_| "input_encoding_failed")?;
        bytes.extend_from_slice(br#","text":"#);
        serde_json::to_writer(&mut bytes, &**text).map_err(|_| "input_encoding_failed")?;
        bytes.push(b'}');
    }
    bytes.push(b']');
    bytes.extend_from_slice(tail);
    if bytes.len() > cfg.max_input_bytes {
        return Err("input_byte_limit");
    }
    Ok(bytes)
}
pub(crate) fn classify(bytes: &[u8], cfg: &Config) -> Result<String, &'static str> {
    let value: Classification = serde_json::from_slice(bytes).map_err(|_| "malformed_result")?;
    if value.version != 1
        || !matches!(
            (value.source.as_str(), value.schema.as_str()),
            ("jev", "jev-choice-v1") | ("nanojev", "nanojev-choice-v1")
        )
    {
        return Err("unsupported_result_schema");
    }
    if !cfg.tiers.iter().any(|t| t.label == value.label) {
        return Err("unknown_tier");
    }
    if let Some(probabilities) = value.probabilities {
        if probabilities.len() != cfg.tiers.len()
            || cfg
                .tiers
                .iter()
                .any(|t| !probabilities.contains_key(&t.label))
            || probabilities
                .values()
                .any(|p| !p.is_finite() || !(0.0..=1.0).contains(p))
            || (probabilities.values().sum::<f64>() - 1.0).abs() > 1e-6
        {
            return Err("invalid_probability_schema");
        }
        if probabilities
            .values()
            .any(|p| *p > probabilities[&value.label])
        {
            return Err("choice_contradicts_probabilities");
        }
    }
    match value.confidence {
        Some(c) if !c.is_finite() || !(0.0..=1.0).contains(&c) => Err("invalid_confidence"),
        Some(c) if c < cfg.min_confidence => Err("low_confidence"),
        None if matches!(cfg.missing_confidence, MissingConfidence::Abstain) => {
            Err("missing_confidence")
        }
        _ => Ok(value.label),
    }
}
pub(crate) fn verdict(label: &str, view: &Decoded<'_>, cfg: &Config) -> Verdict {
    let Some(tier) = cfg.tiers.iter().find(|t| t.label == label) else {
        return Verdict::Abstain;
    };
    let selected: Vec<_> = view
        .candidates
        .iter()
        .filter(|c| tier.candidates.iter().any(|m| m == c.model.as_ref()))
        .map(|c| c.idx)
        .collect();
    if selected.is_empty() {
        tracing::debug!(reason = "no_authorized_candidates", "complexity abstained");
        Verdict::Abstain
    } else {
        Verdict::Prioritize(selected)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn cfg() -> Config {
        Config::parse(r#"{"classifier_model":"classifier","tiers":[{"label":"easy","description":"simple","candidates":["small"]},{"label":"hard","description":"complex","candidates":["large"]}]}"#).unwrap()
    }
    #[test]
    fn classification_confidence_threshold_is_inclusive_and_missing_abstains() {
        let cfg = cfg();
        for (confidence, accepted) in [
            (json!(0.69), false),
            (json!(0.7), true),
            (json!(0.71), true),
            (json!(null), false),
            (json!(1.1), false),
            (json!(-0.1), false),
        ] {
            let bytes=serde_json::to_vec(&json!({"version":1,"label":"easy","confidence":confidence,"source":"jev","schema":"jev-choice-v1"})).unwrap();
            assert_eq!(classify(&bytes, &cfg).is_ok(), accepted);
        }
    }
    #[test]
    fn classification_malformed_probability_schema_never_becomes_confidence() {
        let mut cfg = cfg();
        cfg.missing_confidence = MissingConfidence::Accept;
        for (probabilities, accepted) in [
            (json!({"easy":0.9,"hard":0.1}), true),
            (json!({"easy":0.9}), false),
            (json!({"easy":0.9,"hard":0.9}), false),
        ] {
            let bytes=serde_json::to_vec(&json!({"version":1,"label":"easy","probabilities":probabilities,"source":"jev","schema":"jev-choice-v1"})).unwrap();
            assert_eq!(classify(&bytes, &cfg).is_ok(), accepted);
        }
        let bytes=br#"{"version":1,"label":"../../arbitrary","confidence":1,"source":"jev","schema":"jev-choice-v1"}"#;
        assert!(classify(bytes, &cfg).is_err());
        let bytes=br#"{"version":1,"label":"easy","confidence":NaN,"source":"jev","schema":"jev-choice-v1"}"#;
        assert!(classify(bytes, &cfg).is_err());
    }
}

#[cfg(test)]
mod projection_tests {
    use super::*;
    use busbar_contract::abi::sdk::hook::{DecodedCandidate, Prompt};
    use busbar_contract::signal::{Signal, SignalBag, SignalValue};
    fn config() -> Config {
        Config::parse(r#"{"classifier_model":"classifier","previous_messages":1,"tiers":[{"label":"easy","description":"simple","candidates":["small","not-authorized"]},{"label":"hard","description":"complex","candidates":["large"]}]}"#).unwrap()
    }
    fn view() -> Decoded<'static> {
        let mut signals = SignalBag::new();
        signals.push(Signal::RequestTextComplete, SignalValue::Bool(true));
        Decoded {
            request_id: 1,
            pool: "pool".into(),
            ingress_dialect: "text".into(),
            message_count: 4,
            total_chars: 20,
            max_tokens: None,
            has_tools: false,
            stream: false,
            signals,
            prompt: Some(Prompt {
                system: None,
                messages: vec![
                    ("user".into(), "old".into()),
                    ("assistant".into(), "context".into()),
                    ("user".into(), "latest".into()),
                    ("assistant".into(), "after".into()),
                ],
                body: None,
            }),
            user: None,
            candidates: vec![candidate(9, "small"), candidate(2, "large")],
            budget_remaining: None,
            budget: vec![],
            session: None,
        }
    }
    fn candidate(idx: usize, model: &'static str) -> DecodedCandidate<'static> {
        DecodedCandidate {
            idx,
            model: model.into(),
            provider: "provider".into(),
            weight: 1,
            context_max: None,
            tier: None,
            cost_per_mtok: None,
            tags: vec![],
            latency_ms: None,
            available_concurrency: 1,
            budget_remaining: None,
            rate_headroom: None,
            signals: SignalBag::new(),
        }
    }
    #[test]
    fn classification_window_is_latest_user_and_bounded_history() {
        let cfg = config();
        let view = view();
        let bytes = payload(&view, &cfg, &payload_tail(&cfg).unwrap()).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            value["messages"],
            json!([{"role":"assistant","text":"context"},{"role":"user","text":"latest"}])
        );
        assert!(value["tiers"][0].get("candidates").is_none());
    }
    #[test]
    fn classification_skips_ungranted_incomplete_tool_and_oversize_projections() {
        let cfg = config();
        let mut v = view();
        v.prompt = None;
        assert_eq!(
            payload(&v, &cfg, &payload_tail(&cfg).unwrap()),
            Err("prompt_not_granted")
        );
        let mut v = view();
        v.signals = SignalBag::new();
        assert_eq!(
            payload(&v, &cfg, &payload_tail(&cfg).unwrap()),
            Err("incomplete_text_projection")
        );
        let mut v = view();
        v.has_tools = true;
        assert_eq!(
            payload(&v, &cfg, &payload_tail(&cfg).unwrap()),
            Err("unsupported_tool_projection")
        );
        let mut v = view();
        v.prompt.as_mut().unwrap().messages[2].1 = "a".repeat(65_536).into();
        assert_eq!(
            payload(&v, &cfg, &payload_tail(&cfg).unwrap()),
            Err("input_byte_limit")
        );
    }
    #[test]
    fn classification_preference_never_invents_a_candidate() {
        let cfg = config();
        let mut v = view();
        assert_eq!(verdict("easy", &v, &cfg), Verdict::Prioritize(vec![9]));
        v.candidates.remove(0);
        assert_eq!(verdict("easy", &v, &cfg), Verdict::Abstain);
        assert_eq!(verdict("malicious-target", &v, &cfg), Verdict::Abstain);
    }
}

/// W8: the tiers text is fixed for the life of an instance, so a request's
/// payload costs only its messages, never a rebuild of every tier.
#[cfg(test)]
#[allow(unsafe_code)]
mod payload_cost_tests {
    use super::*;
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    struct Counting;
    thread_local! {
        static COUNTING: Cell<bool> = const { Cell::new(false) };
        static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
    }
    // SAFETY: forwards to the system allocator; only counts this thread's calls.
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            if COUNTING.with(Cell::get) {
                ALLOCATIONS.with(|n| n.set(n.get() + 1));
            }
            // SAFETY: the caller's layout contract is forwarded unchanged.
            unsafe { System.alloc(layout) }
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            // SAFETY: `ptr` came from `alloc` above with this layout.
            unsafe { System.dealloc(ptr, layout) }
        }
        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
            if COUNTING.with(Cell::get) {
                ALLOCATIONS.with(|n| n.set(n.get() + 1));
            }
            // SAFETY: forwarded unchanged.
            unsafe { System.realloc(ptr, layout, size) }
        }
    }
    #[global_allocator]
    static ALLOCATOR: Counting = Counting;

    fn allocations(f: impl FnOnce()) -> usize {
        ALLOCATIONS.with(|n| n.set(0));
        COUNTING.with(|c| c.set(true));
        f();
        COUNTING.with(|c| c.set(false));
        ALLOCATIONS.with(Cell::get)
    }

    fn many_tiers() -> Config {
        let tiers: Vec<_> = (0..32)
            .map(|t| {
                json!({
                    "label": format!("tier-{t}"),
                    "description": format!("tier {t} \"quoted\""),
                    "examples": (0..16).map(|e| format!("example {e} of {t}")).collect::<Vec<_>>(),
                    "candidates": [format!("model-{t}")],
                })
            })
            .collect();
        Config::parse(
            &json!({"classifier_model":"classifier","max_input_bytes":65_536,"tiers":tiers})
                .to_string(),
        )
        .unwrap()
    }

    fn view() -> Decoded<'static> {
        use busbar_contract::abi::sdk::hook::Prompt;
        use busbar_contract::signal::{Signal, SignalBag, SignalValue};
        let mut signals = SignalBag::new();
        signals.push(Signal::RequestTextComplete, SignalValue::Bool(true));
        Decoded {
            request_id: 1,
            pool: "pool".into(),
            ingress_dialect: "text".into(),
            message_count: 1,
            total_chars: 5,
            max_tokens: None,
            has_tools: false,
            stream: false,
            signals,
            prompt: Some(Prompt {
                system: None,
                messages: vec![("user".into(), "hello \"there\"\n".into())],
                body: None,
            }),
            user: None,
            candidates: vec![],
            budget_remaining: None,
            budget: vec![],
            session: None,
        }
    }

    /// The bytes the classifier child has always been sent for this view.
    fn reference(view: &Decoded<'_>, cfg: &Config) -> Vec<u8> {
        let prompt = view.prompt.as_ref().unwrap();
        let messages: Vec<_> = prompt
            .messages
            .iter()
            .map(|(role, text)| json!({"role":role,"text":text}))
            .collect();
        let tiers: Vec<_> = cfg
            .tiers
            .iter()
            .map(|t| json!({"label":t.label,"description":t.description,"examples":t.examples}))
            .collect();
        serde_json::to_vec(
            &json!({"version":1,"model":cfg.classifier_model,"messages":messages,"tiers":tiers}),
        )
        .unwrap()
    }

    #[test]
    fn complexity_payload_bytes_are_unchanged() {
        let (cfg, view) = (many_tiers(), view());
        assert_eq!(
            payload(&view, &cfg, &payload_tail(&cfg).unwrap()).unwrap(),
            reference(&view, &cfg)
        );
    }

    #[test]
    fn complexity_payload_does_not_rebuild_tiers_per_request() {
        let (cfg, view) = (many_tiers(), view());
        let tail = payload_tail(&cfg).unwrap();
        let _ = payload(&view, &cfg, &tail).unwrap();
        let n = allocations(|| {
            let _ = payload(&view, &cfg, &tail).unwrap();
        });
        assert!(
            n <= 8,
            "one request payload over 32 fixed tiers made {n} allocations"
        );
    }
}
