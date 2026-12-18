// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The pure half of the hook: the child request built from the view, the classifier's answer judged against
//! the settings, and the answer records written (IF §8.4). Nothing here touches the host.

use crate::config::{Config, MissingConfidence, Tier, MAX_TIERS};
use busbar_plugin_sdk::json;
use busbar_plugin_sdk::secure::SecureVec;
use busbar_plugin_sdk::typed::hook::{Candidate, Item, OpinionIo, Part, Signal, View};
use busbar_plugin_sdk::typed::Full;
use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use smallvec::SmallVec;
use std::borrow::Cow;
use std::fmt;
use std::marker::PhantomData;
use std::ops::RangeInclusive;

/// Why the hook abstained (for the log; the reason goes no further), or `None` when it gave an opinion.
pub(crate) type Abstained = Option<&'static str>;

/// The two opinions this hook gives, so the pure half can be driven without the SDK's sink (the production one is
/// [`OpinionIo`]).
pub(crate) trait Opine {
    /// No opinion.
    fn abstain(&mut self) -> Result<(), Full>;
    /// Route to these candidates first, in this order.
    fn prioritize(&mut self, set: impl IntoIterator<Item = u32>) -> Result<(), Full>;
}

impl Opine for OpinionIo {
    fn abstain(&mut self) -> Result<(), Full> {
        OpinionIo::abstain(self)
    }
    fn prioritize(&mut self, set: impl IntoIterator<Item = u32>) -> Result<(), Full> {
        OpinionIo::prioritize(self, set)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Classification<'a> {
    version: u32,
    #[serde(borrow)]
    label: Cow<'a, str>,
    confidence: Option<f64>,
    #[serde(borrow)]
    probabilities: Option<Probabilities<'a>>,
    #[serde(borrow)]
    source: Cow<'a, str>,
    #[serde(borrow)]
    schema: Cow<'a, str>,
}

struct Probabilities<'a> {
    values: SmallVec<[(Cow<'a, str>, f64); MAX_TIERS]>,
    invalid: bool,
}

/// Use the same borrow-or-own string decoding as the top-level classifier labels.
#[derive(Deserialize)]
#[serde(transparent)]
struct ProbabilityLabel<'a>(#[serde(borrow)] Cow<'a, str>);

struct ProbabilityLabelSeed;

impl<'de> DeserializeSeed<'de> for ProbabilityLabelSeed {
    type Value = Cow<'de, str>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        ProbabilityLabel::deserialize(d).map(|label| label.0)
    }
}

impl<'de: 'a, 'a> Deserialize<'de> for Probabilities<'a> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Distribution<'a>(PhantomData<&'a str>);

        impl<'de: 'a, 'a> Visitor<'de> for Distribution<'a> {
            type Value = Probabilities<'a>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a map from tier labels to probabilities")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut values = SmallVec::<[(Cow<'a, str>, f64); MAX_TIERS]>::new();
                let mut invalid = false;
                // Keep decoding numeric values so a malformed result still takes precedence.
                while let Some(label) = map.next_key_seed(ProbabilityLabelSeed)? {
                    let probability = map.next_value::<f64>()?;
                    if values.len() == MAX_TIERS {
                        invalid = true;
                        continue;
                    }
                    // Preserve lexicographic summation order and keep the first value for a label.
                    match values.binary_search_by(|(key, _)| key.cmp(&label)) {
                        Ok(_) => invalid = true,
                        Err(at) => values.insert(at, (label, probability)),
                    }
                }
                Ok(Probabilities { values, invalid })
            }
        }

        d.deserialize_map(Distribution(PhantomData))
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

/// The parts of the view this hook reads: projection fields, the content type, the content document and
/// (when validating for dispatch) whether every candidate is well-framed and at least one matches a tier.
struct Seen<'a> {
    tool_count: Option<u64>,
    has_tools: Option<u64>,
    text_complete: Option<u64>,
    content_type: Option<&'a str>,
    content: Option<&'a [u8]>,
    candidates: Result<bool, &'static str>,
    candidate_count: usize,
    first_tier_mask: Option<u32>,
    distinct_tier_masks: bool,
}

impl<'a> Seen<'a> {
    fn tools_present(&self) -> bool {
        self.tool_count.unwrap_or(0) != 0 || self.has_tools.unwrap_or(0) != 0
    }

    fn read(view: View<'a>, cfg: Option<&Config>) -> Result<Self, &'static str> {
        let mut seen = Seen {
            tool_count: None,
            has_tools: None,
            text_complete: None,
            content_type: None,
            content: None,
            candidates: Ok(false),
            candidate_count: 0,
            first_tier_mask: None,
            distinct_tier_masks: false,
        };
        for item in view.items() {
            match item.map_err(|_| "view_malformed")? {
                Item::Text(signal, value) if signal == Signal::CONTENT_TYPE => {
                    if *seen.content_type.get_or_insert(value) != value {
                        return Err("view_malformed");
                    }
                }
                Item::Field(key, value) => {
                    let field = match key {
                        FIELD_TOOL_COUNT => &mut seen.tool_count,
                        FIELD_HAS_TOOLS => &mut seen.has_tools,
                        FIELD_TEXT_COMPLETE => &mut seen.text_complete,
                        _ => continue,
                    };
                    let value = decimal(value)?;
                    if *field.get_or_insert(value) != value {
                        return Err("view_malformed");
                    }
                }
                Item::Content(body) if *seen.content.get_or_insert(body) != body => {
                    return Err("view_malformed");
                }
                Item::Candidate(candidate) if !seen.tools_present() => {
                    if let (Some(cfg), Ok(any)) = (cfg, &mut seen.candidates) {
                        match candidate_member(&candidate) {
                            Ok(member) if !seen.distinct_tier_masks => {
                                let mut mask = 0u32;
                                for (idx, tier) in cfg.tiers.iter().enumerate() {
                                    if tier.names_member(member) {
                                        mask |= 1u32 << idx;
                                    }
                                }
                                *any = *any || mask != 0;
                                seen.candidate_count += 1;
                                match seen.first_tier_mask {
                                    None => seen.first_tier_mask = Some(mask),
                                    Some(first) if first != mask => {
                                        seen.distinct_tier_masks = true;
                                    }
                                    Some(_) => {}
                                }
                            }
                            Ok(_) => {}
                            Err(()) => seen.candidates = Err("view_malformed"),
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(seen)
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

enum RequestSink<'o> {
    Buffer(&'o mut SecureVec),
    Count,
}

struct OutWriter<'o> {
    sink: RequestSink<'o>,
    len: usize,
    limit: usize,
}

impl OutWriter<'_> {
    fn remaining(&self) -> usize {
        self.limit - self.len
    }

    fn put(&mut self, bytes: &[u8]) -> Result<(), ()> {
        let next = self
            .len
            .checked_add(bytes.len())
            .filter(|&n| n <= self.limit)
            .ok_or(())?;
        if let RequestSink::Buffer(out) = &mut self.sink {
            out.extend(bytes).map_err(|_| ())?;
        }
        self.len = next;
        Ok(())
    }
}

/// What one read of the document keeps. The document is read twice and no message is copied out of it: the
/// first read finds the last `user` message, the second writes the window that ends there into the request.
struct Scan<'a, 'o> {
    /// The request writer and its byte limit (second read only).
    out: Option<&'a mut OutWriter<'o>>,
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

impl<'a, 'o> Scan<'a, 'o> {
    /// The reader for the value at `at`.
    fn at(&mut self, at: At) -> Reader<'_, 'a, 'o> {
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
        if let Some(out) = self.out.as_mut() {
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

struct Reader<'s, 'a, 'o> {
    at: At,
    scan: &'s mut Scan<'a, 'o>,
}

impl<'de, 'a, 'o> DeserializeSeed<'de> for Reader<'_, 'a, 'o> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        if matches!(self.at, At::Tools) {
            d.deserialize_seq(self)
        } else {
            d.deserialize_any(self)
        }
    }
}

impl<'de, 'a, 'o> Visitor<'de> for Reader<'_, 'a, 'o> {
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
        if let Some(out) = scan.out.as_ref() {
            if !asked {
                return scan.refuse::<E>(UNSUPPORTED);
            }
            // Escaping can only increase the size of the text, which also needs two quotes.
            if v.len().saturating_add(2) > out.remaining() {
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
    out: Option<&mut OutWriter<'_>>,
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

fn build_request(
    view: &Seen<'_>,
    cfg: &Config,
    tail: &[u8],
    eligible: bool,
) -> Result<Option<SecureVec>, &'static str> {
    if view.tools_present() {
        return Err(TOOLS_PRESENT);
    }
    // Core lends the text-complete field only beside the content, so an ungranted prompt lacks both.
    let document = view.content.ok_or("prompt_not_granted")?;
    // The content type comes first: a plane that does not project conversation1 has no text to attest complete.
    if view.content_type != Some(READS_CONTENT_TYPE) {
        return Err("unsupported_content_type");
    }
    if view.text_complete != Some(1) {
        return Err("incomplete_text_projection");
    }
    let document = std::str::from_utf8(document).map_err(|_| UNSUPPORTED)?;
    if json::exceeds_max_depth(document.as_bytes(), json::MAX_JSON_DEPTH) {
        return Err(UNSUPPORTED);
    }
    let last = read(document, None, 0..=0)?.ok_or("missing_user_request")?;
    // Skip request buffer allocation for ineligible candidate sets while still checking byte bounds and errors.
    let mut storage = if eligible {
        let room = (document.len() + tail.len()).min(cfg.max_input_bytes);
        Some(SecureVec::with_capacity(room).map_err(|_| "request_allocation_failed")?)
    } else {
        None
    };
    let mut writer = OutWriter {
        sink: match storage.as_mut() {
            Some(buf) => RequestSink::Buffer(buf),
            None => RequestSink::Count,
        },
        len: 0,
        limit: cfg.max_input_bytes,
    };
    writer.put(MESSAGES_START).map_err(|()| TOO_LARGE)?;
    let first = last.saturating_sub(cfg.previous_messages);
    read(document, Some(&mut writer), first..=last)?;
    writer.put(MESSAGES_END).map_err(|()| TOO_LARGE)?;
    writer.put(tail).map_err(|()| TOO_LARGE)?;
    Ok(storage)
}

/// The child request for `view`: its selected messages, then `tail` ([`Config::tail`]), in one block that never
/// holds more than `max_input_bytes` and is wiped when the caller finishes or drops it. An `Err` is the reason
/// the hook abstains without asking the classifier.
#[cfg(test)]
pub(crate) fn request(
    view: View<'_>,
    cfg: &Config,
    tail: &[u8],
) -> Result<SecureVec, &'static str> {
    let view = Seen::read(view, None)?;
    build_request(&view, cfg, tail, true).map(|req| req.unwrap_or_default())
}

/// One pre-dispatch view pass: reads the projection, validates candidates alongside it, builds the child
/// request, and checks candidate eligibility only after request validation succeeds so abstention precedence
/// stays unchanged.
pub(crate) fn prepare(
    view: View<'_>,
    cfg: &Config,
    tail: &[u8],
) -> Result<SecureVec, &'static str> {
    let seen = Seen::read(view, Some(cfg))?;
    let eligible = matches!(seen.candidates, Ok(true))
        && seen.candidate_count >= 2
        && seen.distinct_tier_masks;
    let request = build_request(&seen, cfg, tail, eligible)?;
    if !seen.candidates? {
        return Err("no_candidates_match_any_tier");
    }
    if seen.candidate_count < 2 || !seen.distinct_tier_masks {
        return Err("uniform_candidate_tiers");
    }
    request.ok_or("uniform_candidate_tiers")
}

/// Whether `version`, `source` and `schema` name an answer schema this hook reads.
fn supported(version: u32, source: &str, schema: &str) -> bool {
    version == 1
        && matches!(
            (source, schema),
            ("jev", "jev-choice-v1")
                | ("nanojev", "nanojev-choice-v1")
                | ("openai-decisions", "openai-choice-v1")
                | ("gemini-decisions", "gemini-choice-v1")
        )
}

/// Why an answer that does not parse as [`Classification`] is refused. One that names a schema this hook does
/// not read is an unsupported schema whatever its other fields, so the log tells a version mismatch apart from a
/// corrupt answer.
fn unparsed(bytes: &[u8]) -> &'static str {
    enum VersionToken {
        Supported(u32),
        Other,
    }

    struct TokenKey(bool);

    impl<'de> Deserialize<'de> for TokenKey {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct KeyVisitor;
            impl<'de> Visitor<'de> for KeyVisitor {
                type Value = TokenKey;
                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("a map key")
                }
                fn visit_borrowed_str<E: serde::de::Error>(
                    self,
                    v: &'de str,
                ) -> Result<Self::Value, E> {
                    Ok(TokenKey(json::is_number_token(v)))
                }
                fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Self::Value, E> {
                    Ok(TokenKey(false))
                }
            }
            d.deserialize_str(KeyVisitor)
        }
    }

    struct NumberLexeme(VersionToken);

    impl<'de> Deserialize<'de> for NumberLexeme {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct LexemeVisitor;
            impl Visitor<'_> for LexemeVisitor {
                type Value = NumberLexeme;
                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("a number lexeme")
                }
                fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                    let version = match v.parse::<u32>() {
                        Ok(version) => VersionToken::Supported(version),
                        Err(_) => VersionToken::Other,
                    };
                    Ok(NumberLexeme(version))
                }
            }
            d.deserialize_str(LexemeVisitor)
        }
    }

    impl<'de> Deserialize<'de> for VersionToken {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct VersionVisitor;
            impl<'de> Visitor<'de> for VersionVisitor {
                type Value = VersionToken;
                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("a version value")
                }
                fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Self::Value, E> {
                    Ok(u32::try_from(v).map_or(VersionToken::Other, VersionToken::Supported))
                }
                fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Self::Value, E> {
                    Ok(u32::try_from(v).map_or(VersionToken::Other, VersionToken::Supported))
                }
                fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
                    Ok(VersionToken::Other)
                }
                fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
                    Ok(VersionToken::Other)
                }
                fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Self::Value, E> {
                    Ok(VersionToken::Other)
                }
                fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                    Ok(VersionToken::Other)
                }
                fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                    Ok(VersionToken::Other)
                }
                fn visit_some<D2: Deserializer<'de>>(
                    self,
                    d: D2,
                ) -> Result<Self::Value, D2::Error> {
                    d.deserialize_any(self)
                }
                fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                    while seq.next_element::<IgnoredAny>()?.is_some() {}
                    Ok(VersionToken::Other)
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                    if let Some(TokenKey(is_number)) = map.next_key::<TokenKey>()? {
                        if is_number {
                            let NumberLexeme(version) = map.next_value::<NumberLexeme>()?;
                            let mut extra = false;
                            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {
                                extra = true;
                            }
                            if extra {
                                return Ok(VersionToken::Other);
                            }
                            return Ok(version);
                        }
                        let _ = map.next_value::<IgnoredAny>()?;
                        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                    }
                    Ok(VersionToken::Other)
                }
            }
            d.deserialize_any(VersionVisitor)
        }
    }

    #[derive(Deserialize)]
    struct Named<'a> {
        version: VersionToken,
        #[serde(borrow)]
        source: Cow<'a, str>,
        #[serde(borrow)]
        schema: Cow<'a, str>,
    }
    match json::parse::<Named<'_>>(bytes) {
        Ok(named) => match named.version {
            VersionToken::Supported(version)
                if supported(version, &named.source, &named.schema) =>
            {
                "malformed_result"
            }
            VersionToken::Supported(_) | VersionToken::Other => "unsupported_result_schema",
        },
        Err(_) => "malformed_result",
    }
}

/// Judges the classifier's answer against the settings: the chosen tier, or the reason to abstain.
pub(crate) fn classify<'c>(bytes: &[u8], cfg: &'c Config) -> Result<&'c Tier, &'static str> {
    if bytes.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return Err("malformed_result");
    }
    let value: Classification<'_> = json::parse(bytes).map_err(|_| unparsed(bytes))?;
    if !supported(value.version, &value.source, &value.schema) {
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
        let find = |label: &str| probabilities.binary_search_by(|(key, _)| key.as_ref().cmp(label));
        if invalid
            || probabilities.len() != cfg.tiers.len()
            || cfg.tiers.iter().any(|t| find(&t.label).is_err())
            || probabilities
                .iter()
                .any(|(_, p)| !p.is_finite() || !(0.0..=1.0).contains(p))
        {
            return Err("invalid_probability_schema");
        }
        const SUM_TOLERANCE: f64 = 1e-6;
        let terms = u32::try_from(probabilities.len()).map_err(|_| "invalid_probability_schema")?;
        // Match the classifier's allowance for rounding while parsing and adding each term.
        let rounding = f64::from(terms) * f64::EPSILON;
        let sum = probabilities.iter().map(|(_, p)| p).sum::<f64>();
        if !(1.0 - SUM_TOLERANCE - rounding..=1.0 + SUM_TOLERANCE + rounding).contains(&sum) {
            return Err("invalid_probability_schema");
        }
        let selected =
            probabilities[find(&value.label).map_err(|_| "invalid_probability_schema")?].1;
        if probabilities.iter().any(|(_, p)| *p > selected) {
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
fn candidates<'a>(view: View<'a>) -> impl Iterator<Item = Result<(u32, &'a str), ()>> + 'a {
    view.items().filter_map(|item| match item {
        Err(_) => Some(Err(())),
        Ok(Item::Candidate(candidate)) => {
            Some(candidate_member(&candidate).map(|member| (candidate.index(), member)))
        }
        Ok(_) => None,
    })
}

/// The single member name of a well-framed candidate.
fn candidate_member<'a>(candidate: &Candidate<'a>) -> Result<&'a str, ()> {
    let mut member = None;
    for part in candidate.parts() {
        if let Part::Member(name) = part.map_err(|_| ())? {
            if member.is_some() {
                return Err(());
            }
            member = Some(name);
        }
    }
    member.ok_or(())
}

/// Look for a match, and validate every candidate even after finding one.
fn check_members(
    view: View<'_>,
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

/// The opinion for the chosen `tier`: PRIORITIZE with the indices of the view's candidates the tier authorises,
/// in view order. It never invents a candidate: a malformed view or a tier that authorises none is an abstain.
/// The view is read twice (checked, then written) and none of it is kept.
pub(crate) fn prefer(out: &mut impl Opine, view: View<'_>, tier: &Tier) -> Result<Abstained, Full> {
    if let Err(reason) = check_members(view, "no_authorized_candidates", |member| {
        tier.names_member(member)
    }) {
        return abstain(out, reason);
    }
    out.prioritize(
        candidates(view)
            .filter_map(Result::ok)
            .filter_map(|(index, member)| tier.names_member(member).then_some(index)),
    )?;
    Ok(None)
}

/// The ABSTAIN opinion, and why.
pub(crate) fn abstain(out: &mut impl Opine, reason: &'static str) -> Result<Abstained, Full> {
    out.abstain()?;
    Ok(Some(reason))
}

#[cfg(test)]
#[path = "view_tests.rs"]
mod view_tests;
