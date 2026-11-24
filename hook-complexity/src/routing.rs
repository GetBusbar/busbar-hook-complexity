// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The pure half of the hook: the child request built from the view, the classifier's answer judged against
//! the settings, and the answer records written (IF §8.4). Nothing here touches the host.

use crate::config::{Config, MissingConfidence, Tier};
use busbar_plugin_abi::hook::{
    tag, CandidateRec, Verdict, S_CONTENT_TYPE, VERB_ABSTAIN, VERB_PRIORITIZE,
};
use busbar_plugin_abi::records::{
    tag as generic, FactTextRec, Full, Records, Reply, Scratch, Writer,
};
use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;
use std::ops::RangeInclusive;

/// The hook's answer records and, when they say ABSTAIN, why (for the log; the reason goes no further).
pub(crate) struct Answer {
    pub records: Reply,
    pub abstained: Option<&'static str>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Classification<'a> {
    version: u32,
    #[serde(borrow)]
    label: Cow<'a, str>,
    confidence: Option<f64>,
    probabilities: Option<BTreeMap<String, f64>>,
    #[serde(borrow)]
    source: Cow<'a, str>,
    #[serde(borrow)]
    schema: Cow<'a, str>,
}

/// The content document type this hook reads: the hook view's CONTENT is read only when the view states this
/// type (`S_CONTENT_TYPE`, the type the projecting plane declares). It reads messages with a text
/// `content` and a `user` or `assistant` role, and abstains if the optional `tools` array is nonempty.
pub(crate) const READS_CONTENT_TYPE: &str = "conversation1";
/// The optional tool count projection field (`P_FIELD`, decimal text).
pub(crate) const FIELD_TOOL_COUNT: &str = "tool_count";
/// The optional tool-presence projection field (`P_FIELD`, positive decimal text when tools are present).
pub(crate) const FIELD_HAS_TOOLS: &str = "has_tools";
/// The required text-completeness projection field (`P_FIELD`, decimal `1` when complete).
pub(crate) const FIELD_TEXT_COMPLETE: &str = "request_text_complete";

/// The parts of the view this hook reads: projection fields, the content type and the content document.
struct View<'a> {
    tool_count: Option<u64>,
    has_tools: Option<u64>,
    text_complete: Option<u64>,
    content_type: Option<&'a str>,
    content: Option<&'a [u8]>,
}

impl<'a> View<'a> {
    fn read(bytes: &'a [u8]) -> Result<Self, &'static str> {
        let mut view = View {
            tool_count: None,
            has_tools: None,
            text_complete: None,
            content_type: None,
            content: None,
        };
        for rec in Records::new(bytes) {
            let rec = rec.map_err(|_| "view_malformed")?;
            match rec.tag {
                generic::FACT_TEXT => {
                    let (head, text) = rec
                        .pod_tail::<FactTextRec>()
                        .map_err(|_| "view_malformed")?;
                    if head.key == S_CONTENT_TYPE {
                        view.content_type =
                            Some(std::str::from_utf8(text).map_err(|_| "view_malformed")?);
                    }
                }
                tag::P_FIELD => {
                    let (key, value) = rec.pair().map_err(|_| "view_malformed")?;
                    let field = match key {
                        FIELD_TOOL_COUNT => &mut view.tool_count,
                        FIELD_HAS_TOOLS => &mut view.has_tools,
                        FIELD_TEXT_COMPLETE => &mut view.text_complete,
                        _ => continue,
                    };
                    let value = decimal(value)?;
                    if *field.get_or_insert(value) != value {
                        return Err("view_malformed");
                    }
                }
                tag::CONTENT => view.content = Some(rec.body),
                _ => {}
            }
        }
        Ok(view)
    }
}

/// A projection field's decimal text; anything else is a malformed view.
fn decimal(value: &[u8]) -> Result<u64, &'static str> {
    std::str::from_utf8(value)
        .ok()
        .and_then(|text| text.parse().ok())
        .ok_or("view_malformed")
}

/// Why a conversation cannot be asked about: a shape this hook does not read.
const UNSUPPORTED: &str = "unsupported_message_projection";
/// Why a conversation cannot be asked about: the request declares tools.
const TOOLS_PRESENT: &str = "unsupported_tool_projection";
/// Why a request is not sent: it does not fit the configured bound.
const TOO_LARGE: &str = "input_byte_limit";

/// A member name of the content document ([`READS_CONTENT_TYPE`]).
enum Key {
    Messages,
    Tools,
    Role,
    Content,
    Other,
}

impl<'de> Deserialize<'de> for Key {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Name;
        impl Visitor<'_> for Name {
            type Value = Key;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a member name")
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Key, E> {
                Ok(match v {
                    "messages" => Key::Messages,
                    "tools" => Key::Tools,
                    "role" => Key::Role,
                    "content" => Key::Content,
                    _ => Key::Other,
                })
            }
        }
        d.deserialize_identifier(Name)
    }
}

/// Where in the document a [`Reader`] is.
#[derive(Clone, Copy)]
enum At {
    Document,
    Messages,
    Tools,
    Message,
    Role,
    Content,
}

/// What one read of the document keeps. The document is read twice and no message is copied out of it: the
/// first read finds the last `user` message, the second writes the window that ends there into the request.
struct Scan<'o> {
    /// The request (second read only) and the indices of the messages it takes.
    out: Option<&'o mut Scratch>,
    window: RangeInclusive<usize>,
    /// The message being read, and which of its `role` (1) and `content` (2) it has shown.
    index: usize,
    seen: u8,
    last_user: Option<usize>,
    has_tools: bool,
    /// The first reason the request cannot be made.
    refused: Option<&'static str>,
}

impl<'o> Scan<'o> {
    /// The reader for the value at `at`.
    fn at(&mut self, at: At) -> Reader<'_, 'o> {
        Reader { at, scan: self }
    }
    fn refuse(&mut self, reason: &'static str) {
        self.refused.get_or_insert(reason);
    }
    fn put(&mut self, bytes: &[u8]) {
        if let (None, Some(out)) = (self.refused, self.out.as_deref_mut()) {
            if out.put(bytes).is_err() {
                self.refused = Some(TOO_LARGE);
            }
        }
    }
    /// Something other than text where this hook reads text. Message content in parts is a shape the document
    /// may hold; it is refused only in a message the request takes.
    fn other(&mut self, at: At) {
        if !matches!(at, At::Content) || self.out.is_some() {
            self.refuse(UNSUPPORTED);
        }
    }
}

struct Reader<'s, 'o> {
    at: At,
    scan: &'s mut Scan<'o>,
}

impl<'de> DeserializeSeed<'de> for Reader<'_, '_> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        if matches!(self.at, At::Tools) {
            d.deserialize_seq(self)
        } else {
            d.deserialize_any(self)
        }
    }
}

impl<'de> Visitor<'de> for Reader<'_, '_> {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a conversation document")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let Reader { at, scan } = self;
        match at {
            At::Document => {
                let mut seen_messages = false;
                let mut seen_tools = false;
                while let Some(key) = map.next_key::<Key>()? {
                    let (at, seen) = match key {
                        Key::Messages => (At::Messages, &mut seen_messages),
                        Key::Tools if scan.out.is_none() => (At::Tools, &mut seen_tools),
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                            continue;
                        }
                    };
                    if std::mem::replace(seen, true) {
                        scan.refuse(UNSUPPORTED);
                    }
                    map.next_value_seed(scan.at(at))?;
                }
            }
            At::Message => {
                scan.seen = 0;
                if scan.index > *scan.window.start() {
                    scan.put(b",");
                }
                scan.put(b"{");
                while let Some(key) = map.next_key::<Key>()? {
                    let (at, bit) = match key {
                        Key::Role => (At::Role, 1),
                        Key::Content => (At::Content, 2),
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                            continue;
                        }
                    };
                    if scan.seen & bit != 0 {
                        scan.refuse(UNSUPPORTED);
                    }
                    if scan.seen != 0 {
                        scan.put(b",");
                    }
                    scan.seen |= bit;
                    scan.put(if bit == 1 {
                        br#""role":"#
                    } else {
                        br#""text":"#
                    });
                    map.next_value_seed(scan.at(at))?;
                }
                if scan.seen != 3 {
                    scan.refuse(UNSUPPORTED);
                }
                scan.put(b"}");
                scan.index += 1;
            }
            _ => {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                scan.other(at);
            }
        }
        Ok(())
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let Reader { at, scan } = self;
        if matches!(at, At::Tools) {
            // Consume the array so the first pass still checks the enclosing document.
            while seq.next_element::<IgnoredAny>()?.is_some() {
                scan.has_tools = true;
            }
            return Ok(());
        }
        if !matches!(at, At::Messages) {
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            scan.other(at);
            return Ok(());
        }
        loop {
            // The second read passes over the messages outside the window without decoding them.
            let more = if scan.out.is_some() && !scan.window.contains(&scan.index) {
                scan.index += 1;
                seq.next_element::<IgnoredAny>()?.is_some()
            } else {
                seq.next_element_seed(scan.at(At::Message))?.is_some()
            };
            if !more {
                return Ok(());
            }
        }
    }
    fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<(), E> {
        let Reader { at, scan } = self;
        let asked = match at {
            At::Role => {
                if v == "user" {
                    scan.last_user = Some(scan.index);
                }
                matches!(v, "user" | "assistant")
            }
            At::Content => !v.is_empty(),
            _ => {
                scan.refuse(UNSUPPORTED);
                return Ok(());
            }
        };
        // Only the second read writes, and only a message the request takes reaches it here.
        if scan.out.is_some() {
            if !asked {
                scan.refuse(UNSUPPORTED);
            }
            string(v, &mut |bytes| scan.put(bytes));
        }
        Ok(())
    }
}

/// One read of `document`: the index of its last `user` message, or the reason it cannot be asked about.
fn read(
    document: &str,
    out: Option<&mut Scratch>,
    window: RangeInclusive<usize>,
) -> Result<Option<usize>, &'static str> {
    let mut scan = Scan {
        out,
        window,
        index: 0,
        seen: 0,
        last_user: None,
        has_tools: false,
        refused: None,
    };
    let mut de = sonic_rs::Deserializer::from_str(document);
    scan.at(At::Document)
        .deserialize(&mut de)
        .and_then(|()| de.end())
        .map_err(|_| UNSUPPORTED)?;
    match scan.refused {
        Some(reason) => Err(reason),
        None if scan.has_tools => Err(TOOLS_PRESENT),
        None => Ok(scan.last_user),
    }
}

const HEX: &[u8; 16] = b"0123456789abcdef";

/// One JSON string through `put`, escaped as JSON requires and no more: `"`, `\`, and the control bytes below
/// 0x20.
pub(crate) fn string(s: &str, put: &mut impl FnMut(&[u8])) {
    put(b"\"");
    let bytes = s.as_bytes();
    let mut start = 0;
    for (at, &b) in bytes.iter().enumerate() {
        let unicode;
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
        put(&bytes[start..at]);
        put(escape);
        start = at + 1;
    }
    put(&bytes[start..]);
    put(b"\"");
}

/// The child request for `view`: its selected messages, then `tail` ([`Config::tail`]), in one block that never
/// holds more than `max_input_bytes` and is wiped when the caller finishes or drops it. An `Err` is the reason
/// the hook abstains without asking the classifier.
pub(crate) fn request(view: &[u8], cfg: &Config, tail: &[u8]) -> Result<Scratch, &'static str> {
    let view = View::read(view)?;
    if view.tool_count.unwrap_or(0) != 0 || view.has_tools.unwrap_or(0) != 0 {
        return Err(TOOLS_PRESENT);
    }
    if view.text_complete != Some(1) {
        return Err("incomplete_text_projection");
    }
    let document = view.content.ok_or("prompt_not_granted")?;
    if view.content_type != Some(READS_CONTENT_TYPE) {
        return Err("unsupported_content_type");
    }
    let document = std::str::from_utf8(document).map_err(|_| UNSUPPORTED)?;
    let last = read(document, None, 0..=0)?.ok_or("missing_user_request")?;
    // The window's encoding is never longer than the document it is read from, so this block does not grow.
    let room = (document.len() + tail.len()).min(cfg.max_input_bytes);
    let mut out = Reply::with_capacity(room)
        .into_scratch(cfg.max_input_bytes)
        .map_err(|_| TOO_LARGE)?;
    out.put(br#"{"messages":["#).map_err(|_| TOO_LARGE)?;
    let first = last.saturating_sub(cfg.previous_messages);
    read(document, Some(&mut out), first..=last)?;
    out.put(b"]").map_err(|_| TOO_LARGE)?;
    out.put(tail).map_err(|_| TOO_LARGE)?;
    Ok(out)
}

/// Judges the classifier's answer against the settings: the chosen tier, or the reason to abstain.
pub(crate) fn classify<'c>(bytes: &[u8], cfg: &'c Config) -> Result<&'c Tier, &'static str> {
    let value: Classification<'_> = sonic_rs::from_slice(bytes).map_err(|_| "malformed_result")?;
    if value.version != 1
        || !matches!(
            (&*value.source, &*value.schema),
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
            .any(|p| *p > probabilities[&*value.label])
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

/// The `index` of each candidate of `view` whose member `tier` names, in view order; `Err` where the view is
/// malformed.
fn authorised<'v>(view: &'v [u8], tier: &'v Tier) -> impl Iterator<Item = Result<u32, ()>> + 'v {
    Records::new(view).filter_map(move |rec| {
        let Ok(rec) = rec else {
            return Some(Err(()));
        };
        if rec.tag != tag::CANDIDATE {
            return None;
        }
        let Ok((candidate, nested)) = rec.pod_tail::<CandidateRec>() else {
            return Some(Err(()));
        };
        let Ok(member) = candidate_member(nested) else {
            return Some(Err(()));
        };
        tier.candidates
            .iter()
            .any(|c| c == member)
            .then_some(Ok(candidate.index))
    })
}

/// The single member name of a well-framed candidate.
fn candidate_member(nested: &[u8]) -> Result<&str, ()> {
    let mut member = None;
    for record in Records::new(nested) {
        let record = record.map_err(|_| ())?;
        if record.tag == tag::C_MEMBER {
            if member.is_some() {
                return Err(());
            }
            member = Some(record.text().map_err(|_| ())?);
        }
    }
    member.ok_or(())
}

/// The answer for the chosen `tier`, written into `w`: VERDICT (PRIORITIZE), then ORDER, the u32 LE indices of
/// the view's candidates the tier authorises, in view order. It never invents a candidate: a malformed view or
/// a tier that authorises none is an abstain. The view is read twice (checked, then written) and none of it is
/// kept.
pub(crate) fn prefer(mut w: Reply, view: &[u8], tier: &Tier) -> Result<Answer, Full> {
    let mut any = false;
    for index in authorised(view, tier) {
        if index.is_err() {
            return abstain(w, "view_malformed");
        }
        any = true;
    }
    if !any {
        return abstain(w, "no_authorized_candidates");
    }
    w.put_pod(
        tag::VERDICT,
        &Verdict {
            verb: VERB_PRIORITIZE,
            reject_status: 0,
        },
    )?;
    w.put_u32s(tag::ORDER, |words| {
        authorised(view, tier)
            .filter_map(Result::ok)
            .try_for_each(|index| words.push(index))
    })?;
    Ok(Answer {
        records: w,
        abstained: None,
    })
}

/// The ABSTAIN answer, written into `w` (VERDICT alone), and why.
pub(crate) fn abstain(mut w: Reply, reason: &'static str) -> Result<Answer, Full> {
    w.put_pod(
        tag::VERDICT,
        &Verdict {
            verb: VERB_ABSTAIN,
            reject_status: 0,
        },
    )?;
    Ok(Answer {
        records: w,
        abstained: Some(reason),
    })
}
