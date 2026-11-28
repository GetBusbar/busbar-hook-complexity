// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The `complexity` hook as a droppable busbar plugin: the `cdylib` a signed tarball carries (`kind: hook`,
//! key `complexity`, strategy word `complexity`). It re-exports the logic crate's `PLUGIN` and, with the
//! `dropped-in` feature, exports it as this image's ONE symbol, `busbar_plugin`, with
//! `busbar_plugin_sdk::export!`, so the library carries exactly the plugin a busbar build links.
//!
//! This crate is `deny`, not `forbid`: the export macro's `#[unsafe(no_mangle)]` is the one reviewed exemption
//! (a `forbid` cannot be lifted for it). No other `unsafe` exists here.

#![deny(unsafe_code)]

pub use busbar_hook_complexity::PLUGIN;

/// The exported symbol, behind `dropped-in` (the cdylib image only).
#[cfg(feature = "dropped-in")]
mod exported {
    busbar_plugin_sdk::export!(busbar_hook_complexity::PLUGIN);
}
