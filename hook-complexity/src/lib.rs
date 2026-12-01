// SPDX-License-Identifier: Apache-2.0
//! Bounded text classification: a classifier ranks the request into a configured tier and the hook prefers
//! that tier's candidates (MIN-3 `hook` kind).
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
/// Registry alias and strategy word; also the plugin's one `former_names` entry.
pub const ALIAS: &str = "complexity";
/// The plugin header: a linked build registers it, the cdylib crate exports it.
pub use door::PLUGIN;

#[cfg(test)]
use door::{decide, Child};
#[cfg(test)]
mod config_tests;
#[cfg(test)]
mod decide_tests;
#[cfg(test)]
#[path = "tests/fixture.rs"]
mod fixture;
#[cfg(test)]
mod routing_tests;
