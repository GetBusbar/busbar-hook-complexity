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
    "budget",
];

fn walk_rs(dir: &Path, root: &Path, out: &mut Vec<(String, usize, String)>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            // `src/tests/` holds `#[cfg(test)]` fixtures, not production source.
            if path.file_name().is_some_and(|name| name == "tests") {
                continue;
            }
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
/// (recursively; comment lines, `*tests.rs` and the `src/tests/` fixtures skipped).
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

/// The lowercased identifier segments of a line: runs of alphanumerics, cut at every other character
/// (`_` included) and at each lowercase-to-uppercase boundary, so `price_micros`, `SettleChild` and
/// `HOLD_ID` all yield their billing word.
fn segments(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut after_lower = false;
    for c in line.chars() {
        if !c.is_alphanumeric() {
            if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
            after_lower = false;
            continue;
        }
        if after_lower && c.is_uppercase() {
            out.push(std::mem::take(&mut current));
        }
        current.extend(c.to_lowercase());
        after_lower = c.is_lowercase();
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// The first billing word a line names as a whole identifier segment, if any.
fn billing_word(line: &str) -> Option<&'static str> {
    segments(line).iter().find_map(|segment| {
        BILLING_WORDS
            .iter()
            .copied()
            .find(|word| *word == segment.as_str())
    })
}

#[test]
fn the_billing_scan_sees_billing_words_inside_identifiers() {
    for line in [
        "let price_micros = 0;",
        "fn settle_child() {}",
        "struct SettleChild;",
        "let hold_id = 1;",
        "bill_to(caller)",
        "const PRICE_MICROS: u64 = 0;",
        "budget_remaining_micros: 0,",
        "rec.chargeAmount",
        "let ledger = Ledger::new();",
    ] {
        assert!(billing_word(line).is_some(), "not flagged: {line}");
    }
    for line in [
        "let threshold = 1;",
        "fn billion() {}",
        "struct Holder;",
        "let unholdable = true;",
        "max_input_bytes",
    ] {
        assert_eq!(billing_word(line), None, "flagged: {line}");
    }
}

#[test]
fn the_billing_scan_skips_test_fixtures_but_reads_production() {
    let lines = production_lines();
    assert!(
        lines.iter().all(|(file, _, _)| !Path::new(file)
            .components()
            .any(|part| part.as_os_str() == "tests")),
        "a src/tests/ fixture was scanned as production"
    );
    for file in [
        "hook-complexity/src/routing.rs",
        "hook-complexity/src/door.rs",
        "hook-complexity-plugin/src/lib.rs",
    ] {
        assert!(
            lines
                .iter()
                .any(|(f, _, _)| Path::new(f) == Path::new(file)),
            "{file} was not scanned"
        );
    }
}

#[test]
fn the_hook_prices_holds_and_settles_nothing() {
    for (file, n, line) in production_lines() {
        if let Some(word) = billing_word(&line) {
            panic!("{file}:{n} names billing ({word}); only core bills: {line}");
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
