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
