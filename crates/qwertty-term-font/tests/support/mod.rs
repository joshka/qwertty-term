//! A font that must be installed on the system, for tests of what the bundled fonts can't
//! cover: finding a font by name, and ligatures. Tests of other crates include this file too.

pub const FIRA_CODE: &str = "FiraCode Nerd Font Mono";

/// Whether to run a test that needs [`FIRA_CODE`]. `loaded` is the family that a lookup of it
/// returned, which is another one if it isn't installed.
///
/// A skipped test counts as passed, so CI installs the font and sets
/// `QWERTTY_TERM_REQUIRE_TEST_FONTS`, which makes this panic instead.
pub fn is_fira_code(loaded: Option<&str>) -> bool {
    let found = loaded.is_some_and(|family| family.to_lowercase().contains("fira"));
    if !found {
        let required = std::env::var_os("QWERTTY_TERM_REQUIRE_TEST_FONTS").is_some();
        assert!(!required, "{FIRA_CODE} is not installed, found {loaded:?}");
        eprintln!("SKIP: {FIRA_CODE} not installed");
    }
    found
}
