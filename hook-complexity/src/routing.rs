// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The pure half of the hook: the child request built from the view, the classifier's answer judged against
//! the settings, and the answer records written (IF §8.4). Nothing here touches the host.

use crate::config::{Config, MissingConfidence, Tier, MAX_TIERS};
use busbar_plugin_sdk::hook::{
    tag, CandidateRec, Verdict, S_CONTENT_TYPE, VERB_ABSTAIN, VERB_PRIORITIZE,
};
use busbar_plugin_sdk::json;
use busbar_plugin_sdk::records::{
    tag as generic, FactTextRec, Full, Records, Reply, Scratch, Writer,
};
use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use std::borrow::Cow;
use std::collections::{btree_map::Entry, BTreeMap};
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
    probabilities: Option<Probabilities>,
    #[serde(borrow)]
    source: Cow<'a, str>,
    #[serde(borrow)]
    schema: Cow<'a, str>,
}

struct Probabilities {
    values: BTreeMap<String, f64>,
    invalid: bool,
}

impl<'de> Deserialize<'de> for Probabilities {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Distribution;

        impl<'de> Visitor<'de> for Distribution {
            type Value = Probabilities;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a map from tier labels to probabilities")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Probabilities, A::Error> {
                let mut values = BTreeMap::new();
                let mut invalid = false;
                // Keep decoding numeric values so a malformed result still takes precedence.
                while let Some((label, probability)) = map.next_entry::<String, f64>()? {
                    if values.len() == MAX_TIERS {
                        invalid = true;
                        continue;
                    }
                    match values.entry(label) {
                        Entry::Vacant(entry) => {
                            entry.insert(probability);
                        }
                        Entry::Occupied(_) => invalid = true,
                    }
                }
                Ok(Probabilities { values, invalid })
            }
        }

        d.deserialize_map(Distribution)
    }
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
                        let value = std::str::from_utf8(text).map_err(|_| "view_malformed")?;
                        if *view.content_type.get_or_insert(value) != value {
                            return Err("view_malformed");
                        }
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
                tag::CONTENT => {
                    if *view.content.get_or_insert(rec.body) != rec.body {
                        return Err("view_malformed");
                    }
                }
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
const MESSAGES_START: &[u8] = br#"{"messages":["#;
const MESSAGES_END: &[u8] = b"]";
/// The request prefix for a single user message with one byte of text.
pub(crate) const MIN_MESSAGES_BYTES: usize =
    MESSAGES_START.len() + br#"{"role":"user","text":"x"}"#.len() + MESSAGES_END.len();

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
    /// The request and its byte limit (second read only).
    out: Option<(&'o mut Scratch, usize)>,
    /// The indices of the messages the request takes.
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
    fn refuse<E: serde::de::Error>(&mut self, reason: &'static str) -> Result<(), E> {
        self.refused.get_or_insert(reason);
        // The first pass validates the entire document. Only the writing pass can stop early.
        if self.out.is_some() {
            return Err(E::custom(reason));
        }
        Ok(())
    }
    fn put<E: serde::de::Error>(&mut self, bytes: &[u8]) -> Result<(), E> {
        if let Some((out, _)) = self.out.as_mut() {
            if out.put(bytes).is_err() {
                return self.refuse(TOO_LARGE);
            }
        }
        Ok(())
    }
    /// Something other than text where this hook reads text. Message content in parts is a shape the document
    /// may hold; it is refused only in a message the request takes.
    fn other<E: serde::de::Error>(&mut self, at: At) -> Result<(), E> {
        if !matches!(at, At::Content) || self.out.is_some() {
            return self.refuse(UNSUPPORTED);
        }
        Ok(())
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
                        scan.refuse::<A::Error>(UNSUPPORTED)?;
                    }
                    map.next_value_seed(scan.at(at))?;
                }
            }
            At::Message => {
                scan.seen = 0;
                if scan.index > *scan.window.start() {
                    scan.put::<A::Error>(b",")?;
                }
                scan.put::<A::Error>(b"{")?;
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
                        scan.refuse::<A::Error>(UNSUPPORTED)?;
                    }
                    if scan.seen != 0 {
                        scan.put::<A::Error>(b",")?;
                    }
                    scan.seen |= bit;
                    scan.put::<A::Error>(if bit == 1 {
                        br#""role":"#
                    } else {
                        br#""text":"#
                    })?;
                    map.next_value_seed(scan.at(at))?;
                }
                if scan.seen != 3 {
                    scan.refuse::<A::Error>(UNSUPPORTED)?;
                }
                scan.put::<A::Error>(b"}")?;
                scan.index += 1;
            }
            _ => {
                // Content parts are an array; an object is no shape of conversation1 anywhere in it.
                scan.refuse::<A::Error>(UNSUPPORTED)?;
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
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
            scan.other::<A::Error>(at)?;
            while seq.next_element::<IgnoredAny>()?.is_some() {}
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
            _ => return scan.refuse(UNSUPPORTED),
        };
        // Only the second read writes, and only a message the request takes reaches it here.
        if let Some((out, limit)) = scan.out.as_ref() {
            if !asked {
                return scan.refuse::<E>(UNSUPPORTED);
            }
            // Escaping can only increase the size of the text, which also needs two quotes.
            if v.len().saturating_add(2) > *limit - out.as_bytes().len() {
                return scan.refuse(TOO_LARGE);
            }
            string(v, &mut |bytes| scan.put::<E>(bytes))?;
        }
        Ok(())
    }
}

/// One read of `document`: the index of its last `user` message, or the reason it cannot be asked about.
fn read(
    document: &str,
    out: Option<(&mut Scratch, usize)>,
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
    let mut de = json::Deserializer::from_str(document);
    let parsed = scan
        .at(At::Document)
        .deserialize(&mut de)
        .and_then(|()| de.end());
    if let Some(reason) = scan.refused {
        if scan.out.is_some() || parsed.is_ok() {
            return Err(reason);
        }
    }
    parsed.map_err(|_| UNSUPPORTED)?;
    if scan.has_tools {
        return Err(TOOLS_PRESENT);
    }
    Ok(scan.last_user)
}

const HEX: &[u8; 16] = b"0123456789abcdef";

/// One JSON string through `put`, escaped as JSON requires and no more: `"`, `\`, and the control bytes below
/// 0x20.
pub(crate) fn string<E>(s: &str, put: &mut impl FnMut(&[u8]) -> Result<(), E>) -> Result<(), E> {
    put(b"\"")?;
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
        put(&bytes[start..at])?;
        put(escape)?;
        start = at + 1;
    }
    put(&bytes[start..])?;
    put(b"\"")
}

/// The child request for `view`: its selected messages, then `tail` ([`Config::tail`]), in one block that never
/// holds more than `max_input_bytes` and is wiped when the caller finishes or drops it. An `Err` is the reason
/// the hook abstains without asking the classifier.
pub(crate) fn request(view: &[u8], cfg: &Config, tail: &[u8]) -> Result<Scratch, &'static str> {
    let view = View::read(view)?;
    if view.tool_count.unwrap_or(0) != 0 || view.has_tools.unwrap_or(0) != 0 {
        return Err(TOOLS_PRESENT);
    }
    // Core lends the text-complete field only beside the content, so an ungranted prompt lacks both.
    let document = view.content.ok_or("prompt_not_granted")?;
    if view.text_complete != Some(1) {
        return Err("incomplete_text_projection");
    }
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
    out.put(MESSAGES_START).map_err(|_| TOO_LARGE)?;
    let first = last.saturating_sub(cfg.previous_messages);
    read(
        document,
        Some((&mut out, cfg.max_input_bytes)),
        first..=last,
    )?;
    out.put(MESSAGES_END).map_err(|_| TOO_LARGE)?;
    out.put(tail).map_err(|_| TOO_LARGE)?;
    Ok(out)
}

/// Judges the classifier's answer against the settings: the chosen tier, or the reason to abstain.
pub(crate) fn classify<'c>(bytes: &[u8], cfg: &'c Config) -> Result<&'c Tier, &'static str> {
    let value: Classification<'_> = json::parse(bytes).map_err(|_| "malformed_result")?;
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
    if let Some(Probabilities {
        values: probabilities,
        invalid,
    }) = value.probabilities
    {
        if invalid
            || probabilities.len() != cfg.tiers.len()
            || cfg
                .tiers
                .iter()
                .any(|t| !probabilities.contains_key(&t.label))
            || probabilities
                .values()
                .any(|p| !p.is_finite() || !(0.0..=1.0).contains(p))
        {
            return Err("invalid_probability_schema");
        }
        const SUM_TOLERANCE: f64 = 1e-6;
        let terms = u32::try_from(probabilities.len()).map_err(|_| "invalid_probability_schema")?;
        // Match the classifier's allowance for rounding while parsing and adding each term.
        let rounding = f64::from(terms) * f64::EPSILON;
        let sum = probabilities.values().sum::<f64>();
        if !(1.0 - SUM_TOLERANCE - rounding..=1.0 + SUM_TOLERANCE + rounding).contains(&sum) {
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

/// Each candidate's index and borrowed member name, in view order, or an error for malformed records.
fn candidates(view: &[u8]) -> impl Iterator<Item = Result<(u32, &str), ()>> + '_ {
    Records::new(view).filter_map(|rec| {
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
        Some(Ok((candidate.index, member)))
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

/// Ensure there is at least one candidate the hook could prioritize before asking the classifier.
pub(crate) fn check_candidates(view: &[u8], cfg: &Config) -> Result<(), &'static str> {
    check_members(view, "no_candidates_match_any_tier", |member| {
        cfg.tiers.iter().any(|tier| tier.names_member(member))
    })
}

/// Look for a match, and validate every candidate even after finding one.
fn check_members(
    view: &[u8],
    no_match: &'static str,
    names_member: impl Fn(&str) -> bool,
) -> Result<(), &'static str> {
    let mut any = false;
    for candidate in candidates(view) {
        let (_, member) = candidate.map_err(|()| "view_malformed")?;
        any = any || names_member(member);
    }
    if any {
        Ok(())
    } else {
        Err(no_match)
    }
}

/// The answer for the chosen `tier`, written into `w`: VERDICT (PRIORITIZE), then ORDER, the u32 LE indices of
/// the view's candidates the tier authorises, in view order. It never invents a candidate: a malformed view or
/// a tier that authorises none is an abstain. The view is read twice (checked, then written) and none of it is
/// kept.
pub(crate) fn prefer(mut w: Reply, view: &[u8], tier: &Tier) -> Result<Answer, Full> {
    if let Err(reason) = check_members(view, "no_authorized_candidates", |member| {
        tier.names_member(member)
    }) {
        return abstain(w, reason);
    }
    w.put_pod(
        tag::VERDICT,
        &Verdict {
            verb: VERB_PRIORITIZE,
            reject_status: 0,
        },
    )?;
    w.put_u32s(tag::ORDER, |words| {
        candidates(view)
            .filter_map(Result::ok)
            .filter_map(|(index, member)| tier.names_member(member).then_some(index))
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

#[cfg(test)]
mod view_tests {
    use super::{tag, Reply, View, Writer, S_CONTENT_TYPE};

    #[test]
    fn rejects_conflicting_content_types_and_documents() {
        let mut types = Reply::new();
        types.put_fact_text(S_CONTENT_TYPE, "text/plain").unwrap();
        types.put_fact_text(S_CONTENT_TYPE, "text/example").unwrap();
        assert_eq!(View::read(types.as_bytes()).err(), Some("view_malformed"));

        let mut documents = Reply::new();
        documents.put(tag::CONTENT, b"sample a").unwrap();
        documents.put(tag::CONTENT, b"sample b").unwrap();
        assert_eq!(
            View::read(documents.as_bytes()).err(),
            Some("view_malformed")
        );
    }

    #[test]
    fn accepts_matching_content_types_and_documents() {
        let mut records = Reply::new();
        for _ in 0..2 {
            records.put_fact_text(S_CONTENT_TYPE, "text/plain").unwrap();
            records.put(tag::CONTENT, b"sample").unwrap();
            let view = View::read(records.as_bytes()).unwrap();
            assert_eq!(view.content_type, Some("text/plain"));
            assert_eq!(view.content, Some(&b"sample"[..]));
        }
    }
}
