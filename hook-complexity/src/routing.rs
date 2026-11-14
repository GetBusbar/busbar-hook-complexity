// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

use crate::config::{Config, MissingConfidence, Tier};
use busbar_contract::abi::sdk::hook::{Decoded, Verdict};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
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
pub(crate) fn payload(view: &Decoded<'_>, cfg: &Config) -> Result<Vec<u8>, &'static str> {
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
    // The encoding is never shorter than the selected text, so a request whose text alone is past
    // the bound is refused before anything is allocated or encoded.
    let raw = selected
        .iter()
        .map(|(role, text)| role.len() + text.len())
        .sum::<usize>();
    if raw > cfg.max_input_bytes {
        return Err("input_byte_limit");
    }
    let request = ChildRequest {
        messages: Messages(selected),
        model: &cfg.classifier_model,
        tiers: Tiers(&cfg.tiers),
        version: 1,
    };
    let mut out = Bounded {
        buf: Vec::with_capacity(estimate(raw, selected.len(), cfg).min(cfg.max_input_bytes)),
        cap: cfg.max_input_bytes,
    };
    match serde_json::to_writer(&mut out, &request) {
        Ok(()) => Ok(out.buf),
        Err(e) if e.is_io() => Err("input_byte_limit"),
        Err(_) => Err("input_encoding_failed"),
    }
}
/// The encoded size to reserve up front: the text, the request's fixed structure, and room for
/// the escapes prose carries (quotes, newlines), so the one reservation usually suffices.
fn estimate(raw: usize, messages: usize, cfg: &Config) -> usize {
    const HEAD: usize = r#"{"messages":[],"model":"","tiers":[],"version":1}"#.len();
    const MESSAGE: usize = r#"{"role":"","text":""},"#.len();
    const TIER: usize = r#"{"description":"","examples":[],"label":""},"#.len();
    let tiers = cfg
        .tiers
        .iter()
        .map(|t| {
            TIER + t.label.len()
                + t.description.len()
                + t.examples.iter().map(|e| e.len() + 3).sum::<usize>()
        })
        .sum::<usize>();
    let text = raw + tiers + cfg.classifier_model.len();
    HEAD + messages * MESSAGE + text + text / 8
}
/// The child request, in the key order (sorted) and the bytes of the `serde_json::json!` tree it
/// replaces, borrowed from the view and the configuration instead of copied into a tree.
#[derive(Serialize)]
struct ChildRequest<'a> {
    messages: Messages<'a>,
    model: &'a str,
    tiers: Tiers<'a>,
    version: u32,
}
struct Messages<'a>(&'a [(Cow<'a, str>, Cow<'a, str>)]);
impl Serialize for Messages<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(self.0.iter().map(|(role, text)| Message { role, text }))
    }
}
#[derive(Serialize)]
struct Message<'a> {
    role: &'a str,
    text: &'a str,
}
struct Tiers<'a>(&'a [Tier]);
impl Serialize for Tiers<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(self.0.iter().map(|t| TierView {
            description: &t.description,
            examples: &t.examples,
            label: &t.label,
        }))
    }
}
#[derive(Serialize)]
struct TierView<'a> {
    description: &'a str,
    examples: &'a [String],
    label: &'a str,
}
/// A writer that refuses, before copying, any byte past `cap`, and never holds more than `cap`.
struct Bounded {
    buf: Vec<u8>,
    cap: usize,
}
impl std::io::Write for Bounded {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let needed = self.buf.len() + data.len();
        if needed > self.cap {
            return Err(std::io::ErrorKind::FileTooLarge.into());
        }
        if needed > self.buf.capacity() {
            let grown = (2 * self.buf.capacity()).max(needed).min(self.cap);
            self.buf.reserve_exact(grown - self.buf.len());
        }
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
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
    let mut verdict = Verdict::Prioritize(Vec::with_capacity(view.candidates.len()));
    let Verdict::Prioritize(selected) = &mut verdict else {
        return Verdict::Abstain;
    };
    selected.extend(
        view.candidates
            .iter()
            .filter(|c| tier.candidates.iter().any(|m| m == c.model.as_ref()))
            .map(|c| c.idx),
    );
    if selected.is_empty() {
        tracing::debug!(reason = "no_authorized_candidates", "complexity abstained");
        Verdict::Abstain
    } else {
        verdict
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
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
    use serde_json::json;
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
        let bytes = payload(&view, &cfg).unwrap();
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
        assert_eq!(payload(&v, &cfg), Err("prompt_not_granted"));
        let mut v = view();
        v.signals = SignalBag::new();
        assert_eq!(payload(&v, &cfg), Err("incomplete_text_projection"));
        let mut v = view();
        v.has_tools = true;
        assert_eq!(payload(&v, &cfg), Err("unsupported_tool_projection"));
        let mut v = view();
        v.prompt.as_mut().unwrap().messages[2].1 = "a".repeat(65_536).into();
        assert_eq!(payload(&v, &cfg), Err("input_byte_limit"));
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

    /// Dev's encoder (`json!` tree, `to_vec`, then the bound), the oracle the bytes must equal.
    fn oracle(view: &Decoded<'_>, cfg: &Config) -> Result<Vec<u8>, &'static str> {
        let prompt = view.prompt.as_ref().unwrap();
        let last = prompt
            .messages
            .iter()
            .rposition(|(role, _)| role == "user")
            .unwrap();
        let start = last.saturating_sub(cfg.previous_messages);
        let messages: Vec<_> = prompt.messages[start..=last]
            .iter()
            .map(|(role, text)| json!({"role":role,"text":text}))
            .collect();
        let tiers: Vec<_> = cfg
            .tiers
            .iter()
            .map(|t| json!({"label":t.label,"description":t.description,"examples":t.examples}))
            .collect();
        let bytes = serde_json::to_vec(
            &json!({"version":1,"model":cfg.classifier_model,"messages":messages,"tiers":tiers}),
        )
        .map_err(|_| "input_encoding_failed")?;
        if bytes.len() > cfg.max_input_bytes {
            return Err("input_byte_limit");
        }
        Ok(bytes)
    }
    fn with_latest(text: &str) -> Decoded<'static> {
        let mut v = view();
        v.prompt.as_mut().unwrap().messages[2].1 = text.to_string().into();
        v
    }
    const ESCAPES: &str = "a \"quoted\" word\nnext\tline \\ back \u{1}\u{1f} del \u{7f} caf\u{e9} \u{65e5}\u{672c} \u{1f389} </tag>";
    #[test]
    fn classification_request_bytes_equal_the_json_tree_encoding() {
        let mut cfg = config();
        cfg.tiers[0].examples = vec![ESCAPES.into(), String::new()];
        cfg.tiers[1].description = ESCAPES.into();
        for text in [ESCAPES, "latest", &ESCAPES.repeat(40)] {
            let v = with_latest(text);
            let want = oracle(&v, &cfg).unwrap();
            assert_eq!(payload(&v, &cfg).unwrap(), want, "text {text:?}");
        }
    }
    #[test]
    fn classification_request_at_the_bound_is_admitted_and_one_byte_more_refused() {
        let mut cfg = config();
        let v = with_latest(ESCAPES);
        let exact = oracle(&v, &cfg).unwrap();
        cfg.max_input_bytes = exact.len();
        assert_eq!(payload(&v, &cfg).unwrap(), exact);
        cfg.max_input_bytes = exact.len() - 1;
        assert_eq!(oracle(&v, &cfg), Err("input_byte_limit"));
        assert_eq!(payload(&v, &cfg), Err("input_byte_limit"));
    }
    #[test]
    fn classification_request_under_the_bound_raw_but_over_it_escaped_is_refused() {
        let mut cfg = config();
        // Each control byte is one byte raw and six (`\u0001`) encoded.
        let text = "\u{1}".repeat(1_000);
        let v = with_latest(&text);
        let raw = "assistant".len() + "context".len() + "user".len() + text.len();
        cfg.max_input_bytes = raw + 200;
        assert_eq!(oracle(&v, &cfg), Err("input_byte_limit"));
        assert_eq!(payload(&v, &cfg), Err("input_byte_limit"));
        // The writer never holds more than its bound, however the encoding grows.
        let selected = &v.prompt.as_ref().unwrap().messages[1..=2];
        let request = ChildRequest {
            messages: Messages(selected),
            model: &cfg.classifier_model,
            tiers: Tiers(&cfg.tiers),
            version: 1,
        };
        for start in [0, 1, 64, raw] {
            let mut out = Bounded {
                buf: Vec::with_capacity(start),
                cap: cfg.max_input_bytes,
            };
            let err = serde_json::to_writer(&mut out, &request).unwrap_err();
            assert!(err.is_io());
            assert!(out.buf.capacity() <= cfg.max_input_bytes.max(start));
            assert!(out.buf.len() <= cfg.max_input_bytes);
        }
    }
}
