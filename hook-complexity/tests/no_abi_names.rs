// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Enforces that production source files do not reference raw `busbar_plugin_sdk` wire paths.

const ROOT: &str = "busbar_plugin_sdk";

const MODULES: &[&str] = &[
    "__wire", "records", "ffi", "types", "call", "wire", "bridge", "kinds",
];

const PAIRS: &[(&str, &str)] = &[
    ("need", "need"),
    ("need", "ChainBytes"),
    ("host", "Host"),
    ("host", "HostFns"),
    ("secret", "tag"),
    ("auth", "tag"),
    ("hook", "tag"),
    ("export", "tag"),
    ("store", "tag"),
    ("plane", "tag"),
    ("transport", "tag"),
];

const ITEMS: &[&str] = &["Call", "RawOut", "Status", "HostFns"];

#[derive(PartialEq)]
enum Tok {
    Word(String),
    Path,
    Open,
    Close,
    Comma,
    Semi,
}

fn scan(src: &str) -> Vec<(usize, String)> {
    let toks = tokens(src);
    let mut found = Vec::new();
    let mut in_use = false;
    for (i, (line, tok)) in toks.iter().enumerate() {
        match tok {
            Tok::Semi => in_use = false,
            Tok::Word(word) if word == "use" => in_use = true,
            Tok::Word(word) if word == ROOT => {
                if toks.get(i + 1).is_some_and(|t| t.1 == Tok::Path) {
                    let mut prefix = vec![ROOT.to_owned()];
                    walk_tree(&toks, i + 2, in_use, &mut prefix, &mut found);
                } else {
                    // Without `::` the crate itself is imported or aliased, hiding later paths.
                    found.push((*line, ROOT.to_owned()));
                }
            }
            _ => {}
        }
    }
    found
}

fn walk_tree(
    toks: &[(usize, Tok)],
    at: usize,
    in_use: bool,
    prefix: &mut Vec<String>,
    found: &mut Vec<(usize, String)>,
) -> usize {
    match toks.get(at) {
        Some((line, Tok::Word(seg))) => {
            prefix.push(seg.clone());
            let nested = toks.get(at + 1).is_some_and(|t| t.1 == Tok::Path);
            if banned(&prefix[1..]) || (in_use && !nested && binds_parent(&prefix[1..])) {
                found.push((*line, prefix.join("::")));
            }
            let end = if nested {
                walk_tree(toks, at + 2, in_use, prefix, found)
            } else if toks
                .get(at + 1)
                .is_some_and(|t| t.1 == Tok::Word("as".into()))
            {
                // Step over `as <alias>`: the alias is not a path segment.
                at + 3
            } else {
                at + 1
            };
            prefix.pop();
            end
        }
        Some((_, Tok::Open)) => {
            let mut i = at + 1;
            while let Some((_, t)) = toks.get(i) {
                match t {
                    Tok::Close => return i + 1,
                    Tok::Comma => i += 1,
                    _ => {
                        let next = walk_tree(toks, i, in_use, prefix, found);
                        i = next.max(i + 1);
                    }
                }
            }
            i
        }
        _ => at,
    }
}

fn banned(path: &[String]) -> bool {
    match path {
        [first] => MODULES.contains(&first.as_str()) || ITEMS.contains(&first.as_str()),
        [first, second] => PAIRS.contains(&(first.as_str(), second.as_str())),
        _ => false,
    }
}

fn is_parent(module: &str) -> bool {
    PAIRS.iter().any(|(parent, _)| *parent == module)
}

/// Whether an import ending at `path` binds the crate root or a module that holds a banned pair,
/// which would let later code reach the wire without naming `ROOT`.
fn binds_parent(path: &[String]) -> bool {
    match path {
        [leaf] => matches!(leaf.as_str(), "self" | "*") || is_parent(leaf),
        [module, leaf] => is_parent(module) && matches!(leaf.as_str(), "self" | "*"),
        _ => false,
    }
}

fn tokens(src: &str) -> Vec<(usize, Tok)> {
    let mut out = Vec::new();
    let (mut line, mut chars) = (1, src.chars().peekable());
    while let Some(c) = chars.next() {
        let mut look = chars.clone();
        match (c, look.next(), look.next()) {
            ('\n', _, _) => line += 1,
            ('/', Some('/'), _) => skip_to(&mut chars, &mut line, "\n"),
            ('/', Some('*'), _) => {
                chars.next();
                skip_block_comment(&mut chars, &mut line);
            }
            ('"', _, _) => skip_string(&mut chars, &mut line, 0, false),
            ('\'', Some('\\'), _) => skip_to(&mut chars, &mut line, "'"),
            ('\'', Some(_), Some('\'')) => {
                chars.nth(1);
            }
            (':', Some(':'), _) => {
                chars.next();
                out.push((line, Tok::Path));
            }
            ('{', _, _) => out.push((line, Tok::Open)),
            ('}', _, _) => out.push((line, Tok::Close)),
            (',', _, _) => out.push((line, Tok::Comma)),
            (';', _, _) => out.push((line, Tok::Semi)),
            ('*', _, _) => out.push((line, Tok::Word("*".into()))),
            (c, _, _) if c.is_alphabetic() || c == '_' => {
                let mut word = String::from(c);
                while let Some(c) = chars.next_if(|c| c.is_alphanumeric() || *c == '_') {
                    word.push(c);
                }
                if matches!(word.as_str(), "r" | "br") && matches!(chars.peek(), Some('#' | '"')) {
                    let mut look = chars.clone();
                    let mut hashes = 0;
                    while look.next_if_eq(&'#').is_some() {
                        hashes += 1;
                    }
                    if look.next() == Some('"') {
                        chars = look;
                        skip_string(&mut chars, &mut line, hashes, true);
                        continue;
                    }
                }
                out.push((line, Tok::Word(word)));
            }
            _ => {}
        }
    }
    out
}

type Chars<'a> = std::iter::Peekable<std::str::Chars<'a>>;

fn skip_block_comment(chars: &mut Chars<'_>, line: &mut usize) {
    let mut depth = 1usize;
    while let Some(c) = chars.next() {
        match c {
            '\n' => *line += 1,
            '/' if chars.next_if_eq(&'*').is_some() => depth += 1,
            '*' if chars.next_if_eq(&'/').is_some() => {
                depth -= 1;
                if depth == 0 {
                    return;
                }
            }
            _ => {}
        }
    }
}

fn skip_to(chars: &mut Chars<'_>, line: &mut usize, end: &str) {
    let mut tail = String::new();
    for c in chars.by_ref() {
        if c == '\n' {
            *line += 1;
        }
        tail.push(c);
        if tail.ends_with(end) {
            return;
        }
    }
}

fn skip_string(chars: &mut Chars<'_>, line: &mut usize, hashes: usize, raw: bool) {
    while let Some(c) = chars.next() {
        match c {
            '\\' if !raw => {
                if chars.next() == Some('\n') {
                    *line += 1;
                }
            }
            '\n' => *line += 1,
            '"' if (0..hashes).all(|_| chars.next_if_eq(&'#').is_some()) => return,
            _ => {}
        }
    }
}

fn scan_dir(dir: &std::path::Path, found: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).expect("src is readable") {
        let path = entry.expect("an entry").path();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_owned();
        if path.is_dir() {
            if name != "tests" {
                scan_dir(&path, found);
            }
        } else if name.ends_with(".rs") && !name.ends_with("tests.rs") {
            for (line, sdk_path) in scan(&std::fs::read_to_string(&path).expect("a source file")) {
                found.push(format!("{}:{line}: names `{sdk_path}`", path.display()));
            }
        }
    }
}

#[test]
fn the_source_names_no_sdk_wire_path() {
    let mut found = Vec::new();
    for krate in [
        env!("CARGO_MANIFEST_DIR"),
        concat!(env!("CARGO_MANIFEST_DIR"), "-plugin"),
    ] {
        scan_dir(&std::path::Path::new(krate).join("src"), &mut found);
    }
    assert!(
        found.is_empty(),
        "the typed interface hides the wire:\n{}",
        found.join("\n")
    );
}

#[test]
fn scan_detects_plain_and_grouped_paths_including_after_raw_backslash_and_ignores_comments_and_strings(
) {
    let ignored = concat!(
        "// busbar_plugin_sdk::records::Reply\n",
        "/* busbar_plugin_sdk::hook::tag\n",
        "   /* nested /* deeper */ busbar_plugin_sdk::records::Reply */\n",
        "   busbar_plugin_sdk::Call */\n",
        "const S: &str = \"busbar_plugin_sdk::records::Reply\";\n",
        "const ESC: &str = \"a \\\" busbar_plugin_sdk::wire::x \\\" b\";\n",
        "const RAW: &str = r#\"busbar_plugin_sdk::secret::tag\"#;\n",
        "use busbar_plugin_sdk::typed::hook::View;\n",
    );
    assert_eq!(scan(ignored), Vec::<(usize, String)>::new());

    let detected = concat!(
        "const SLASH: &[u8] = br\"\\\";\n",
        "use busbar_plugin_sdk::records::Reply;\n",
        "let r#type = 1;\n",
        "use busbar_plugin_sdk::ffi::Version;\n",
        "const RAW_SLASH: &str = r\"\\\";\n",
        "use busbar_plugin_sdk::{Call, hook::{tag, View}, secret::tag};\n",
        "/* outer /* inner */ busbar_plugin_sdk::records::Reply */\n",
        "use busbar_plugin_sdk::wire::After;\n",
    );
    assert_eq!(
        scan(detected),
        vec![
            (2, "busbar_plugin_sdk::records".to_owned()),
            (4, "busbar_plugin_sdk::ffi".to_owned()),
            (6, "busbar_plugin_sdk::Call".to_owned()),
            (6, "busbar_plugin_sdk::hook::tag".to_owned()),
            (6, "busbar_plugin_sdk::secret::tag".to_owned()),
            (8, "busbar_plugin_sdk::wire".to_owned()),
        ]
    );
}

#[test]
fn scan_detects_crate_aliases_and_imports_that_bind_a_wire_parent_module() {
    for src in [
        "use busbar_plugin_sdk::hook; const X: u16 = hook::tag::CANDIDATE;",
        "use busbar_plugin_sdk as sdk; use sdk::records::Reply;",
        "extern crate busbar_plugin_sdk as sdk;",
        "use busbar_plugin_sdk::*;",
        "use busbar_plugin_sdk::{self as sdk};",
        "use busbar_plugin_sdk::hook as h;",
        "use busbar_plugin_sdk::hook::{self as wire};",
        "use busbar_plugin_sdk::{hook, json};",
        "use busbar_plugin_sdk::{json as j, hook as h};",
        "use busbar_plugin_sdk::hook::*;",
        "use busbar_plugin_sdk::{json, hook::{View, *}};",
    ] {
        assert!(!scan(src).is_empty(), "not flagged: {src}");
    }
}

#[test]
fn scan_allows_typed_imports_sdk_macros_and_import_aliases() {
    for src in [
        "use busbar_plugin_sdk::host::{level, HostExt};",
        "use busbar_plugin_sdk::typed::hook::View;",
        "use busbar_plugin_sdk::typed::{hook, Full};",
        "use busbar_plugin_sdk::json;",
        "use busbar_plugin_sdk::{json as records, secure as hook};",
        "busbar_plugin_sdk::export!(busbar_hook_complexity::PLUGIN);",
        "pub use busbar_hook_complexity::PLUGIN; busbar_plugin_sdk::export!(PLUGIN);",
    ] {
        assert_eq!(scan(src), Vec::<(usize, String)>::new(), "flagged: {src}");
    }
}
