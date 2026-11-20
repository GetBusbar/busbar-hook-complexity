// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Pure request building, classifier response validation, and candidate prioritization.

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

/// Abstention reason for debug logging, or `None` when an opinion was emitted.
pub(crate) type Abstained = Option<&'static str>;

/// Sink for hook opinions (`OpinionIo` in production).
pub(crate) trait Opine {
    fn abstain(&mut self) -> Result<(), Full>;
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

/// Preserves zero-copy borrowing for unescaped probability keys.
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

pub(crate) const READS_CONTENT_TYPE: &str = "conversation1";
pub(crate) const FIELD_TOOL_COUNT: &str = "tool_count";
pub(crate) const FIELD_HAS_TOOLS: &str = "has_tools";
pub(crate) const FIELD_TEXT_COMPLETE: &str = "request_text_complete";

struct Seen<'a> {
    tool_count: Option<u64>,
    has_tools: Option<u64>,
    text_complete: Option<u64>,
    content_type: Option<&'a str>,
    content: Option<&'a [u8]>,
    candidates: Result<bool, &'static str>,
    first_tier_mask: Option<u32>,
    distinct_tier_masks: bool,
}

impl<'a> Seen<'a> {
    fn tools_present(&self) -> bool {
        self.tool_count.unwrap_or(0) != 0 || self.has_tools.unwrap_or(0) != 0
    }

    /// Whether some classifier answer could change the routing order.
    fn eligibility(&self) -> Result<(), &'static str> {
        if !self.candidates? {
            return Err("no_candidates_match_any_tier");
        }
        if !self.distinct_tier_masks {
            return Err("uniform_candidate_tiers");
        }
        Ok(())
    }

    fn read(view: View<'a>, cfg: Option<&Config>) -> Result<Self, &'static str> {
        let mut seen = Seen {
            tool_count: None,
            has_tools: None,
            text_complete: None,
            content_type: None,
            content: None,
            candidates: Ok(false),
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

/// Whether the first byte past leading whitespace opens a JSON object.
pub(crate) fn opens_object(bytes: &[u8]) -> bool {
    bytes.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'{')
}

fn decimal(value: &[u8]) -> Result<u64, &'static str> {
    std::str::from_utf8(value)
        .ok()
        .and_then(|text| text.parse().ok())
        .ok_or("view_malformed")
}

const UNSUPPORTED: &str = "unsupported_message_projection";
const TOOLS_PRESENT: &str = "unsupported_tool_projection";
const TOO_LARGE: &str = "input_byte_limit";
const MESSAGES_START: &[u8] = br#"{"messages":["#;
const MESSAGES_END: &[u8] = b"]";
pub(crate) const MIN_MESSAGES_BYTES: usize =
    MESSAGES_START.len() + br#"{"role":"user","text":"x"}"#.len() + MESSAGES_END.len();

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

/// Two-pass document scanner: pass 1 locates the last user message, pass 2 writes the window.
struct Scan<'a, 'o> {
    out: Option<&'a mut OutWriter<'o>>,
    window: RangeInclusive<usize>,
    index: usize,
    // Bitmask: 1 = role, 2 = content.
    seen: u8,
    last_user: Option<usize>,
    has_tools: bool,
    refused: Option<&'static str>,
}

impl<'a, 'o> Scan<'a, 'o> {
    fn at(&mut self, at: At) -> Reader<'_, 'a, 'o> {
        Reader { at, scan: self }
    }
    fn refuse<E: serde::de::Error>(&mut self, reason: &'static str) -> Result<(), E> {
        self.refused.get_or_insert(reason);
        // Pass 1 validates the entire document; only pass 2 can abort early.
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
    // Non-text content parts are only rejected for messages inside the selected window.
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

/// Writes `s` as a JSON string, escaping `"`, `\`, and control bytes < 0x20.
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
) -> Result<SecureVec, &'static str> {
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
    // A number that keeps its lexeme deserializes as a map, so the visitor cannot tell it from an object.
    if !opens_object(document.as_bytes()) {
        return Err(UNSUPPORTED);
    }
    if json::exceeds_max_depth(document.as_bytes(), json::MAX_JSON_DEPTH) {
        return Err(UNSUPPORTED);
    }
    let last = read(document, None, 0..=0)?.ok_or("missing_user_request")?;
    // Skip request buffer allocation for ineligible candidate sets while still checking byte bounds and errors.
    let mut storage = SecureVec::new();
    let sink = if eligible {
        let room = (document.len() + tail.len()).min(cfg.max_input_bytes);
        storage = SecureVec::with_capacity(room).map_err(|_| "request_allocation_failed")?;
        RequestSink::Buffer(&mut storage)
    } else {
        RequestSink::Count
    };
    let mut writer = OutWriter {
        sink,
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

#[cfg(test)]
pub(crate) fn request(
    view: View<'_>,
    cfg: &Config,
    tail: &[u8],
) -> Result<SecureVec, &'static str> {
    let view = Seen::read(view, None)?;
    build_request(&view, cfg, tail, true)
}

/// Single pre-dispatch pass: validates projection and candidates while preserving abstention precedence.
pub(crate) fn prepare(
    view: View<'_>,
    cfg: &Config,
    tail: &[u8],
) -> Result<SecureVec, &'static str> {
    let seen = Seen::read(view, Some(cfg))?;
    let eligibility = seen.eligibility();
    // A request error takes precedence over an ineligible candidate set.
    let request = build_request(&seen, cfg, tail, eligibility.is_ok())?;
    eligibility.map(|()| request)
}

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

/// Distinguishes an unsupported schema version from a malformed response.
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

pub(crate) fn classify<'c>(bytes: &[u8], cfg: &'c Config) -> Result<&'c Tier, &'static str> {
    if !opens_object(bytes) {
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
            || probabilities.iter().any(|(_, p)| !(0.0..=1.0).contains(p))
        {
            return Err("invalid_probability_schema");
        }
        let tolerance = match &*value.source {
            "gemini-decisions" => 0.01,
            "nanojev" => 1e-5,
            _ => 1e-6,
        };
        let terms = u32::try_from(probabilities.len()).map_err(|_| "invalid_probability_schema")?;
        // Match the classifier's allowance for rounding while parsing and adding each term.
        let rounding = f64::from(terms) * f64::EPSILON;
        let sum = probabilities.iter().map(|(_, p)| p).sum::<f64>();
        if !(1.0 - tolerance - rounding..=1.0 + tolerance + rounding).contains(&sum) {
            return Err("invalid_probability_schema");
        }
        let selected =
            probabilities[find(&value.label).map_err(|_| "invalid_probability_schema")?].1;
        if probabilities.iter().any(|(_, p)| *p > selected) {
            return Err("choice_contradicts_probabilities");
        }
    }
    match value.confidence {
        Some(c) if !(0.0..=1.0).contains(&c) => Err("invalid_confidence"),
        Some(c) if c < cfg.min_confidence => Err("low_confidence"),
        None if matches!(cfg.missing_confidence, MissingConfidence::Abstain) => {
            Err("missing_confidence")
        }
        _ => Ok(tier),
    }
}

fn candidates<'a>(view: View<'a>) -> impl Iterator<Item = Result<(u32, &'a str), ()>> + 'a {
    view.items().filter_map(|item| match item {
        Err(_) => Some(Err(())),
        Ok(Item::Candidate(candidate)) => {
            Some(candidate_member(&candidate).map(|member| (candidate.index(), member)))
        }
        Ok(_) => None,
    })
}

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

// Validates every candidate even after finding a match.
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

/// Emits PRIORITIZE for tier-authorized candidates in view order, using two passes without retaining the view.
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

pub(crate) fn abstain(out: &mut impl Opine, reason: &'static str) -> Result<Abstained, Full> {
    out.abstain()?;
    Ok(Some(reason))
}

#[cfg(test)]
#[path = "view_tests.rs"]
mod view_tests;
