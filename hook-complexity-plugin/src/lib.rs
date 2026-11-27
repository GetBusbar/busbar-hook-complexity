// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Droppable `cdylib` packaging for the `complexity` hook plugin.
//! Re-exports [`PLUGIN`] and, under the `dropped-in` feature, exports the `busbar_plugin` symbol.
#![forbid(unsafe_code)]
#![doc(test(attr(forbid(unsafe_code))))]

pub use busbar_hook_complexity::PLUGIN;

#[cfg(feature = "dropped-in")]
mod exported {
    busbar_plugin_sdk::export!(busbar_hook_complexity::PLUGIN);
}
