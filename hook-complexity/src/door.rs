// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The hook's door: the `Hook` kind over the pure half in `routing` (IF §8.4). The classifier is asked
//! through `on_io` (an opinion that needs I/O), at most once per call; the view is read in place and the
//! answer is the opinion.

use crate::config::Config;
use crate::routing::{self, Abstained, Opine};
use crate::ALIAS;
use busbar_plugin_sdk::host::{level, HostExt};
use busbar_plugin_sdk::secure::SecureVec;
use busbar_plugin_sdk::typed::hook::{Hook, HookDescribe, Lent, OpinionIo, Point, View};
use busbar_plugin_sdk::typed::{
    refused, Child as ChildNeed, ChildAnswer, Ctx, Describe, Fail, Full, NeedErr, Plugin,
};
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

/// The production classifier: core's CHILD step (DESIGN-REFINE section 23). The hook names only the body; core
/// picks the plane, route, member and credential from the binding's `child_dispatch` grant, bills the caller
/// and runs it at most once per parent unit. A host with no grant answers DENIED.
pub(crate) struct HostChild(pub(crate) Ctx<'static>);

impl Child for HostChild {
    fn ask<'a>(
        &'a self,
        payload: &'a [u8],
    ) -> impl Future<Output = Result<ChildAnswer, NeedErr>> + Send + 'a {
        self.0.need(ChildNeed(payload))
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

/// The view, readable only inside the call that owns it (core's lent bytes in production).
pub(crate) trait ViewBytes {
    fn with<R>(&self, f: impl FnOnce(View<'_>) -> R) -> R;
}

impl ViewBytes for Lent {
    fn with<R>(&self, f: impl FnOnce(View<'_>) -> R) -> R {
        self.read(f)
    }
}

/// One routing decision. The hook builds the request, checks that some configured tier could rank a candidate,
/// then asks the classifier once and orders the candidates for its chosen tier. A refusal abstains with its
/// reason. The request is wiped before the opinion is written.
pub(crate) async fn decide<C: Child, O: Opine>(
    child: &C,
    cfg: &Config,
    tail: &[u8],
    view: impl ViewBytes,
    out: &mut O,
) -> Result<Abstained, Full> {
    let request = match view.with(|view| routing::request(view, cfg, tail)) {
        Ok(request) => request,
        Err(reason) => return routing::abstain(out, reason),
    };
    if let Err(reason) = view.with(|view| routing::check_candidates(view, cfg)) {
        return routing::abstain(out, reason);
    }
    let answer = answered(child.ask(request.as_slice()).await);
    drop(request);
    match answer.and_then(|answer| routing::classify(&answer, cfg)) {
        Ok(tier) => view.with(|view| routing::prefer(out, view, tier)),
        Err(reason) => routing::abstain(out, reason),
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

/// `open` is this plugin's migration (round 31): the settings shape has not changed since 1.x and the plugin
/// keeps no data, so there is nothing to convert, no marker to read and nothing for `settled` to write back.
/// A shape it does not know (a newer key) is refused, not ignored. The classifier is a target core owns: this
/// config names no endpoint, so `check` is the default (open them).
impl Plugin for Complexity {
    const SCHEMA: &'static str = SCHEMA;

    fn open(_cx: Ctx<'static>, settings: &[u8]) -> Result<Self, Fail> {
        Self::load(settings)
    }

    fn describe(d: &mut Describe<'_>) {
        // POINT_ROUTE only; the strategy word a hook binding names to be served by this hook (round 12,
        // replacing the 1.5.5 door mark). The request text is read-only (`needs_prompt: ro`).
        d.points(&[Point::ROUTE]);
        d.word(ALIAS);
    }
}

impl Hook for Complexity {
    const IO: bool = true;
    const WANTS_CONTENT: bool = true;

    async fn on_io(
        &self,
        cx: Ctx<'static>,
        point: Point,
        view: Lent,
        out: &mut OpinionIo,
    ) -> Result<(), Fail> {
        let abstained = match point {
            Point::ROUTE => decide(&HostChild(cx), &self.config, &self.tail, view, out).await?,
            _ => routing::abstain(out, "point_not_served")?,
        };
        if let Some(reason) = abstained {
            let host = cx.services();
            if host.log_enabled(level::DEBUG) {
                host.log(level::DEBUG, reason);
            }
        }
        Ok(())
    }
}

busbar_plugin_sdk::typed_plugin!(Hook, Complexity, former_names: "complexity");
