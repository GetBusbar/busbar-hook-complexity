// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The child is billed to the caller by core, never by this hook (RULES section 2: only core prices, holds and
//! settles; plugins ledge). The hook's one billing-relevant act is the CHILD step naming only the payload: core
//! picks the plane, route, member and credential from the grant and bills the parent's caller. So the
//! production source asks no other Need and carries no pricing, hold, settle, ledger or budget vocabulary.

use std::fs;
use std::path::Path;

const BILLING_WORDS: &[&str] = &[
    "ledger", "price", "pricing", "settle", "hold", "charge", "bill", "ratecard", "micros",
];

fn walk_rs(dir: &Path, root: &Path, out: &mut Vec<(String, usize, String)>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            walk_rs(&path, root, out);
            continue;
        }
        let name = path.file_name().unwrap().to_string_lossy();
        if !name.ends_with(".rs") || name.ends_with("tests.rs") {
            continue;
        }
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .display()
            .to_string();
        for (n, line) in fs::read_to_string(&path).unwrap().lines().enumerate() {
            if !line.trim_start().starts_with("//") {
                out.push((rel.clone(), n + 1, line.to_owned()));
            }
        }
    }
}

/// Every production source line across both `hook-complexity/src` and `hook-complexity-plugin/src`
/// (recursively; comments, `*tests.rs`, and fixtures skipped).
fn production_lines() -> Vec<(String, usize, String)> {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = crate_dir.parent().unwrap();
    let mut out = Vec::new();
    for src in [
        crate_dir.join("src"),
        workspace_root.join("hook-complexity-plugin/src"),
    ] {
        walk_rs(&src, workspace_root, &mut out);
    }
    assert!(!out.is_empty(), "no production source read");
    out
}

#[test]
fn the_hook_prices_holds_and_settles_nothing() {
    for (file, n, raw) in production_lines() {
        let line = raw.to_lowercase();
        // Identifier-level match: a word counts when it is not part of a longer word.
        for word in BILLING_WORDS {
            let hit = line.match_indices(word).any(|(i, _)| {
                let before = line[..i].chars().next_back();
                let after = line[i + word.len()..].chars().next();
                !before.is_some_and(|c| c.is_alphanumeric() || c == '_')
                    && !after.is_some_and(|c| c.is_alphanumeric() || c == '_')
            });
            assert!(
                !hit,
                "{file}:{n} names billing ({word}); only core bills: {line}"
            );
        }
    }
}

#[test]
fn the_only_need_the_hook_asks_is_the_child_step_naming_just_the_payload() {
    let lines = production_lines();
    let need_sites: Vec<_> = lines
        .iter()
        .filter(|(_, _, line)| line.contains(".need("))
        .collect();
    let total: usize = need_sites
        .iter()
        .map(|(_, _, line)| line.matches(".need(").count())
        .sum();
    assert_eq!(
        total, 1,
        "exactly one Need is asked across all production files: {need_sites:?}"
    );
    assert!(
        need_sites[0].2.contains("self.0.need(ChildNeed(payload))"),
        "the CHILD step carries the payload alone: {:?}",
        need_sites[0]
    );
}
