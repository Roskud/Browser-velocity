//! The version is written in a few places besides `Cargo.toml`. A release is
//! made of all of them, so they have to agree.

const VERSION: &str = env!("CARGO_PKG_VERSION");

#[test]
fn the_changelog_has_a_section_for_this_version() {
    let changelog = include_str!("../CHANGELOG.md");
    let heading = format!("## {VERSION}");
    assert!(
        changelog.lines().any(|line| line.trim_end() == heading),
        "CHANGELOG.md has no \"{heading}\" section: the release would be published without its notes"
    );
}

/// The site shows the key change of the latest release, from two hidden
/// lines of its notes: they come from the version's section here.
#[test]
fn the_changelog_names_the_key_change_of_this_version() {
    let changelog = include_str!("../CHANGELOG.md");
    let heading = format!("## {VERSION}");
    let section: String = changelog
        .lines()
        .skip_while(|line| line.trim_end() != heading)
        .skip(1)
        .take_while(|line| !line.starts_with("## "))
        .collect::<Vec<_>>()
        .join("\n");
    for language in ["ru", "en"] {
        let marker = format!("<!-- highlight-{language}: ");
        let line = section
            .lines()
            .find(|line| line.starts_with(&marker))
            .unwrap_or_else(|| panic!("the {heading} section has no \"{marker}... -->\" line"));
        let text = line[marker.len()..]
            .trim_end()
            .trim_end_matches("-->")
            .trim();
        assert!(
            (10..=60).contains(&text.chars().count()) && !text.contains("--"),
            "the key change of {VERSION} in {language} should be a short line: {text:?}"
        );
    }
}

#[test]
fn the_installer_script_defaults_to_this_version() {
    let script = include_str!("../installer/velocity.nsi");
    let define = format!("!define VERSION \"{VERSION}\"");
    assert!(
        script.contains(&define),
        "installer/velocity.nsi does not default to version {VERSION}"
    );
}

#[test]
fn the_readme_names_this_version() {
    let readme = include_str!("../README.md");
    assert!(
        readme.contains(&format!("Версия {VERSION}.")),
        "README.md does not say \"Версия {VERSION}.\""
    );
}

/// makensis reads a script without a byte order mark in the code page of the
/// machine it runs on, so text outside ASCII in it comes out differently on
/// different machines - and compiles everywhere. The script therefore stays
/// ASCII, and texts in other alphabets are included with their encoding
/// named.
#[test]
fn the_installer_script_does_not_leave_its_encoding_to_chance() {
    let script = include_str!("../installer/velocity.nsi");
    for (number, line) in script.lines().enumerate() {
        assert!(
            line.is_ascii(),
            "installer/velocity.nsi:{}: text outside ASCII belongs in an included file",
            number + 1
        );
    }
    assert!(
        script.contains("!include /CHARSET=UTF8 \"lang-ru.nsh\""),
        "the Russian texts must be included with their encoding named"
    );
    // The included file is what the include says it is: UTF-8, no byte
    // order mark (include_str! has already checked that it is UTF-8).
    let russian = include_str!("../installer/lang-ru.nsh");
    assert!(!russian.starts_with('\u{feff}'));
    assert!(russian.chars().any(|ch| ('а'..='я').contains(&ch)));
}

/// Every message exists in both languages: a missing one would be shown as
/// an empty box.
#[test]
fn the_installer_has_every_message_in_both_languages() {
    fn names<'a>(text: &'a str, language: &str) -> Vec<&'a str> {
        let mut found: Vec<&str> = text
            .lines()
            .filter_map(|line| line.trim().strip_prefix("LangString "))
            .filter(|rest| rest.contains(&format!("${{LANG_{language}}}")))
            .filter_map(|rest| rest.split_whitespace().next())
            .collect();
        found.sort_unstable();
        found
    }
    let english = names(include_str!("../installer/velocity.nsi"), "ENGLISH");
    let russian = names(include_str!("../installer/lang-ru.nsh"), "RUSSIAN");
    assert!(!english.is_empty());
    assert_eq!(english, russian);
    assert!(names(include_str!("../installer/velocity.nsi"), "RUSSIAN").is_empty());
}

#[test]
fn the_uninstaller_cleans_delta_backup_files_recursively_without_following_reparse_points() {
    let script = include_str!("../installer/velocity.nsi");
    assert!(script.contains("Function un.RemoveOldFiles"));
    assert!(script.contains("Delete \"$R0\\*.velocity-old\""));
    assert!(script.contains("FILE_ATTRIBUTE_REPARSE_POINT"));
    assert!(
        script.contains("Push 3\n  Push \"$INSTDIR\"\n  Call un.RemoveOldFiles")
            || script.contains("Push 3\r\n  Push \"$INSTDIR\"\r\n  Call un.RemoveOldFiles")
    );
}

#[test]
fn workflows_declare_explicit_permissions_and_avoid_legacy_node20_actions() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(".github/workflows");
    let mut checked = 0usize;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|s| s.to_str()) != Some("yml") {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let name = path.file_name().unwrap().to_string_lossy();
        assert!(
            text.lines().any(|line| line.starts_with("permissions:")),
            "{name} must declare top-level permissions"
        );
        assert!(
            !text.contains('\t'),
            "{name} must not contain tab characters"
        );
        for (idx, line) in text.lines().enumerate() {
            let trimmed = line.trim();
            let Some(uses) = trimmed
                .strip_prefix("uses:")
                .or_else(|| trimmed.strip_prefix("- uses:"))
                .map(str::trim)
            else {
                continue;
            };
            if let Some(rest) = uses.strip_prefix("actions/") {
                let (_, tag) = rest
                    .split_once('@')
                    .unwrap_or_else(|| panic!("{name}:{}: unpinned action {uses}", idx + 1));
                let tag = tag.split('#').next().unwrap_or(tag).trim();
                assert!(
                    !matches!(tag, "v1" | "v2" | "v3" | "v4"),
                    "{name}:{}: legacy action tag {uses} should use a Node 24 major",
                    idx + 1
                );
            }
        }
        checked += 1;
    }
    assert!(
        checked >= 7,
        "expected at least 7 workflows, checked {checked}"
    );
}

#[test]
fn ci_and_perf_stress_workflows_keep_security_and_harness_gates() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(".github/workflows");
    let ci = std::fs::read_to_string(dir.join("ci.yml")).unwrap();
    for required in [
        "python3 scripts/test-release-packaging.py",
        "python3 scripts/test-perf-bench.py",
        "scripts/test-sign-release.py",
        "python3 scripts/check-ipc-args.py",
        "Sign checksums when provisioned",
    ] {
        assert!(ci.contains(required), "ci.yml missing gate: {required}");
    }

    let perf = std::fs::read_to_string(dir.join("perf-stress.yml")).unwrap();
    assert!(perf.contains("workflow_dispatch:"));
    assert!(!perf.contains("\n  push:"));
    assert!(!perf.contains("\n  pull_request:"));
    for required in [
        "python scripts/test-perf-bench.py",
        "python scripts/perf-bench.py",
        "dist/perf/report.json",
        "dist/perf/report.md",
    ] {
        assert!(
            perf.contains(required),
            "perf-stress.yml missing step: {required}"
        );
    }
}
