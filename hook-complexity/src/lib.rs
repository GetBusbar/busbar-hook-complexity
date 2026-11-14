// SPDX-License-Identifier: Apache-2.0
//! Bounded text classification through the host's invocation-bound child dispatch.
#![deny(unsafe_code)]
#![deny(missing_docs)]
mod config;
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
mod door;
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
mod routing;
/// The plugin's canonical name.
pub const NAME: &str = "busbar-hook-complexity";
/// Registry alias and policy word.
pub const ALIAS: &str = "complexity";
/// Linked and dropped-in builds share this entry.
pub use door::{door, MACRO_DOOR};
/// Linked registration entry.
pub mod linked {
    pub use crate::{door, MACRO_DOOR};
}
