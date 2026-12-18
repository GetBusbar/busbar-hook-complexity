//! Dependency policy (Aikido 66266449): no lockfile of this repository may resolve
//! `pin-project-lite` below 0.2.19.

fn parse(version: &str) -> Option<(u64, u64, u64, bool)> {
    let core_and_pre = version.split('+').next()?;
    let (core, is_prerelease) = match core_and_pre.split_once('-') {
        Some((core, pre)) => (!pre.is_empty()).then_some((core, true))?,
        None => (core_and_pre, false),
    };
    let mut it = core.split('.');
    let major = it.next()?.parse::<u64>().ok()?;
    let minor = it.next()?.parse::<u64>().ok()?;
    let patch = it.next()?.parse::<u64>().ok()?;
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
    assert!(meets_floor("0.2.20-rc.1"));
    assert!(!meets_floor("0.2.19-rc.1"));
    assert!(!meets_floor("0.2.18"));
    assert!(!meets_floor("not-a-version"));
    assert!(!meets_floor("0.2.19.1"));
    assert!(!meets_floor("0.2.19-"));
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
