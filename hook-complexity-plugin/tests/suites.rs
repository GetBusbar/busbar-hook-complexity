// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The SDK conformance suites over this plugin (IF §14): the hook suite (generic cases and the hook contract
//! cases) and the migrate suite (`open` is the plugin's own migration, WBS rule 12). In CI they also run
//! against the release cdylib `BUSBAR_PLUGIN_CDYLIB` names. No unsafe, no host internals: the plugin is driven
//! through `busbar_plugin_test` only.

use busbar_hook_complexity::PLUGIN;
use busbar_plugin_test::suites::{self, MigrateExpect};
use busbar_plugin_test::FakeNeeds;

const CONFIG: &[u8] = br#"{"classifier_model":"classifier","tiers":[{"label":"easy","description":"simple","candidates":["small"]},{"label":"hard","description":"complex","candidates":["large"]}]}"#;

#[test]
fn the_hook_suite_holds() {
    suites::hook(&PLUGIN, CONFIG, FakeNeeds::new());
}

/// The settings shape has not changed since 1.x, so the one shape is the canonical one: `open` returns no
/// CONFIG and no core fragment, and refuses what it does not know.
#[test]
fn open_is_its_own_migration() {
    suites::migrate(
        &PLUGIN,
        CONFIG,
        FakeNeeds::new(),
        MigrateExpect::Settled {
            config: None,
            core_cfg: &[],
        },
    );
}

#[test]
fn a_settings_shape_it_does_not_know_is_refused() {
    let newer = br#"{"classifier_model":"classifier","a_newer_setting":true,"tiers":[{"label":"easy","description":"simple","candidates":["small"]},{"label":"hard","description":"complex","candidates":["large"]}]}"#;
    suites::migrate(
        &PLUGIN,
        newer,
        FakeNeeds::new(),
        MigrateExpect::Refused(busbar_plugin_abi::fail::refused::R_CONFIG),
    );
}
