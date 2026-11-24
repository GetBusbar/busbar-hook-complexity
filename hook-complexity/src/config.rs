// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

use crate::routing::string;
use serde::Deserialize;
use std::collections::BTreeSet;

const MAX_TIER_TEXT_BYTES: usize = 4096;

#[derive(Deserialize)]
#[serde(rename = "Tier", deny_unknown_fields)]
struct TierSettings {
    label: String,
    description: String,
    #[serde(default)]
    examples: Vec<String>,
    candidates: Vec<String>,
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
#[serde(rename = "Config", deny_unknown_fields)]
struct Settings {
    /// One value, `prefer`: accepted and checked, never read.
    #[serde(default, rename = "mode")]
    _mode: Mode,
    classifier_model: String,
    tiers: Vec<TierSettings>,
    #[serde(default = "threshold")]
    min_confidence: f64,
    #[serde(default)]
    missing_confidence: MissingConfidence,
    #[serde(default)]
    previous_messages: usize,
    #[serde(default = "input_limit")]
    max_input_bytes: usize,
}
fn threshold() -> f64 {
    0.7
}
fn input_limit() -> usize {
    16_384
}

/// The parts of a tier needed after the request tail is encoded.
pub(crate) struct Tier {
    pub label: String,
    candidates: Vec<String>,
}

impl Tier {
    pub fn authorises(&self, member: &str) -> bool {
        self.candidates
            .binary_search_by(|candidate| candidate.as_str().cmp(member))
            .is_ok()
    }
}

pub(crate) struct Config {
    pub tiers: Vec<Tier>,
    pub min_confidence: f64,
    pub missing_confidence: MissingConfidence,
    pub previous_messages: usize,
    pub max_input_bytes: usize,
    pub tail: Vec<u8>,
}

impl Config {
    /// Parse the operator's settings once and keep only data used by routing.
    pub fn parse(settings: &[u8]) -> Result<Self, String> {
        let cfg: Settings = sonic_rs::from_slice(settings)
            .map_err(|e| format!("complexity settings: {}", words(&e)))?;
        cfg.validate()?;
        let tail = cfg.tail()?;
        let mut tiers: Vec<Tier> = cfg
            .tiers
            .into_iter()
            .map(|mut tier| {
                tier.candidates.sort_unstable();
                tier.candidates.dedup();
                Tier {
                    label: tier.label,
                    candidates: tier.candidates,
                }
            })
            .collect();
        // The serialized tail keeps configuration order. Lookups use label order.
        tiers.sort_unstable_by(|a, b| a.label.cmp(&b.label));
        Ok(Self {
            tiers,
            min_confidence: cfg.min_confidence,
            missing_confidence: cfg.missing_confidence,
            previous_messages: cfg.previous_messages,
            max_input_bytes: cfg.max_input_bytes,
            tail,
        })
    }
}

impl Settings {
    /// The serialised part of every request that these settings fix: the classifier model, the tiers and the
    /// version, as they follow the messages (`,"model":..,"tiers":..,"version":1}`), keys sorted. Built once
    /// per instance (settings are immutable), so a request encodes only its messages.
    fn tail(&self) -> Result<Vec<u8>, &'static str> {
        let mut out = Vec::new();
        let mut put = |bytes: &[u8]| {
            if bytes.len() > self.max_input_bytes - out.len() {
                return Err("tier configuration exceeds input byte limit");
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
            return Err("classifier_model must be a configured target binding name".into());
        }
        if !self.min_confidence.is_finite()
            || self.min_confidence < 0.0
            || self.min_confidence > 1.0
        {
            return Err("min_confidence must be finite in [0, 1]".into());
        }
        if self.previous_messages > 32 || !(256..=65_536).contains(&self.max_input_bytes) {
            return Err("history or input byte limit out of bounds".into());
        }
        if !(2..=32).contains(&self.tiers.len()) {
            return Err("configure 2..32 tiers".into());
        }
        let mut labels = BTreeSet::new();
        for t in &self.tiers {
            if t.label.is_empty()
                || t.label.len() > 128
                || !labels.insert(&t.label)
                || t.description.is_empty()
                || t.description.len() > MAX_TIER_TEXT_BYTES
                || t.examples.len() > 16
                || t.examples.iter().any(|e| e.len() > MAX_TIER_TEXT_BYTES)
                || t.candidates.is_empty()
                || t.candidates.len() > 128
                || t.candidates.iter().any(|c| c.is_empty() || c.len() > 256)
            {
                return Err("invalid tier definition or candidate selector".into());
            }
        }
        Ok(())
    }
}

/// sonic-rs's words for `e`, without the ` at line L column C` and input fragment it appends: the fragment
/// would echo the operator's bag, and a refusal is one line.
fn words(e: &sonic_rs::Error) -> String {
    let mut text = e.to_string();
    if e.line() == 0 {
        return text;
    }
    let position = format!(" at line {} column {}", e.line(), e.column());
    let suffix = text.match_indices(&position).map(|(at, _)| at).find(|&at| {
        let rest = &text[at + position.len()..];
        rest.is_empty() || rest.starts_with("\n\n\t")
    });
    if let Some(at) = suffix {
        text.truncate(at);
    }
    text
}
