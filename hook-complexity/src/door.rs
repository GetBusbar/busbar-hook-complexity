// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The hook's door: the `Hook` kind over the pure half in `routing` (IF §8.4). The classifier is asked
//! through `on_io` (an opinion that needs I/O), once per call; the view and the answer are records.

use crate::config::Config;
use crate::routing::{self, Verdict};
use crate::ALIAS;
use busbar_plugin_abi::fail::{refused, Fail};
use busbar_plugin_abi::hook;
use busbar_plugin_abi::host::{level, Host, HostExt};
use busbar_plugin_abi::need::ChainBytes;
use busbar_plugin_abi::plugin::{Describe, Endpoints, Open};
use busbar_plugin_abi::records::Reply;
use busbar_plugin_abi::Hook;
use std::future::Future;

/// The settings schema core validates the config against before `open`.
const SCHEMA: &str = include_str!("../settings.schema.json");

/// The classifier. One call asks the configured classifier target with the request `routing` built and returns
/// its answer bytes, or the reason the hook abstains.
///
/// GAP (ABI-MIN3-INTERFACE §8.4, §6): MIN-3 gives a hook no step that dispatches to a configured model target.
/// 1.5.5 reached it through the host's invocation-bound `hook_child`; the interface carries only OPEN, FETCH,
/// SECRET, RECORD and DIRECTORY steps, none of which names a classifier target. [`HostChild`] therefore
/// abstains until core adds that step (W2-SW-HOOK); everything around it is final.
pub(crate) trait Child {
    fn ask<'a>(
        &'a self,
        payload: &'a [u8],
    ) -> impl Future<Output = Result<Vec<u8>, &'static str>> + Send + 'a;
}

/// The production classifier: see the GAP on [`Child`].
pub(crate) struct HostChild;

impl Child for HostChild {
    fn ask<'a>(
        &'a self,
        payload: &'a [u8],
    ) -> impl Future<Output = Result<Vec<u8>, &'static str>> + Send + 'a {
        async move {
            let _ = payload;
            Err("child_dispatch_unavailable")
        }
    }
}

/// The view's bytes, readable only inside the call that owns them.
pub(crate) trait ViewBytes: Sized {
    fn with<R>(&self, f: impl FnOnce(&[u8]) -> R) -> R;
    /// The last read: it ends the view's life with the call.
    fn take<R>(self, f: impl FnOnce(&[u8]) -> R) -> R {
        self.with(f)
    }
}

impl ViewBytes for ChainBytes {
    fn with<R>(&self, f: impl FnOnce(&[u8]) -> R) -> R {
        ChainBytes::with(self, f)
    }
}

impl ViewBytes for &[u8] {
    fn with<R>(&self, f: impl FnOnce(&[u8]) -> R) -> R {
        f(self)
    }
}

/// One routing decision: build the request from the view, ask the classifier once, judge its answer, and order
/// the view's candidates by the chosen tier. Every refusal along the way is an abstain with its reason.
pub(crate) async fn decide<C: Child, V: ViewBytes>(
    child: &C,
    cfg: &Config,
    tail: &[u8],
    view: V,
) -> Verdict {
    let payload = match view.with(|bytes| routing::payload_from_view(bytes, cfg, tail)) {
        Ok(payload) => payload,
        Err(reason) => return Verdict::Abstain(reason),
    };
    let answer = match child.ask(&payload).await {
        Ok(answer) => answer,
        Err(reason) => return Verdict::Abstain(reason),
    };
    match routing::classify(&answer, cfg) {
        Ok(tier) => view.take(|bytes| routing::verdict(bytes, tier)),
        Err(reason) => Verdict::Abstain(reason),
    }
}

/// The hook instance: immutable settings and the child request's fixed tail, serialised once at open.
pub struct Complexity {
    config: Config,
    tail: Vec<u8>,
}

impl Hook for Complexity {
    async fn on_io(&self, h: &'static Host, point: u32, view: ChainBytes) -> Result<Reply, Fail> {
        let verdict = if point == hook::POINT_ROUTE {
            decide(&HostChild, &self.config, &self.tail, view).await
        } else {
            Verdict::Abstain("point_not_served")
        };
        if let Verdict::Abstain(reason) = &verdict {
            if h.log_enabled(level::DEBUG) {
                h.log(level::DEBUG, reason);
            }
        }
        Ok(routing::reply(&verdict)?)
    }
}

/// `open` is this plugin's migration (round 31): the settings shape has not changed since 1.x and the plugin
/// keeps no data, so there is nothing to convert, no marker to read and nothing for `settled` to write back.
/// A shape it does not know (a newer key) is refused, not ignored.
impl Open for Complexity {
    async fn open(_h: &'static Host, config: ChainBytes) -> Result<Self, Fail> {
        let config = config
            .with(Config::parse)
            .map_err(|e| Fail::refused_because(refused::R_CONFIG, e))?;
        let tail = routing::payload_tail(&config);
        Ok(Complexity { config, tail })
    }

    /// The classifier is a target core owns: this config names no endpoint to OPEN or FETCH.
    fn check(_h: &Host, config: &[u8], _ends: &mut Endpoints<'_>) -> Result<(), Fail> {
        Config::parse(config)
            .map(drop)
            .map_err(|e| Fail::refused_because(refused::R_CONFIG, e))
    }

    fn describe(d: &mut Describe<'_>) {
        // POINT_ROUTE only, as the mask bit `1 << point`; the strategy word a pool names to be served by this
        // hook (round 12, replacing the 1.5.5 door mark); the request text read-only (`needs_prompt: ro`).
        let mut points = [0u8; 8];
        points[..4].copy_from_slice(&(1u32 << hook::POINT_ROUTE).to_le_bytes());
        d.methods(hook::M_ON_IO)
            .facts(hook::FB_WANTS_PROMPT)
            .schema(SCHEMA)
            .item(hook::tag::D_POINTS, &points)
            .item_text(hook::tag::D_WORD, ALIAS);
    }
}

busbar_plugin_abi::plugin!(Hook, Complexity, former_names: "complexity");
