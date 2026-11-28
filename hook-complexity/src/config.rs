// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

use crate::routing::{string, MIN_MESSAGES_BYTES};
use busbar_plugin_sdk::records::Full;
use serde::Deserialize;
use std::collections::BTreeSet;

pub(crate) const MAX_TIERS: usize = 32;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Tier {
    pub label: String,
    pub description: String,
    #[serde(default)]
    pub examples: Vec<String>,
    candidates: Vec<String>,
}

impl Tier {
    /// Selectors are sorted by `Config::parse` for allocation-free membership checks.
    pub(crate) fn names_member(&self, member: &str) -> bool {
        self.candidates
            .binary_search_by(|candidate| candidate.as_str().cmp(member))
            .is_ok()
    }
}
#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MissingConfidence {
    #[default]
    Abstain,
    Accept,
}
#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Mode {
    #[default]
    Prefer,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    /// One value, `prefer`: accepted and checked, never read.
    #[serde(default, rename = "mode")]
    _mode: Mode,
    pub classifier_model: String,
    pub tiers: Vec<Tier>,
    #[serde(default = "threshold")]
    pub min_confidence: f64,
    #[serde(default)]
    pub missing_confidence: MissingConfidence,
    #[serde(default)]
    pub previous_messages: usize,
    #[serde(default = "input_limit")]
    pub max_input_bytes: usize,
}
fn threshold() -> f64 {
    0.7
}
fn input_limit() -> usize {
    16_384
}
impl Config {
    /// Parse and validate the settings bytes (`check` and `open`, never per request), and build the part of
    /// every child request they fix ([`Config::tail`]). The one settings shape is the 1.x shape, so there is
    /// nothing older to convert and an unknown key is refused, not ignored.
    pub fn parse(settings: &[u8]) -> Result<(Self, Vec<u8>), String> {
        let mut cfg: Self = sonic_rs::from_slice(settings)
            .map_err(|e| format!("complexity settings: {}", words(&e)))?;
        cfg.validate()?;
        let tail = cfg.tail().map_err(|_| {
            format!(
                "max_input_bytes must fit the fixed request metadata and a minimum message budget of {MIN_MESSAGES_BYTES} bytes"
            )
        })?;
        for tier in &mut cfg.tiers {
            tier.candidates.sort();
        }
        Ok((cfg, tail))
    }
    /// The serialised part of every request that these settings fix: the classifier model, the tiers and the
    /// version, as they follow the messages (`,"model":..,"tiers":..,"version":1}`), keys sorted. Built once
    /// per instance (settings are immutable), so a request encodes only its messages.
    pub fn tail(&self) -> Result<Vec<u8>, Full> {
        let limit = self
            .max_input_bytes
            .checked_sub(MIN_MESSAGES_BYTES)
            .ok_or(Full)?;
        let mut out = Vec::new();
        let mut put = |bytes: &[u8]| {
            let end = out.len().checked_add(bytes.len()).ok_or(Full)?;
            if end > limit {
                return Err(Full);
            }
            if end > out.capacity() {
                let capacity = out.capacity().saturating_mul(2).max(end).min(limit);
                out.reserve_exact(capacity - out.len());
            }
            out.extend_from_slice(bytes);
            Ok(())
        };
        put(br#","model":"#)?;
        string(&self.classifier_model, &mut put)?;
        put(br#","tiers":["#)?;
        for (at, tier) in self.tiers.iter().enumerate() {
            if at > 0 {
                put(b",")?;
            }
            put(br#"{"description":"#)?;
            string(&tier.description, &mut put)?;
            put(br#","examples":["#)?;
            for (n, example) in tier.examples.iter().enumerate() {
                if n > 0 {
                    put(b",")?;
                }
                string(example, &mut put)?;
            }
            put(br#"],"label":"#)?;
            string(&tier.label, &mut put)?;
            put(b"}")?;
        }
        put(br#"],"version":1}"#)?;
        out.shrink_to_fit();
        Ok(out)
    }
    fn validate(&self) -> Result<(), String> {
        if self.classifier_model.is_empty() || self.classifier_model.len() > 256 {
            return Err("classifier_model must be 1 to 256 UTF-8 bytes long".into());
        }
        if !self.min_confidence.is_finite()
            || self.min_confidence < 0.0
            || self.min_confidence > 1.0
        {
            return Err("min_confidence must be finite in [0, 1]".into());
        }
        if self.previous_messages > 32 {
            return Err("previous_messages must be 0 to 32".into());
        }
        if !(256..=65_536).contains(&self.max_input_bytes) {
            return Err("max_input_bytes must be 256 to 65536".into());
        }
        if !(2..=MAX_TIERS).contains(&self.tiers.len()) {
            return Err(format!("configure 2 to {MAX_TIERS} tiers"));
        }
        let mut labels = BTreeSet::new();
        for (index, tier) in self.tiers.iter().enumerate() {
            if !(1..=128).contains(&tier.label.len()) {
                return Err(format!(
                    "tiers[{index}].label must be 1 to 128 UTF-8 bytes long"
                ));
            }
            if !labels.insert(&tier.label) {
                return Err(format!(
                    "tiers[{index}].label must be distinct across tiers"
                ));
            }
            if !(1..=4_096).contains(&tier.description.len()) {
                return Err(format!(
                    "tiers[{index}].description must be 1 to 4096 UTF-8 bytes long"
                ));
            }
            if tier.examples.len() > 16 {
                return Err(format!(
                    "tiers[{index}].examples must contain at most 16 items"
                ));
            }
            if let Some(item) = tier
                .examples
                .iter()
                .position(|example| example.len() > 4_096)
            {
                return Err(format!(
                    "tiers[{index}].examples[{item}] must be at most 4096 UTF-8 bytes long"
                ));
            }
            if !(1..=128).contains(&tier.candidates.len()) {
                return Err(format!(
                    "tiers[{index}].candidates must contain 1 to 128 items"
                ));
            }
            if let Some(item) = tier
                .candidates
                .iter()
                .position(|candidate| !(1..=256).contains(&candidate.len()))
            {
                return Err(format!(
                    "tiers[{index}].candidates[{item}] must be 1 to 256 UTF-8 bytes long"
                ));
            }
        }
        Ok(())
    }
}

/// Keep syntax diagnostics on one line and redact deserialization errors that can contain settings data.
fn words(e: &sonic_rs::Error) -> String {
    if e.is_unmatched_type() {
        return "invalid field, type, or value".into();
    }
    let text = e.to_string();
    if e.line() == 0 {
        return text;
    }
    let position = format!(" at line {} column {}", e.line(), e.column());
    text.match_indices(&position)
        .map(|(at, _)| at)
        .find(|&at| {
            let rest = &text[at + position.len()..];
            rest.is_empty() || rest.starts_with("\n\n\t")
        })
        .map_or_else(|| text.clone(), |at| text[..at].to_owned())
}
