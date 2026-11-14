// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

use crate::config::{Config, MissingConfidence, Tier};
use busbar_contract::abi::sdk::hook::{Decoded, Verdict};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::BTreeMap;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Classification<'a> {
    version: u32,
    #[serde(borrow)]
    label: Cow<'a, str>,
    confidence: Option<f64>,
    #[serde(borrow)]
    probabilities: Option<&'a RawValue>,
    #[serde(borrow)]
    source: Cow<'a, str>,
    #[serde(borrow)]
    schema: Cow<'a, str>,
}

/// One tier's classifier-visible definition (sorted keys; `candidates` never leaves the hook).
#[derive(Serialize)]
struct TierView<'a> {
    description: &'a str,
    examples: &'a [String],
    label: &'a str,
}

const HEAD: &[u8] = b"{\"messages\":[";
/// `{"role":` + `,"text":` + `}` and the two strings' quotes: a message's framing.
const MESSAGE_FRAMING: usize = 21;

/// The length of `s` as a JSON string body (quotes excluded), as `serde_json` encodes it: quote,
/// backslash and `\b \t \n \f \r` take two bytes, any other control byte six (`\u00xx`), and
/// everything else (0x7f and non-ASCII included) one per byte.
fn escaped_len(s: &str) -> usize {
    // Quote and backslash add one, a control byte five, less four for the short escapes (8-10,
    // 12, 13). Per fixed 32-byte block the test and the count are branch-free over `u8` lanes (at
    // most 32 x 5 fits), which the compiler vectorizes; a clean block (the common case) costs only
    // the test. The last partial block is padded with spaces, which add nothing.
    fn block_extra(block: &[u8; 32]) -> usize {
        let dirty = block.iter().fold(0u8, |d, &b| {
            d | u8::from(b < 0x20) | u8::from(b == b'"') | u8::from(b == b'\\')
        });
        if dirty == 0 {
            return 0;
        }
        usize::from(block.iter().fold(0u8, |sum, &b| {
            let short = u8::from(b.wrapping_sub(8) < 3) | u8::from(b.wrapping_sub(12) < 2);
            sum + (u8::from(b == b'"') | u8::from(b == b'\\')) + 5 * u8::from(b < 0x20) - 4 * short
        }))
    }
    let (blocks, rest) = s.as_bytes().as_chunks::<32>();
    let mut n = s.len() + blocks.iter().map(block_extra).sum::<usize>();
    if !rest.is_empty() {
        let mut last = [b' '; 32];
        last[..rest.len()].copy_from_slice(rest);
        n += block_extra(&last);
    }
    n
}

/// An immutable configuration with everything a request does not change computed once: the child
/// request's constant tail (model, tiers, version) and the probability summation order.
pub(crate) struct Classifier {
    pub(crate) config: Config,
    /// `],"model":…,"tiers":[…],"version":1}`, the bytes after the message list.
    tail: Box<[u8]>,
    /// Tier indices by label byte order: the order a sorted map sums the probabilities in.
    sum_order: Box<[usize]>,
}

impl Classifier {
    pub(crate) fn new(config: Config) -> Result<Self, String> {
        let mut tail = Vec::with_capacity(64);
        tail.extend_from_slice(b"],\"model\":");
        serde_json::to_writer(&mut tail, &config.classifier_model).map_err(|e| e.to_string())?;
        tail.extend_from_slice(b",\"tiers\":");
        let tiers: Vec<_> = config
            .tiers
            .iter()
            .map(|t| TierView {
                description: &t.description,
                examples: &t.examples,
                label: &t.label,
            })
            .collect();
        serde_json::to_writer(&mut tail, &tiers).map_err(|e| e.to_string())?;
        tail.extend_from_slice(b",\"version\":1}");
        let mut sum_order: Vec<usize> = (0..config.tiers.len()).collect();
        sum_order.sort_unstable_by(|a, b| config.tiers[*a].label.cmp(&config.tiers[*b].label));
        Ok(Self {
            config,
            tail: tail.into_boxed_slice(),
            sum_order: sum_order.into_boxed_slice(),
        })
    }
}

pub(crate) fn payload(view: &Decoded<'_>, cls: &Classifier) -> Result<Vec<u8>, &'static str> {
    let cfg = &cls.config;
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

/// The probability map read straight against the tiers: last value per key (a map's duplicate
/// key replaces the earlier one), and whether any key names no tier.
struct Probabilities {
    by_tier: [Option<f64>; 32],
    unknown: bool,
}

/// Reads one probability key as the index of the tier it names (`None`: no tier), without
/// keeping the key.
struct TierKey<'c>(&'c [Tier]);

impl<'de> DeserializeSeed<'de> for TierKey<'_> {
    type Value = Option<usize>;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_string(self)
    }
}

impl Visitor<'_> for TierKey<'_> {
    type Value = Option<usize>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a string")
    }
    fn visit_str<E: serde::de::Error>(self, key: &str) -> Result<Self::Value, E> {
        Ok(self.0.iter().position(|t| t.label == key))
    }
}

struct ProbabilitiesSeed<'c>(&'c [Tier]);

impl<'de> DeserializeSeed<'de> for ProbabilitiesSeed<'_> {
    type Value = Probabilities;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for ProbabilitiesSeed<'_> {
    type Value = Probabilities;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a map")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut out = Probabilities {
            by_tier: [None; 32],
            unknown: false,
        };
        while let Some(key) = map.next_key_seed(TierKey(self.0))? {
            let p: f64 = map.next_value()?;
            match key.and_then(|i| out.by_tier.get_mut(i)) {
                Some(slot) => *slot = Some(p),
                None => out.unknown = true,
            }
        }
        Ok(out)
    }
}

/// The classifier's choice as the index of the configured tier it names.
pub(crate) fn classify(bytes: &[u8], cls: &Classifier) -> Result<usize, &'static str> {
    let cfg = &cls.config;
    let value: Classification<'_> =
        serde_json::from_slice(bytes).map_err(|_| "malformed_result")?;
    let probabilities = match value.probabilities {
        Some(raw) => Some(
            ProbabilitiesSeed(&cfg.tiers)
                .deserialize(&mut serde_json::Deserializer::from_str(raw.get()))
                .map_err(|_| "malformed_result")?,
        ),
        None => None,
    };
    if value.version != 1
        || !matches!(
            (value.source.as_ref(), value.schema.as_ref()),
            ("jev", "jev-choice-v1") | ("nanojev", "nanojev-choice-v1")
        )
    {
        return Err("unsupported_result_schema");
    }
    let label = cfg
        .tiers
        .iter()
        .position(|t| t.label == value.label)
        .ok_or("unknown_tier")?;
    if let Some(probabilities) = probabilities {
        let p = &probabilities.by_tier[..cfg.tiers.len()];
        // Exactly the tiers' labels, each once (the last value of a repeated key counts).
        if probabilities.unknown
            || p.iter()
                .any(|p| !p.is_some_and(|p| p.is_finite() && (0.0..=1.0).contains(&p)))
            || (cls
                .sum_order
                .iter()
                .map(|i| p[*i].unwrap_or_default())
                .sum::<f64>()
                - 1.0)
                .abs()
                > 1e-6
        {
            return Err("invalid_probability_schema");
        }
        let chosen = p[label];
        if p.iter().any(|p| *p > chosen) {
            return Err("choice_contradicts_probabilities");
        }
    }
    match value.confidence {
        Some(c) if !c.is_finite() || !(0.0..=1.0).contains(&c) => Err("invalid_confidence"),
        Some(c) if c < cfg.min_confidence => Err("low_confidence"),
        None if matches!(cfg.missing_confidence, MissingConfidence::Abstain) => {
            Err("missing_confidence")
        }
        _ => Ok(label),
    }
}

pub(crate) fn verdict(tier: usize, view: &Decoded<'_>, cfg: &Config) -> Verdict {
    let Some(tier) = cfg.tiers.get(tier) else {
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
        cfg.config.missing_confidence = MissingConfidence::Accept;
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

    /// The owned-`BTreeMap` classification this module used to run, kept as the oracle the
    /// borrowed reader must agree with on every input.
    fn reference(bytes: &[u8], cfg: &Config) -> Result<String, &'static str> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Owned {
            version: u32,
            label: String,
            confidence: Option<f64>,
            probabilities: Option<BTreeMap<String, f64>>,
            source: String,
            schema: String,
        }
        let value: Owned = serde_json::from_slice(bytes).map_err(|_| "malformed_result")?;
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

    #[test]
    fn classification_borrowed_reader_matches_the_owned_map_reader() {
        // Three tiers whose config order differs from label order, so the summation order counts.
        let mut cls = Classifier::new(Config::parse(r#"{"classifier_model":"m","min_confidence":0.5,"tiers":[{"label":"zeta","description":"z","candidates":["a"]},{"label":"alpha","description":"a","candidates":["b"]},{"label":"m\"id","description":"m","candidates":["c"]}]}"#).unwrap()).unwrap();
        let cases: &[&str] = &[
            r#"{"version":1,"label":"zeta","confidence":0.9,"source":"jev","schema":"jev-choice-v1"}"#,
            r#"[1,"zeta",0.9,null,"jev","jev-choice-v1"]"#,
            r#"{"version":1,"label":"zeta","confidence":0.9,"source":"jev","schema":"jev-choice-v1"}"#,
            r#"{"version":1,"label":"zeta","confidence":0.9,"probabilities":null,"source":"nanojev","schema":"nanojev-choice-v1"}"#,
            r#"{"version":1,"label":"zeta","probabilities":{"zeta":0.5,"alpha":0.25,"m\"id":0.25},"source":"jev","schema":"jev-choice-v1"}"#,
            r#"{"version":1,"label":"zeta","probabilities":{"zeta":0.1,"alpha":0.7,"m\"id":0.2},"source":"jev","schema":"jev-choice-v1"}"#,
            r#"{"version":1,"label":"zeta","probabilities":{"zeta":0.5,"alpha":0.25,"m"id":0.25},"source":"jev","schema":"jev-choice-v1"}"#,
            r#"{"version":1,"label":"zeta","probabilities":{"zeta":2,"zeta":0.5,"alpha":0.25,"m\"id":0.25},"source":"jev","schema":"jev-choice-v1"}"#,
            r#"{"version":1,"label":"zeta","probabilities":{"zeta":0.5,"alpha":0.25,"m\"id":0.25,"other":0},"source":"jev","schema":"jev-choice-v1"}"#,
            r#"{"version":1,"label":"zeta","probabilities":{"zeta":0.5,"alpha":0.25},"source":"jev","schema":"jev-choice-v1"}"#,
            r#"{"version":1,"label":"zeta","probabilities":{"zeta":0.5,"alpha":0.25,"m\"id":"x"},"source":"jev","schema":"jev-choice-v1"}"#,
            r#"{"version":1,"label":"zeta","probabilities":{"zeta":0.5,"alpha":0.25,"m\"id":0.25,"other":"x"},"source":"jev","schema":"jev-choice-v1"}"#,
            r#"{"version":1,"label":"zeta","probabilities":[0.5,0.25,0.25],"source":"jev","schema":"jev-choice-v1"}"#,
            r#"{"version":1,"label":"zeta","probabilities":{"zeta":1.5,"alpha":-0.25,"m\"id":-0.25},"source":"jev","schema":"jev-choice-v1"}"#,
            r#"{"version":1,"label":"zeta","probabilities":{"zeta":0.3333333,"alpha":0.3333333,"m\"id":0.3333334},"source":"jev","schema":"jev-choice-v1"}"#,
            r#"{"version":1,"label":"zeta","probabilities":{"zeta":0.1,"alpha":0.2,"m\"id":0.7000005},"source":"jev","schema":"jev-choice-v1"}"#,
            r#"{"version":1,"label":"alpha","probabilities":{"zeta":0.4,"alpha":0.4,"m\"id":0.2},"source":"jev","schema":"jev-choice-v1"}"#,
            r#"{"version":2,"label":"zeta","probabilities":{"zeta":"x"},"source":"jev","schema":"jev-choice-v1"}"#,
            r#"{"version":1,"label":"nope","probabilities":{"zeta":1},"source":"jev","schema":"jev-choice-v1"}"#,
            r#"{"version":1,"label":"zeta","confidence":0.4,"source":"jev","schema":"jev-choice-v1"}"#,
            r#"{"version":1,"label":"zeta","confidence":0.9,"source":"jev","schema":"nanojev-choice-v1"}"#,
            r#"{"version":1,"label":"zeta","confidence":0.9,"source":"jev","schema":"jev-choice-v1","extra":1}"#,
            r#"{"version":1,"label":"zeta","label":"alpha","confidence":0.9,"source":"jev","schema":"jev-choice-v1"}"#,
            r#"{"version":1,"label":"zeta","probabilities":{"zeta":1,"alpha":0,"m\"id":0},"probabilities":null,"source":"jev","schema":"jev-choice-v1"}"#,
            r#"{"version":1,"label":"zeta","confidence":0.9,"source":"jev"}"#,
            r#"{"version":1,"label":"zeta","confidence":0.9,"source":"jev","schema":"jev-choice-v1"} x"#,
            r#"{"version":1,"label":"zeta","probabilities":{"zeta":1e400,"alpha":0,"m\"id":0},"source":"jev","schema":"jev-choice-v1"}"#,
        ];
        for missing in [MissingConfidence::Abstain, MissingConfidence::Accept] {
            cls.config.missing_confidence = missing;
            for case in cases {
                let expected = reference(case.as_bytes(), &cls.config);
                let got =
                    classify(case.as_bytes(), &cls).map(|i| cls.config.tiers[i].label.clone());
                assert_eq!(got, expected, "{case}");
            }
        }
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
    /// The `json!` encoding this module used to build, kept as the byte-for-byte oracle.
    fn reference(view: &Decoded<'_>, cfg: &Config) -> Result<Vec<u8>, &'static str> {
        let prompt = view.prompt.as_ref().unwrap();
        let last = prompt
            .messages
            .iter()
            .rposition(|(role, _)| role == "user")
            .unwrap();
        let selected = &prompt.messages[last.saturating_sub(cfg.previous_messages)..=last];
        let messages: Vec<_> = selected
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
        .unwrap();
        if bytes.len() > cfg.max_input_bytes {
            return Err("input_byte_limit");
        }
        Ok(bytes)
    }
    #[test]
    fn classification_request_bytes_match_the_value_tree_encoding() {
        let cls = Classifier::new(Config::parse(r#"{"classifier_model":"cl\"assifier","previous_messages":3,"max_input_bytes":512,"tiers":[{"label":"zé","description":"line\nbreak \"quoted\" \\ \u0001","examples":["one","t\two"],"candidates":["small"]},{"label":"a","description":"plain","candidates":["large"]}]}"#).unwrap()).unwrap();
        let mut v = view();
        for texts in [
            ["old", "context", "latest", "after"],
            ["\u{0}\u{1f}", "\"\\/", "naïve 日本 \u{2028}", "x"],
            ["a", "b", "c", "d"],
        ] {
            for (message, text) in v.prompt.as_mut().unwrap().messages.iter_mut().zip(texts) {
                message.1 = text.into();
            }
            assert_eq!(payload(&v, &cls), reference(&v, &cls.config));
        }
        // Around the byte limit, with and without escapes doing the overflowing.
        for n in 1..300 {
            for fill in ["a", "\n", "\u{1}"] {
                v.prompt.as_mut().unwrap().messages[2].1 = fill.repeat(n).into();
                assert_eq!(
                    payload(&v, &cls),
                    reference(&v, &cls.config),
                    "{fill:?} x {n}"
                );
            }
        }
    }
    #[test]
    fn classification_request_size_is_the_encoders_for_every_byte() {
        let check = |s: &str| {
            assert_eq!(
                escaped_len(s) + 2,
                serde_json::to_vec(s).unwrap().len(),
                "{s:?}"
            );
        };
        for c in (0u32..0x800).chain([0x2028, 0x2029, 0xfeff, 0x1f600]) {
            let c = char::from_u32(c).unwrap();
            // Alone, repeated past the 255-byte counting chunk, and inside clean runs.
            for n in [1, 3, 300] {
                check(&c.to_string().repeat(n));
            }
            check(&format!("{}{c}{}", "a".repeat(254), "b".repeat(20)));
        }
        // Over the 255-byte counting chunk, mixed and dense.
        check(&"\"\\\n\u{1}x\u{1f}é".repeat(200));
        check(&"\u{0}".repeat(1000));
    }
    #[test]
    fn classification_preference_never_invents_a_candidate() {
        let cfg = config();
        let mut v = view();
        assert_eq!(verdict(0, &v, &cfg.config), Verdict::Prioritize(vec![9]));
        v.candidates.remove(0);
        assert_eq!(verdict(0, &v, &cfg.config), Verdict::Abstain);
        assert_eq!(verdict(usize::MAX, &v, &cfg.config), Verdict::Abstain);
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

/// W8: the tiers text is fixed for the life of an instance, so a request's payload encodes only its
/// messages after the tail built once at open, and the bytes sent are the full request's.
#[cfg(test)]
mod payload_cost_tests {
    use super::*;
    use serde_json::json;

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
        let tail = payload_tail(&cfg).unwrap();
        assert!(tail.starts_with(br#","model":"#));
        assert_eq!(
            payload_with_tail(&view, &cfg, &tail).unwrap(),
            reference(&view, &cfg)
        );
        assert_eq!(payload(&view, &cfg).unwrap(), reference(&view, &cfg));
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
