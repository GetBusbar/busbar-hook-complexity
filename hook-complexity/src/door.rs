// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The hook's door: the `Hook` kind over the pure half in `routing` (IF §8.4). The classifier is asked
//! through `on_io` (an opinion that needs I/O), at most once per call; the view and the answer are records.

use crate::config::Config;
use crate::routing::{self, Answer};
use crate::ALIAS;
use busbar_plugin_sdk::fail::{refused, Fail};
use busbar_plugin_sdk::hook;
use busbar_plugin_sdk::host::{level, Host, HostExt};
use busbar_plugin_sdk::need::need::{ChildAnswer, NeedErr};
use busbar_plugin_sdk::need::ChainBytes;
use busbar_plugin_sdk::plugin::{Describe, Endpoints, Open};
use busbar_plugin_sdk::records::{Full, Reply};
use busbar_plugin_sdk::secure::SecureVec;
use busbar_plugin_sdk::Hook;
use std::future::Future;

/// The settings schema core validates the config against before `open`.
const SCHEMA: &str = include_str!("../settings.schema.json");

/// The classifier. One call asks the configured classifier target with the request `routing` built and returns
/// core's answer to that child request: the child route's status and body, or the Need error that ended it.
pub(crate) trait Child {
    fn ask<'a>(
        &'a self,
        payload: &'a [u8],
    ) -> impl Future<Output = Result<ChildAnswer, NeedErr>> + Send + 'a;
}

/// The production classifier: core's CHILD step (DESIGN-REFINE section 23, `need::op::CHILD`). The hook names
/// only the body; core picks the plane, route, member and credential from the binding's `child_dispatch` grant,
/// bills the caller and runs it at most once per parent unit. A host with no grant answers DENIED.
pub(crate) struct HostChild(pub(crate) &'static Host);

impl Child for HostChild {
    fn ask<'a>(
        &'a self,
        payload: &'a [u8],
    ) -> impl Future<Output = Result<ChildAnswer, NeedErr>> + Send + 'a {
        self.0.child(payload)
    }
}

/// The classifier's answer bytes, or the reason the hook abstains (the 1.5.5 mapping): only a 200 is an
/// answer; any other route status is `classifier_unavailable`; a refused, denied, over-limit, timed-out or
/// unavailable child is `child_refused_or_timed_out`.
fn answered(child: Result<ChildAnswer, NeedErr>) -> Result<SecureVec, &'static str> {
    match child {
        Ok(ChildAnswer { status: 200, body }) => Ok(body),
        Ok(_) => Err("classifier_unavailable"),
        Err(_) => Err("child_refused_or_timed_out"),
    }
}

/// The view's bytes, readable only inside the call that owns them.
pub(crate) trait ViewBytes {
    fn with<R>(&self, f: impl FnOnce(&[u8]) -> R) -> R;
}

impl ViewBytes for ChainBytes {
    fn with<R>(&self, f: impl FnOnce(&[u8]) -> R) -> R {
        ChainBytes::with(self, f)
    }
}

/// An abstain made before any request: one block of the VERDICT record's 16 bytes.
fn no_opinion(reason: &'static str) -> Result<Answer, Full> {
    routing::abstain(Reply::with_capacity(16), reason)
}

/// One routing decision. The hook builds the request, checks that some configured tier could rank a candidate,
/// then asks the classifier once and orders the candidates for its chosen tier. A refusal abstains with its
/// reason. The request and the answer share one block, wiped between the two.
pub(crate) async fn decide<C: Child, V: ViewBytes>(
    child: &C,
    cfg: &Config,
    tail: &[u8],
    view: V,
) -> Result<Answer, Full> {
    let request = match view.with(|bytes| routing::request(bytes, cfg, tail)) {
        Ok(request) => request,
        Err(reason) => return no_opinion(reason),
    };
    if let Err(reason) = view.with(|bytes| routing::check_candidates(bytes, cfg)) {
        return routing::abstain(request.finish(), reason);
    }
    let answer = answered(child.ask(request.as_bytes()).await);
    let reply = request.finish();
    match answer.and_then(|answer| routing::classify(&answer, cfg)) {
        Ok(tier) => view.with(|bytes| routing::prefer(reply, bytes, tier)),
        Err(reason) => routing::abstain(reply, reason),
    }
}

/// The hook instance: immutable settings and the child request's fixed tail, serialised once at open.
pub struct Complexity {
    config: Config,
    tail: Vec<u8>,
}

impl Complexity {
    /// The instance these settings bytes make, or the R_CONFIG refusal that says what is wrong with them:
    /// the one parse `check` and `open` share.
    fn load(settings: &[u8]) -> Result<Self, Fail> {
        match Config::parse(settings) {
            Ok((config, tail)) => Ok(Complexity { config, tail }),
            Err(e) => Err(Fail::refused_because(refused::R_CONFIG, e)),
        }
    }
}

impl Hook for Complexity {
    async fn on_io(&self, h: &'static Host, point: u32, view: ChainBytes) -> Result<Reply, Fail> {
        let answer = match point {
            hook::POINT_ROUTE => decide(&HostChild(h), &self.config, &self.tail, view).await,
            _ => no_opinion("point_not_served"),
        }?;
        if let Some(reason) = answer.abstained {
            if h.log_enabled(level::DEBUG) {
                h.log(level::DEBUG, reason);
            }
        }
        Ok(answer.records)
    }
}

/// `open` is this plugin's migration (round 31): the settings shape has not changed since 1.x and the plugin
/// keeps no data, so there is nothing to convert, no marker to read and nothing for `settled` to write back.
/// A shape it does not know (a newer key) is refused, not ignored.
impl Open for Complexity {
    async fn open(_h: &'static Host, config: ChainBytes) -> Result<Self, Fail> {
        config.with(Self::load)
    }

    /// The classifier is a target core owns: this config names no endpoint to OPEN or FETCH.
    fn check(_h: &Host, config: &[u8], _ends: &mut Endpoints<'_>) -> Result<(), Fail> {
        Self::load(config).map(drop)
    }

    fn describe(d: &mut Describe<'_>) {
        // POINT_ROUTE only, as the mask bit `1 << point`; the strategy word a hook binding names to be served by this
        // hook (round 12, replacing the 1.5.5 door mark); the request text read-only (`needs_prompt: ro`).
        let mut points = [0u8; 8];
        points[..4].copy_from_slice(&(1u32 << hook::POINT_ROUTE).to_le_bytes());
        d.methods(hook::M_ON_IO)
            .facts(hook::FB_WANTS_CONTENT)
            .schema(SCHEMA)
            .item(hook::tag::D_POINTS, &points)
            .item_text(hook::tag::D_WORD, ALIAS);
    }
}

busbar_plugin_sdk::plugin!(Hook, Complexity, former_names: "complexity");
