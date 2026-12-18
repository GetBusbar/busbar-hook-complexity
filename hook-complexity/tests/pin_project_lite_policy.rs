//! Dependency policy (Aikido 66266449): no lockfile of this repository may resolve
//! `pin-project-lite` below 0.2.19.

fn valid_ident_chars(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn parse_component(part: &str) -> Option<u64> {
    if part.is_empty()
        || !part.bytes().all(|b| b.is_ascii_digit())
        || (part.len() > 1 && part.starts_with('0'))
    {
        return None;
    }
    part.parse::<u64>().ok()
}

fn parse(version: &str) -> Option<(u64, u64, u64, bool)> {
    let core_and_pre = match version.split_once('+') {
        Some((head, build)) => {
            if build.is_empty() || !build.split('.').all(valid_ident_chars) {
                return None;
            }
            head
        }
        None => version,
    };
    let (core, is_prerelease) = match core_and_pre.split_once('-') {
        Some((core, pre)) => {
            if pre.is_empty()
                || !pre.split('.').all(|id| {
                    valid_ident_chars(id)
                        && !(id.bytes().all(|b| b.is_ascii_digit())
                            && id.len() > 1
                            && id.starts_with('0'))
                })
            {
                return None;
            }
            (core, true)
        }
        None => (core_and_pre, false),
    };
    let mut it = core.split('.');
    let major = parse_component(it.next()?)?;
    let minor = parse_component(it.next()?)?;
    let patch = parse_component(it.next()?)?;
    if it.next().is_some() {
        return None;
    }
    Some((major, minor, patch, is_prerelease))
}

fn meets_floor(version: &str) -> bool {
    let Some((major, minor, patch, is_prerelease)) = parse(version) else {
        return false;
    };
    (major, minor, patch) > (0, 2, 19) || ((major, minor, patch) == (0, 2, 19) && !is_prerelease)
}

#[test]
fn prerelease_and_malformed_versions_do_not_satisfy_the_floor() {
    assert!(meets_floor("0.2.19"));
    assert!(meets_floor("0.2.19+build.1"));
    assert!(meets_floor("0.2.19+meta-1.2"));
    assert!(meets_floor("0.2.20-rc.1"));
    assert!(!meets_floor("0.2.19-rc.1"));
    assert!(!meets_floor("0.2.18"));
    assert!(!meets_floor("not-a-version"));
    assert!(!meets_floor("0.2.19.1"));
    assert!(!meets_floor("0.2.19-"));
    assert!(!meets_floor("0.2.19+"));
    assert!(!meets_floor("0.2.019"));
    assert!(!meets_floor("0.02.19"));
    assert!(!meets_floor("00.2.19"));
    assert!(!meets_floor("0.2.19+build..1"));
    assert!(!meets_floor("0.2.19-rc..1"));
    assert!(!meets_floor("0.2.20-01"));
}

#[test]
fn lockfiles_resolve_pin_project_lite_at_0_2_19_or_newer() {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/..");
    let mut checked = 0;
    for rel in ["Cargo.lock", "fuzz/Cargo.lock"] {
        let path = format!("{root}/{rel}");
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let mut lines = text.lines();
        while let Some(line) = lines.next() {
            if line.trim() != "name = \"pin-project-lite\"" {
                continue;
            }
            let version = lines
                .next()
                .unwrap_or("")
                .trim()
                .trim_start_matches("version = ")
                .trim_matches('"');
            assert!(
                meets_floor(version),
                "{rel} resolves pin-project-lite {version}; 0.2.19 or newer is required"
            );
            checked += 1;
        }
    }
    assert!(
        checked > 0,
        "no pin-project-lite entry found in any lockfile"
    );
}
