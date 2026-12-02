// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The `complexity` hook as a droppable busbar plugin: the `cdylib` a signed tarball carries (`kind: hook`,
//! key `complexity`, strategy word `complexity`). It re-exports the logic crate's `PLUGIN` and, with the
//! `dropped-in` feature, exports it as this image's ONE symbol, `busbar_plugin`, with
//! `busbar_plugin_sdk::export!`, so the library carries exactly the plugin a busbar build links.
//!
//! This crate forbids `unsafe_code`: the export macro's `#[unsafe(no_mangle)]` expands inside the SDK crate,
//! not in this source. No `unsafe` exists here.
#![forbid(unsafe_code)]
#![doc(test(attr(forbid(unsafe_code))))]

pub use busbar_hook_complexity::PLUGIN;

/// The exported symbol, behind `dropped-in` (the cdylib image only).
#[cfg(feature = "dropped-in")]
mod exported {
    busbar_plugin_sdk::export!(busbar_hook_complexity::PLUGIN);
}
