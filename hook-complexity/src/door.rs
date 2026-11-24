// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! `Hook` and `Plugin` trait wiring over the pure routing logic in `routing`.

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

const SCHEMA: &str = include_str!("../settings.schema.json");

/// Dispatches a serialized classification request to the configured child route.
pub(crate) trait Child {
    fn ask<'a>(
        &'a self,
        payload: &'a [u8],
    ) -> impl Future<Output = Result<ChildAnswer, NeedErr>> + Send + 'a;
}

/// Production child dispatcher backed by the host's `child_dispatch` grant.
pub(crate) struct HostChild(pub(crate) Ctx<'static>);

impl Child for HostChild {
    fn ask<'a>(
        &'a self,
        payload: &'a [u8],
    ) -> impl Future<Output = Result<ChildAnswer, NeedErr>> + Send + 'a {
        self.0.need(ChildNeed(payload))
    }
}

fn answered(child: Result<ChildAnswer, NeedErr>) -> Result<SecureVec, &'static str> {
    match child {
        Ok(ChildAnswer { status: 200, body }) => Ok(body),
        Ok(_) => Err("classifier_unavailable"),
        Err(_) => Err("child_refused_or_timed_out"),
    }
}

pub(crate) trait ViewBytes {
    fn with<R>(&self, f: impl FnOnce(View<'_>) -> R) -> R;
}

impl ViewBytes for Lent {
    fn with<R>(&self, f: impl FnOnce(View<'_>) -> R) -> R {
        self.read(f)
    }
}

#[cfg(test)]
std::thread_local! {
    static REQUEST_LIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
struct LiveRequest(SecureVec);

#[cfg(test)]
impl LiveRequest {
    fn new(inner: SecureVec) -> Self {
        REQUEST_LIVE.with(|live| live.set(true));
        Self(inner)
    }

    fn as_slice(&self) -> &[u8] {
        self.0.as_slice()
    }
}

#[cfg(test)]
impl Drop for LiveRequest {
    fn drop(&mut self) {
        REQUEST_LIVE.with(|live| live.set(false));
    }
}

#[cfg(test)]
pub(crate) fn request_is_live() -> bool {
    REQUEST_LIVE.with(std::cell::Cell::get)
}

/// Prepares the request, queries the classifier once, drops the request buffer, and writes the opinion.
pub(crate) async fn decide<C: Child, O: Opine>(
    child: &C,
    cfg: &Config,
    tail: &[u8],
    view: impl ViewBytes,
    out: &mut O,
) -> Result<Abstained, Full> {
    let request = match view.with(|view| routing::prepare(view, cfg, tail)) {
        Ok(request) => request,
        Err(reason) => return routing::abstain(out, reason),
    };
    #[cfg(test)]
    let request = LiveRequest::new(request);
    let answer = answered(child.ask(request.as_slice()).await);
    drop(request);
    match answer.and_then(|answer| routing::classify(&answer, cfg)) {
        Ok(tier) => view.with(|view| routing::prefer(out, view, tier)),
        Err(reason) => routing::abstain(out, reason),
    }
}

/// Complexity hook instance.
pub struct Complexity {
    config: Config,
    tail: Vec<u8>,
}

impl Complexity {
    fn load(settings: &[u8]) -> Result<Self, Fail> {
        match Config::parse(settings) {
            Ok((config, tail)) => Ok(Complexity { config, tail }),
            Err(e) => Err(Fail::refused_because(refused::R_CONFIG, e)),
        }
    }
}

impl Plugin for Complexity {
    const SCHEMA: &'static str = SCHEMA;

    fn open(_cx: Ctx<'static>, settings: &[u8]) -> Result<Self, Fail> {
        Self::load(settings)
    }

    fn describe(d: &mut Describe<'_>) {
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
