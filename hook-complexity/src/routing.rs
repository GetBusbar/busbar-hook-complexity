// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The pure half of the hook: the child request built from the view, the classifier's answer judged against
//! the settings, and the verdict records written back (IF §8.4). Nothing here touches the host.

use crate::config::{Config, MissingConfidence, Tier};
use busbar_plugin_abi::fail::fact::{PJ_TEXT_COMPLETE, PJ_TOOL_COUNT};
use busbar_plugin_abi::hook::{
    tag, CandidateRec, Verdict as VerdictRec, VERB_ABSTAIN, VERB_PRIORITIZE,
};
use busbar_plugin_abi::records::{tag as generic, FactRec, Full, Records, Reply, Writer};
use serde::de::{IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::marker::PhantomData;

/// What the hook answers: no opinion (and why), or the candidates of the chosen tier, in view order.
pub(crate) enum Verdict {
    Abstain(&'static str),
    Prioritize(Vec<u32>),
}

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

/// The parts of the view this hook reads: the projection facts and the one CONVERSATION document.
struct View<'a> {
    tool_count: u64,
    text_complete: bool,
    conversation: Option<&'a [u8]>,
}

impl<'a> View<'a> {
    fn read(bytes: &'a [u8]) -> Result<Self, &'static str> {
        let mut view = View {
            tool_count: 0,
            text_complete: false,
            conversation: None,
        };
        for rec in Records::new(bytes) {
            let rec = rec.map_err(|_| "view_malformed")?;
            match rec.tag {
                generic::FACT => {
                    let fact: FactRec = rec.pod().map_err(|_| "view_malformed")?;
                    match fact.key {
                        PJ_TOOL_COUNT => view.tool_count = fact.value,
                        PJ_TEXT_COMPLETE => view.text_complete = fact.value == 1,
                        _ => {}
                    }
                }
                generic::CONVERSATION => view.conversation = Some(rec.body),
                _ => {}
            }
        }
        Ok(view)
    }
}

/// The generic CONVERSATION document (IF §3): only what the classifier request needs.
#[derive(Deserialize)]
struct Conversation<'a> {
    #[serde(borrow, default)]
    messages: Vec<Message<'a>>,
}

#[derive(Deserialize)]
struct Message<'a> {
    #[serde(borrow)]
    role: Cow<'a, str>,
    content: Content<'a>,
}

/// A message's content: plain text, or anything else (an array of parts), which this hook refuses.
enum Content<'a> {
    Text(Cow<'a, str>),
    Other,
}

impl<'de: 'a, 'a> Deserialize<'de> for Content<'a> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Reader<'a>(PhantomData<&'a ()>);
        impl<'de: 'a, 'a> Visitor<'de> for Reader<'a> {
            type Value = Content<'a>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a string or an array of parts")
            }
            fn visit_borrowed_str<E: serde::de::Error>(
                self,
                v: &'de str,
            ) -> Result<Self::Value, E> {
                Ok(Content::Text(Cow::Borrowed(v)))
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(Content::Text(Cow::Owned(v.to_owned())))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(Content::Other)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(Content::Other)
            }
        }
        d.deserialize_any(Reader(PhantomData))
    }
}

const HEX: &[u8; 16] = b"0123456789abcdef";

/// A writer that refuses, before copying, any byte past `cap`, and never holds more than `cap`.
pub(crate) struct Bounded {
    pub(crate) buf: Vec<u8>,
    cap: usize,
}

impl Bounded {
    pub(crate) fn new(reserve: usize, cap: usize) -> Self {
        Bounded {
            buf: Vec::with_capacity(reserve.min(cap)),
            cap,
        }
    }
    fn raw(&mut self, data: &[u8]) -> Result<(), &'static str> {
        let needed = self.buf.len() + data.len();
        if needed > self.cap {
            return Err("input_byte_limit");
        }
        if needed > self.buf.capacity() {
            let grown = self
                .buf
                .capacity()
                .saturating_mul(2)
                .max(needed)
                .min(self.cap);
            self.buf.reserve_exact(grown - self.buf.len());
        }
        self.buf.extend_from_slice(data);
        Ok(())
    }
    /// One JSON string, escaped as JSON requires and no more: `"`, `\`, and the control bytes below 0x20.
    pub(crate) fn string(&mut self, s: &str) -> Result<(), &'static str> {
        self.raw(b"\"")?;
        let bytes = s.as_bytes();
        let mut start = 0;
        for (at, &b) in bytes.iter().enumerate() {
            let mut unicode = [0u8; 6];
            let escape: &[u8] = match b {
                b'"' => br#"\""#,
                b'\\' => br"\\",
                0x08 => br"\b",
                0x0c => br"\f",
                b'\n' => br"\n",
                b'\r' => br"\r",
                b'\t' => br"\t",
                0..=0x1f => {
                    unicode = [
                        b'\\',
                        b'u',
                        b'0',
                        b'0',
                        HEX[usize::from(b >> 4)],
                        HEX[usize::from(b & 15)],
                    ];
                    &unicode
                }
                _ => continue,
            };
            self.raw(&bytes[start..at])?;
            self.raw(escape)?;
            start = at + 1;
        }
        self.raw(&bytes[start..])?;
        self.raw(b"\"")
    }
}

/// The serialised part of every request that is fixed for an instance: the classifier model, the tiers and the
/// version, as they follow the messages (`,"model":..,"tiers":..,"version":1}`), keys sorted. Built once at
/// open (settings are immutable per instance), so a request encodes only its messages.
pub(crate) fn payload_tail(cfg: &Config) -> Vec<u8> {
    let fixed: usize = cfg
        .tiers
        .iter()
        .map(|t| {
            48 + t.label.len()
                + t.description.len()
                + t.examples.iter().map(|e| e.len() + 3).sum::<usize>()
        })
        .sum();
    let mut out = Bounded::new(
        64 + cfg.classifier_model.len() + fixed + fixed / 8,
        usize::MAX,
    );
    // The bound is usize::MAX, so the writes cannot refuse.
    let _ = write_tail(&mut out, cfg);
    out.buf
}

fn write_tail(out: &mut Bounded, cfg: &Config) -> Result<(), &'static str> {
    out.raw(br#","model":"#)?;
    out.string(&cfg.classifier_model)?;
    out.raw(br#","tiers":["#)?;
    for (at, tier) in cfg.tiers.iter().enumerate() {
        if at > 0 {
            out.raw(b",")?;
        }
        out.raw(br#"{"description":"#)?;
        out.string(&tier.description)?;
        out.raw(br#","examples":["#)?;
        for (n, example) in tier.examples.iter().enumerate() {
            if n > 0 {
                out.raw(b",")?;
            }
            out.string(example)?;
        }
        out.raw(br#"],"label":"#)?;
        out.string(&tier.label)?;
        out.raw(b"}")?;
    }
    out.raw(br#"],"version":1}"#)
}

/// The child request for `view`: its selected messages, then `tail` ([`payload_tail`]). An `Err` is the reason
/// the hook abstains without asking the classifier.
pub(crate) fn payload_from_view(
    view: &[u8],
    cfg: &Config,
    tail: &[u8],
) -> Result<Vec<u8>, &'static str> {
    let view = View::read(view)?;
    if view.tool_count != 0 {
        return Err("unsupported_tool_projection");
    }
    if !view.text_complete {
        return Err("incomplete_text_projection");
    }
    let document = view.conversation.ok_or("prompt_not_granted")?;
    let conversation: Conversation<'_> =
        sonic_rs::from_slice(document).map_err(|_| "unsupported_message_projection")?;
    let messages = &conversation.messages;
    let last = messages
        .iter()
        .rposition(|m| m.role == "user")
        .ok_or("missing_user_request")?;
    let selected = &messages[last.saturating_sub(cfg.previous_messages)..=last];
    // The encoding is never shorter than the selected text, so a request whose text alone is past the bound is
    // refused before anything is allocated or encoded.
    let mut raw = 0;
    for m in selected {
        match &m.content {
            Content::Text(text) if !text.is_empty() && matches!(&*m.role, "user" | "assistant") => {
                raw += m.role.len() + text.len();
            }
            _ => return Err("unsupported_message_projection"),
        }
    }
    if raw > cfg.max_input_bytes {
        return Err("input_byte_limit");
    }
    // Room for the text, the fixed structure and the escapes prose carries (quotes, newlines).
    let reserve = raw + raw / 8 + tail.len() + selected.len() * 32 + 16;
    let mut out = Bounded::new(reserve, cfg.max_input_bytes);
    out.raw(br#"{"messages":["#)?;
    for (at, m) in selected.iter().enumerate() {
        let Content::Text(text) = &m.content else {
            return Err("unsupported_message_projection");
        };
        if at > 0 {
            out.raw(b",")?;
        }
        out.raw(br#"{"role":"#)?;
        out.string(&m.role)?;
        out.raw(br#","text":"#)?;
        out.string(text)?;
        out.raw(b"}")?;
    }
    out.raw(b"]")?;
    out.raw(tail)?;
    Ok(out.buf)
}

/// Judges the classifier's answer against the settings: the chosen tier, or the reason to abstain.
pub(crate) fn classify<'c>(bytes: &[u8], cfg: &'c Config) -> Result<&'c Tier, &'static str> {
    let value: Classification = sonic_rs::from_slice(bytes).map_err(|_| "malformed_result")?;
    if value.version != 1
        || !matches!(
            (value.source.as_str(), value.schema.as_str()),
            ("jev", "jev-choice-v1") | ("nanojev", "nanojev-choice-v1")
        )
    {
        return Err("unsupported_result_schema");
    }
    let tier = cfg
        .tiers
        .iter()
        .find(|t| t.label == value.label)
        .ok_or("unknown_tier")?;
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
        _ => Ok(tier),
    }
}

/// The view's candidates the tier authorises, by their `index`, in view order. Never invents a candidate.
pub(crate) fn verdict(view: &[u8], tier: &Tier) -> Verdict {
    let mut order = Vec::new();
    for rec in Records::new(view) {
        let Ok(rec) = rec else {
            return Verdict::Abstain("view_malformed");
        };
        if rec.tag != tag::CANDIDATE {
            continue;
        }
        let Ok((candidate, tail)) = rec.pod_tail::<CandidateRec>() else {
            return Verdict::Abstain("view_malformed");
        };
        let model = Records::new(tail)
            .filter_map(Result::ok)
            .find(|r| r.tag == tag::C_MODEL)
            .and_then(|r| r.text().ok());
        if model.is_some_and(|m| tier.candidates.iter().any(|c| c == m)) {
            order.push(candidate.index);
        }
    }
    if order.is_empty() {
        return Verdict::Abstain("no_authorized_candidates");
    }
    Verdict::Prioritize(order)
}

/// The answer records: VERDICT, then ORDER (u32 LE indices) for a preference.
pub(crate) fn reply(verdict: &Verdict) -> Result<Reply, Full> {
    let mut w = Reply::with_capacity(64);
    match verdict {
        Verdict::Abstain(_) => w.put_pod(
            tag::VERDICT,
            &VerdictRec {
                verb: VERB_ABSTAIN,
                reject_status: 0,
            },
        )?,
        Verdict::Prioritize(order) => {
            w.put_pod(
                tag::VERDICT,
                &VerdictRec {
                    verb: VERB_PRIORITIZE,
                    reject_status: 0,
                },
            )?;
            let mut indices = Vec::with_capacity(order.len() * 4);
            for index in order {
                indices.extend_from_slice(&index.to_le_bytes());
            }
            w.put(tag::ORDER, &indices)?;
        }
    }
    Ok(w)
}
