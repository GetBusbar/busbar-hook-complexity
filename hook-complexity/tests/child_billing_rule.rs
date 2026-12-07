// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Enforces that this hook never references billing concepts and only dispatches the CHILD need.

use std::fs;
use std::path::Path;

const BILLING_WORDS: &[&str] = &[
    "ledger",
    "ledgers",
    "price",
    "prices",
    "priced",
    "pricing",
    "settle",
    "settles",
    "settled",
    "settling",
    "settlement",
    "settlements",
    "hold",
    "holds",
    "charge",
    "charges",
    "charged",
    "charging",
    "bill",
    "bills",
    "billed",
    "billing",
    "billable",
    "ratecard",
    "ratecards",
    "micros",
    "budget",
    "budgets",
    "budgeted",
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

fn billing_word(line: &str) -> Option<&'static str> {
    let segments = segments(line);
    // `RateCard` and `rate_card` split into two segments, so no single word matches them.
    if segments
        .windows(2)
        .any(|pair| pair[0] == "rate" && matches!(pair[1].as_str(), "card" | "cards"))
    {
        return Some("ratecard");
    }
    segments.iter().find_map(|segment| {
        BILLING_WORDS
            .iter()
            .copied()
            .find(|word| *word == segment.as_str())
    })
}

/// The calls that ask the host for something: `Ctx::need`, the connection helpers over it and the host's
/// own child call. `write`, `read` and `close` are left out because their names are common; they need an
/// open connection, which only `need` and `conn_open` can produce.
const ASKS: &[&str] = &["need", "conn_open", "starttls", "read_into", "child"];

const CHILD_NEED: &str = "ChildNeed(";

/// How many calls on `line` ask the host for something, as a method or a path, turbofish included.
fn asks(line: &str) -> usize {
    ASKS.iter()
        .map(|name| {
            line.match_indices(name)
                .filter(|(at, _)| {
                    let (before, rest) = line.split_at(*at);
                    let after = &rest[name.len()..];
                    (before.ends_with('.') || before.ends_with("::"))
                        && (after.starts_with('(') || after.starts_with("::<"))
                })
                .count()
        })
        .sum()
}

#[test]
fn the_need_scan_sees_every_way_to_ask_the_host() {
    for line in [
        "self.0.need(ChildNeed(payload))",
        "cx.need::<ChildNeed>(ChildNeed(payload))",
        "Ctx::need(&cx, request)",
        ".need(request)",
        "cx.conn_open(dest, tls, egress)",
        "cx.starttls(&conn, tls)",
        "cx.read_into(&conn, max, &mut buf)",
        "cx.services().child(payload)",
    ] {
        assert_eq!(asks(line), 1, "not counted once: {line}");
    }
    assert_eq!(asks("(cx.need(a), cx.need::<B>(b))"), 2);
    for line in [
        "use busbar_plugin_sdk::need::need_status;",
        "refused, Child as ChildNeed, ChildAnswer, Ctx,",
        "child.ask(request.as_slice())",
        "fn need(&self) {}",
        "self.needed(1)",
        "self.read(f)",
    ] {
        assert_eq!(asks(line), 0, "counted: {line}");
    }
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
        "let billing_id = 1;",
        "struct BillingClient;",
        "let prices = [];",
        "let charges = 0;",
        "fn charged() {}",
        "let holds = 0;",
        "let settled = true;",
        "fn settlement() {}",
        "struct RateCard;",
        "let rate_card = 0;",
        "const RATE_CARDS: u8 = 0;",
    ] {
        assert!(billing_word(line).is_some(), "not flagged: {line}");
    }
    for line in [
        "let threshold = 1;",
        "fn billion() {}",
        "struct Holder;",
        "let unholdable = true;",
        "max_input_bytes",
        "rate_headroom_ppm: 0,",
        "let card = rate;",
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
        .filter(|(_, _, line)| asks(line) > 0 || line.contains(CHILD_NEED))
        .collect();
    let total: usize = need_sites.iter().map(|(_, _, line)| asks(line)).sum();
    assert_eq!(
        total, 1,
        "exactly one Need is asked across all production files: {need_sites:?}"
    );
    let built: usize = need_sites
        .iter()
        .map(|(_, _, line)| line.matches(CHILD_NEED).count())
        .sum();
    assert_eq!(
        built, 1,
        "the CHILD request is built only where it is asked: {need_sites:?}"
    );
    assert!(
        need_sites[0].2.contains("self.0.need(ChildNeed(payload))"),
        "the CHILD step carries the payload alone: {:?}",
        need_sites[0]
    );
}
