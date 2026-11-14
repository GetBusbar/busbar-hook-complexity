// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The `complexity` hook as a droppable busbar plugin: the `cdylib` a signed tarball carries
//! (`kind: hook`, key `complexity`, hook word `complexity`). It
//! re-exports the logic crate and, built with the `dropped-in` feature, exports that crate's door
//! (`busbar_hook_complexity::door`, the one a busbar build links) as this image's ONE symbol,
//! `busbar_plugin_door`, with `busbar_contract::export_door!`, so the library carries exactly the
//! door a busbar build links.
//!
//! This crate is `deny`, not `forbid`: the export macro's `#[unsafe(no_mangle)]` is the one
//! reviewed exemption (a `forbid` cannot be lifted for it). No other `unsafe` exists here.

#![deny(unsafe_code)]

pub use busbar_hook_complexity::{door, MACRO_DOOR};

/// The exported door, behind `dropped-in` (the cdylib build only): the macro's
/// `#[unsafe(no_mangle)]` symbol is the one export.
#[cfg(feature = "dropped-in")]
// busbar:request-path
#[cfg_attr(
    not(test),
    deny(
        clippy::disallowed_macros,
        clippy::disallowed_methods,
        clippy::disallowed_types,
        clippy::redundant_clone,
        clippy::format_push_string,
        clippy::needless_collect,
        clippy::or_fun_call,
        clippy::needless_pass_by_value,
        clippy::allow_attributes,
        clippy::allow_attributes_without_reason
    )
)]
mod exported {
    busbar_contract::export_door!(busbar_hook_complexity::door);
}
