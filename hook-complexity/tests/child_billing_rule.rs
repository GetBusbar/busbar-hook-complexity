// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The child is billed to the caller by core, never by this hook (RULES section 2: only core prices, holds and
//! settles; plugins ledge). The hook's one billing-relevant act is the CHILD step naming only the payload: core
//! picks the plane, route, member and credential from the grant and bills the parent's caller. So the
//! production source asks no other Need and carries no pricing, hold, settle, ledger or budget vocabulary.

use std::fs;
use std::path::Path;

const BILLING_WORDS: &[&str] = &[
    "ledger", "price", "pricing", "settle", "hold", "charge", "bill", "budget", "ratecard",
    "micros",
];

/// The production sources (comments left out, `*tests.rs` and the fixture skipped).
fn production_lines() -> Vec<(String, usize, String)> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut out = Vec::new();
    for entry in fs::read_dir(&src).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if !name.ends_with(".rs") || name.ends_with("tests.rs") {
            continue;
        }
        for (n, line) in fs::read_to_string(&path).unwrap().lines().enumerate() {
            if !line.trim_start().starts_with("//") {
                out.push((name.clone(), n + 1, line.to_lowercase()));
            }
        }
    }
    assert!(!out.is_empty(), "no production source read");
    out
}

#[test]
fn the_hook_prices_holds_and_settles_nothing() {
    for (file, n, line) in production_lines() {
        // Identifier-level match: a word counts when it is not part of a longer word.
        for word in BILLING_WORDS {
            let hit = line.match_indices(word).any(|(i, _)| {
                let before = line[..i].chars().next_back();
                let after = line[i + word.len()..].chars().next();
                !before.is_some_and(|c| c.is_alphanumeric())
                    && !after.is_some_and(|c| c.is_alphanumeric())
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
    let door =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/door.rs")).unwrap();
    let code: String = door
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(
        code.matches(".need(").count(),
        1,
        "exactly one Need is asked"
    );
    assert!(
        code.contains("self.0.need(ChildNeed(payload))"),
        "the CHILD step carries the payload alone"
    );
}
