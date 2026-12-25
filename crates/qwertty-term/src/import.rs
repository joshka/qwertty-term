//! `+import-ghostty-config`: convert a real Ghostty config into qwertty-term's
//! TOML config.
//!
//! Ghostty's config is a line-oriented `key = value` file (repeatable keys allowed).
//! We keep upstream's kebab-case key names verbatim (so muscle memory transfers),
//! emit every key that maps 1:1 onto a real qwertty-term `Config` field as TOML,
//! flag the handful of keys whose *value format* differs from ours as a
//! `# needs manual conversion` comment, and preserve every other key as a
//! `# unsupported (not yet)` comment — so nothing is silently lost and the user
//! can see exactly what did and didn't carry over. See
//! `docs/analysis/import-ghostty-config.md` for the full 204-key mapping table.
//!
//! The [`SUPPORTED`] table is the single source of truth for what carries over;
//! a drift-guard test asserts every entry names a real `Config` field.

use std::collections::HashMap;

/// How a supported key's value is rendered as TOML.
#[derive(Clone, Copy)]
enum Kind {
    /// Quoted string (`theme`, `font-family`, …). Covers `Option<String>` /
    /// `String` fields — including the ones we parse into an enum later
    /// (`confirm-close-surface`, `bell-features`), which accept any string.
    Str,
    /// Bare number (`font-size`, `window-width`, …). Emitted only when the value
    /// actually parses as a number; otherwise it falls through to a comment.
    Num,
    /// Boolean, normalized to `true`/`false`.
    Bool,
    /// A whole number, or the string `unlimited`.
    Limit,
}

/// Ghostty keys whose value maps directly onto a real qwertty-term `Config`
/// field. The keys in [`CONVERTED`] are intentionally absent here. Keep this in
/// sync with the `Config` struct in `config.rs`; tests fail if an entry names a
/// field that doesn't exist, or if a field is in none of the tables.
const SUPPORTED: &[(&str, Kind)] = &[
    // Fonts & text
    ("font-family", Kind::Str),
    ("font-size", Kind::Num),
    // Font-metric nudges (`adjust-*`) — MetricModifier strings (`2` / `-5%`),
    // kept as strings and parsed our side (see Config::metric_modifiers).
    ("adjust-cell-width", Kind::Str),
    ("adjust-cell-height", Kind::Str),
    ("adjust-font-baseline", Kind::Str),
    ("adjust-underline-position", Kind::Str),
    ("adjust-underline-thickness", Kind::Str),
    ("adjust-strikethrough-position", Kind::Str),
    ("adjust-strikethrough-thickness", Kind::Str),
    ("adjust-overline-position", Kind::Str),
    ("adjust-overline-thickness", Kind::Str),
    ("adjust-cursor-thickness", Kind::Str),
    ("adjust-cursor-height", Kind::Str),
    ("adjust-box-thickness", Kind::Str),
    ("adjust-icon-height", Kind::Str),
    // Colors / theme
    ("theme", Kind::Str),
    ("cursor-color", Kind::Str),
    ("background", Kind::Str),
    ("foreground", Kind::Str),
    ("selection-background", Kind::Str),
    ("selection-foreground", Kind::Str),
    // Mouse & clipboard
    ("mouse-hide-while-typing", Kind::Bool),
    ("focus-follows-mouse", Kind::Bool),
    ("mouse-shift-capture", Kind::Str),
    ("click-repeat-interval", Kind::Num),
    ("link-osc8", Kind::Bool),
    ("clipboard-read", Kind::Str),
    ("clipboard-write", Kind::Str),
    ("clipboard-write-limit-bytes", Kind::Limit),
    ("scrollback-limit-bytes", Kind::Limit),
    ("scrollback-limit-lines", Kind::Limit),
    ("scrollback-compression", Kind::Bool),
    ("clipboard-paste-protection", Kind::Bool),
    ("clipboard-paste-bracketed-safe", Kind::Bool),
    ("clipboard-trim-trailing-spaces", Kind::Bool),
    ("right-click-action", Kind::Str),
    // Selection
    ("selection-clear-on-typing", Kind::Bool),
    ("selection-clear-on-copy", Kind::Bool),
    // Splits
    ("unfocused-split-opacity", Kind::Num),
    ("unfocused-split-fill", Kind::Str),
    // Quick terminal
    ("quick-terminal-position", Kind::Str),
    ("quick-terminal-size", Kind::Str),
    ("quick-terminal-autohide", Kind::Bool),
    // Bell
    ("bell-features", Kind::Str),
    // Notifications
    ("desktop-notifications", Kind::Bool),
    ("notify-on-command-finish", Kind::Str),
    ("notify-on-command-finish-action", Kind::Str),
    ("progress-style", Kind::Bool),
    // Confirm-close / resize overlay
    ("confirm-close-surface", Kind::Str),
    ("resize-overlay", Kind::Str),
    ("resize-overlay-position", Kind::Str),
    // Window / lifecycle
    ("title", Kind::Str),
    ("quit-after-last-window-closed", Kind::Bool),
    ("window-width", Kind::Num),
    ("window-height", Kind::Num),
    ("window-position-x", Kind::Num),
    ("window-position-y", Kind::Num),
    ("window-save-state", Kind::Str),
    ("window-subtitle", Kind::Str),
    ("window-new-tab-position", Kind::Str),
    ("window-close-tab-focus", Kind::Str),
    ("window-show-tab-bar", Kind::Str),
    ("window-step-resize", Kind::Bool),
    ("window-theme", Kind::Str),
    ("macos-window-shadow", Kind::Bool),
    ("macos-window-buttons", Kind::Str),
    // Terminal
    ("title-report", Kind::Bool),
    ("enquiry-response", Kind::Str),
    ("osc-color-report-format", Kind::Str),
    ("image-storage-limit", Kind::Num),
    ("vt-kam-allowed", Kind::Bool),
    ("vt-window-resize-allowed", Kind::Bool),
];

/// Real qwertty-term fields whose Ghostty value *format* differs from ours, so a
/// verbatim copy wouldn't parse. We emit these as comments carrying the original
/// value plus a note, rather than a broken setting.
const NEEDS_MANUAL: &[(&str, &str)] = &[
    (
        "mouse-scroll-multiplier",
        "qwertty-term uses a [mouse-scroll-multiplier] table (precision/discrete), not a scalar",
    ),
    (
        "resize-overlay-duration",
        "qwertty-term expects a plain number, not a Ghostty duration string (e.g. `250ms`)",
    ),
    (
        "quick-terminal-animation-duration",
        "qwertty-term expects a plain number, not a Ghostty duration string (e.g. `250ms`)",
    ),
    (
        "notify-on-command-finish-after",
        "qwertty-term expects a plain number, not a Ghostty duration string (e.g. `250ms`)",
    ),
];

/// Fields that `convert` handles itself, because their values need some work.
#[cfg(test)]
const CONVERTED: &[&str] = &[
    "keybind",
    "palette",
    "copy-on-select",
    "middle-click-action",
    "macos-option-as-alt",
    "scrollback-limit",
    "selection-word-chars",
];

/// Decode the escapes that Ghostty allows in `selection-word-chars`, which are those of a Zig
/// string. `None` if one is malformed.
fn unescape(value: &str) -> Option<String> {
    String::from_utf8(crate::keybind::unescape_text(value).ok()?).ok()
}

/// Parse Ghostty's `key = value` line syntax into ordered `(key, value)` pairs.
/// Blank lines and `#` comments are skipped; a fully double-quoted value has its
/// surrounding quotes stripped; the split is on the *first* `=` (so a `keybind`
/// value like `shift+enter=text:…` keeps its own `=`).
pub fn parse_ghostty_config(contents: &str) -> Vec<(String, String)> {
    let mut entries = Vec::new();
    for line in contents.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim().to_string();
        let mut value = value.trim().to_string();
        if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
            value = value[1..value.len() - 1].to_string();
        }
        if !key.is_empty() {
            entries.push((key, value));
        }
    }
    entries
}

/// Convert a Ghostty config's text into a qwertty-term `config.toml` string.
pub fn convert(contents: &str) -> String {
    let supported: HashMap<&str, Kind> = SUPPORTED.iter().copied().collect();
    let manual: HashMap<&str, &str> = NEEDS_MANUAL.iter().copied().collect();

    let mut out = vec![
        "# Imported from a Ghostty config by `qwertty-term +import-ghostty-config`.".to_string(),
    ];
    let mut keybinds: Vec<String> = Vec::new();
    let mut palettes: Vec<String> = Vec::new();
    // Scalar settings, deduped last-wins while preserving first-seen order (a
    // repeated Ghostty scalar would otherwise emit a duplicate TOML key).
    let mut scalar_order: Vec<String> = Vec::new();
    let mut scalar_line: HashMap<String, String> = HashMap::new();
    let mut comments: Vec<String> = Vec::new();

    let mut set_scalar = |key: &str, line: String| {
        if !scalar_line.contains_key(key) {
            scalar_order.push(key.to_string());
        }
        scalar_line.insert(key.to_string(), line);
    };

    for (mut key, value) in parse_ghostty_config(contents) {
        // Ghostty renamed this one, and the last of both names counts.
        if key == "scrollback-limit" {
            key = "scrollback-limit-bytes".to_string();
        }
        match key.as_str() {
            // Repeatable keybind → a single TOML array (trigger/action grammar is
            // byte-identical between the two tools; only TOML quoting changes).
            "keybind" => keybinds.push(value),

            // Repeatable `palette = N=color` → a single TOML array (same `N=color`
            // entry syntax; only the array framing/quoting changes).
            "palette" => palettes.push(value),

            // Our `copy-on-select` is on or off, and copies to the system clipboard. `true` and
            // `primary` name Ghostty's own selection clipboard on macOS. `true` still becomes
            // `true`, but someone who wrote `primary` doesn't want the system clipboard changed.
            "copy-on-select" => match value.as_str() {
                "true" | "clipboard" | "both" => set_scalar(&key, format!("{key} = true")),
                "false" | "none" => set_scalar(&key, format!("{key} = false")),
                "primary" => comments.push(format!(
                    "# needs manual conversion (`true` copies to the system clipboard, and there \
                     is no other one yet): {key} = {value}"
                )),
                _ => comments.push(format!("# unsupported value: {key} = {value}")),
            },

            "middle-click-action" => match value.as_str() {
                "primary-paste" | "ignore" => {
                    set_scalar(&key, format!("{key} = {}", toml_string(&value)));
                }
                _ => comments.push(format!("# unsupported value: {key} = {value}")),
            },

            "macos-option-as-alt" => match value.as_str() {
                "true" | "false" => set_scalar(&key, format!("{key} = {value}")),
                "left" | "right" => {
                    set_scalar(&key, format!("{key} = {}", toml_string(&value)));
                }
                _ => comments.push(format!("# unsupported value: {key} = {value}")),
            },

            "selection-word-chars" => match unescape(&value) {
                Some(chars) => set_scalar(&key, format!("{key} = {}", toml_string(&chars))),
                None => comments.push(format!("# unsupported value: {key} = {value}")),
            },

            other if supported.contains_key(other) => match supported[other] {
                Kind::Str => set_scalar(other, format!("{other} = {}", toml_string(&value))),
                Kind::Bool if matches!(value.as_str(), "true" | "false") => {
                    set_scalar(other, format!("{other} = {value}"));
                }
                Kind::Bool => comments.push(format!(
                    "# unsupported value (not true or false): {other} = {value}"
                )),
                Kind::Limit if value == "unlimited" => {
                    set_scalar(other, format!("{other} = \"unlimited\""));
                }
                Kind::Limit if value.parse::<u64>().is_ok() => {
                    set_scalar(other, format!("{other} = {value}"));
                }
                Kind::Num if value.parse::<f64>().is_ok() => {
                    set_scalar(other, format!("{other} = {value}"));
                }
                Kind::Num | Kind::Limit => {
                    comments.push(format!(
                        "# unsupported value (not a number): {other} = {value}"
                    ));
                }
            },

            other if manual.contains_key(other) => {
                comments.push(format!(
                    "# needs manual conversion ({}): {other} = {value}",
                    manual[other]
                ));
            }

            // Anything else: keep it as a comment so nothing is silently dropped.
            _ => comments.push(format!("# unsupported (not yet): {key} = {value}")),
        }
    }

    for key in &scalar_order {
        out.push(scalar_line[key].clone());
    }

    if !keybinds.is_empty() {
        let array = keybinds
            .iter()
            .map(|k| toml_string(k))
            .collect::<Vec<_>>()
            .join(", ");
        out.push(format!("keybind = [{array}]"));
    }

    if !palettes.is_empty() {
        let array = palettes
            .iter()
            .map(|p| toml_string(p))
            .collect::<Vec<_>>()
            .join(", ");
        out.push(format!("palette = [{array}]"));
    }

    if !comments.is_empty() {
        out.push(String::new());
        out.push("# Not carried over (preserved here for reference):".to_string());
        out.extend(comments);
    }

    out.push(String::new());
    out.join("\n")
}

/// Serialize a string as a TOML string (quoted, with escapes handled) — used so
/// a `keybind` value's backslashes (`text:\x1b\r`) round-trip correctly (TOML
/// picks a literal single-quoted form for values with backslashes).
fn toml_string(s: &str) -> String {
    toml::Value::String(s.to_string()).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_splits_on_first_equals_and_strips_quotes() {
        let entries = parse_ghostty_config(
            "# a comment\nfont-family = \"FiraCode Nerd Font Mono\"\n\nkeybind = shift+enter=text:\\x1b\\r\n",
        );
        assert_eq!(
            entries,
            vec![
                (
                    "font-family".to_string(),
                    "FiraCode Nerd Font Mono".to_string()
                ),
                // First `=` splits key/value; the keybind's own `=` stays.
                (
                    "keybind".to_string(),
                    "shift+enter=text:\\x1b\\r".to_string()
                ),
            ]
        );
    }

    /// Acceptance test: the maintainer's real Ghostty config round-trips to clean
    /// TOML (docs/analysis/import-ghostty-config.md §5).
    #[test]
    fn converts_the_maintainers_real_config() {
        let ghostty = "\
# ghostty template header comment
font-family = FiraCode Nerd Font Mono
theme = Aardvark Ink
copy-on-select = clipboard
font-size = 16
keybind = shift+enter=text:\\x1b\\r
";
        let toml = convert(ghostty);
        assert!(
            toml.contains("font-family = \"FiraCode Nerd Font Mono\""),
            "{toml}"
        );
        assert!(toml.contains("theme = \"Aardvark Ink\""), "{toml}");
        assert!(toml.contains("copy-on-select = true"), "{toml}");
        assert!(toml.contains("font-size = 16"), "{toml}");
        // TOML emits a literal (single-quoted) string when the value has
        // backslashes, so the keybind's `\x1b\r` carries over unescaped.
        assert!(
            toml.contains(r"keybind = ['shift+enter=text:\x1b\r']"),
            "{toml}"
        );
        // And the emitted TOML parses back into our Config without error.
        assert!(crate::config::parse(&toml).is_ok(), "{toml}");
    }

    #[test]
    fn maps_bool_numeric_and_string_keys() {
        let toml = convert(
            "mouse-hide-while-typing = true\nwindow-width = 120\nright-click-action = paste\n",
        );
        assert!(toml.contains("mouse-hide-while-typing = true"), "{toml}");
        assert!(toml.contains("window-width = 120"), "{toml}");
        assert!(toml.contains("right-click-action = \"paste\""), "{toml}");
        assert!(crate::config::parse(&toml).is_ok(), "{toml}");
    }

    #[test]
    fn copy_on_select_values() {
        for (value, expected) in [
            ("true", "copy-on-select = true"),
            ("clipboard", "copy-on-select = true"),
            ("both", "copy-on-select = true"),
            ("false", "copy-on-select = false"),
            ("none", "copy-on-select = false"),
        ] {
            let toml = convert(&format!("copy-on-select = {value}\n"));
            assert!(toml.lines().any(|line| line == expected), "{toml}");
        }
        let toml = convert("copy-on-select = primary\n");
        assert!(toml.contains("): copy-on-select = primary"), "{toml}");
        let config = crate::config::parse(&toml).unwrap();
        assert!(!config.copy_on_select, "{toml}");
    }

    #[test]
    fn macos_option_as_alt_values() {
        use qwertty_term_input::key_mods::OptionAsAlt;
        for (value, expected) in [
            ("true", Some(OptionAsAlt::True)),
            ("false", Some(OptionAsAlt::False)),
            ("left", Some(OptionAsAlt::Left)),
            ("right", Some(OptionAsAlt::Right)),
            ("both", None),
        ] {
            let toml = convert(&format!("macos-option-as-alt = {value}\n"));
            let config = crate::config::parse(&toml).unwrap();
            assert_eq!(config.macos_option_as_alt(), expected, "{toml}");
        }
    }

    #[test]
    fn scrollback_limits_are_imported() {
        let limits = |contents: &str| {
            let config = crate::config::parse(&convert(contents)).unwrap();
            let limits = config.scrollback_limits();
            (limits.bytes, limits.lines)
        };
        // Both names of the first one, and the last line counts.
        assert_eq!(limits("scrollback-limit = 1234\n"), (Some(1234), None));
        assert_eq!(
            limits("scrollback-limit-bytes = 1\nscrollback-limit = 2\n"),
            (Some(2), None)
        );
        assert_eq!(
            limits("scrollback-limit-bytes = unlimited\nscrollback-limit-lines = 567\n"),
            (None, Some(567))
        );
        let toml = convert("scrollback-limit-bytes = 1.5\n");
        assert!(
            toml.contains("(not a number): scrollback-limit-bytes = 1.5"),
            "{toml}"
        );
    }

    #[test]
    fn selection_word_chars_are_unescaped() {
        let toml = convert(r#"selection-word-chars = " \t'\"\\\x7c\u{2502}é""#);
        let config = crate::config::parse(&toml).unwrap();
        assert_eq!(
            config.selection_word_chars.as_deref(),
            Some(" \t'\"\\|\u{2502}é")
        );
        for bad in [r"\q", r"\x4", r"\u{zz}", r"\u{110000}", r"a\"] {
            assert_eq!(unescape(bad), None, "{bad}");
        }
    }

    #[test]
    fn values_we_cannot_use_become_comments() {
        let toml = convert("middle-click-action = clipboard-paste\nfocus-follows-mouse = maybe\n");
        assert!(
            toml.contains("): focus-follows-mouse = maybe")
                && toml.contains("# unsupported value: middle-click-action = clipboard-paste"),
            "{toml}"
        );
    }

    #[test]
    fn format_mismatched_keys_become_manual_comments() {
        let toml = convert("mouse-scroll-multiplier = 3.0\nresize-overlay-duration = 4s\n");
        assert!(
            toml.contains("# needs manual conversion")
                && toml.contains("mouse-scroll-multiplier = 3.0"),
            "{toml}"
        );
        assert!(toml.contains("resize-overlay-duration = 4s"), "{toml}");
        // The emitted doc is still valid (the mismatched keys are comments).
        assert!(crate::config::parse(&toml).is_ok(), "{toml}");
    }

    #[test]
    fn non_numeric_value_for_a_numeric_key_is_commented_not_emitted() {
        let toml = convert("font-size = huge\n");
        assert!(
            toml.contains("# unsupported value (not a number): font-size = huge"),
            "{toml}"
        );
        assert!(crate::config::parse(&toml).is_ok(), "{toml}");
    }

    #[test]
    fn unsupported_keys_become_comments() {
        let toml = convert("background-blur = true\ntheme = Nord\n");
        assert!(toml.contains("theme = \"Nord\""));
        assert!(
            toml.contains("# unsupported (not yet): background-blur = true"),
            "{toml}"
        );
    }

    #[test]
    fn multiple_palette_entries_accumulate_into_one_array() {
        let toml = convert("palette = 0=#1e1e2e\npalette = 1=#f38ba8\n");
        assert!(
            toml.contains(r##"palette = ["0=#1e1e2e", "1=#f38ba8"]"##),
            "{toml}"
        );
        assert!(crate::config::parse(&toml).is_ok(), "{toml}");
    }

    #[test]
    fn multiple_keybinds_accumulate_into_one_array() {
        let toml = convert("keybind = ctrl+a=text:x\nkeybind = ctrl+b=text:y\n");
        assert!(
            toml.contains("keybind = [\"ctrl+a=text:x\", \"ctrl+b=text:y\"]"),
            "{toml}"
        );
    }

    #[test]
    fn repeated_scalar_key_is_deduped_last_wins() {
        let toml = convert("theme = First\ntheme = Second\n");
        assert!(toml.contains("theme = \"Second\""), "{toml}");
        assert!(!toml.contains("First"), "{toml}");
        // No duplicate `theme` key → the doc parses.
        assert!(crate::config::parse(&toml).is_ok(), "{toml}");
    }

    /// Drift guard: every key we claim to support (and every "needs manual" key)
    /// must name a *real* `Config` field. `Config` doesn't `deny_unknown_fields`,
    /// so a genuinely-unknown key parses fine — but a real field rejects a
    /// deliberately mistyped value, which an ignored unknown key would not. No
    /// single value is wrong for *every* field type (a struct field like
    /// `mouse-scroll-multiplier` accepts both a table `{}` and an empty seq
    /// `[]`), so we probe with two — `[]` and `false` — and require at least one
    /// to error: every real field rejects one of them, while an unknown key
    /// silently ignores both. `keybind` (a real array field) is intentionally
    /// not guarded here.
    #[test]
    fn every_supported_key_is_a_real_config_field() {
        let keys = SUPPORTED
            .iter()
            .map(|(k, _)| *k)
            .chain(NEEDS_MANUAL.iter().map(|(k, _)| *k))
            .chain(CONVERTED.iter().copied().filter(|key| *key != "keybind"));
        for key in keys {
            let rejects_a_wrong_type = ["[]", "false"]
                .iter()
                .any(|v| crate::config::parse(&format!("{key} = {v}")).is_err());
            assert!(
                rejects_a_wrong_type,
                "`{key}` is not a real Config field — the import table has \
                 drifted from config.rs"
            );
        }
    }

    /// The names of the fields of [`crate::config::Config`], as serde sees them.
    fn config_fields() -> &'static [&'static str] {
        struct Fields<'a>(&'a mut &'static [&'static str]);
        impl<'de> serde::Deserializer<'de> for Fields<'_> {
            type Error = serde::de::value::Error;
            fn deserialize_struct<V: serde::de::Visitor<'de>>(
                self,
                _name: &'static str,
                fields: &'static [&'static str],
                _visitor: V,
            ) -> Result<V::Value, Self::Error> {
                *self.0 = fields;
                Err(serde::de::Error::custom("only the names are wanted"))
            }
            fn deserialize_any<V: serde::de::Visitor<'de>>(
                self,
                _visitor: V,
            ) -> Result<V::Value, Self::Error> {
                unreachable!("Config is a struct")
            }
            serde::forward_to_deserialize_any! {
                bool i8 i16 i32 i64 u8 u16 u32 u64 f32 f64 char str string bytes byte_buf option
                unit unit_struct newtype_struct seq tuple tuple_struct map enum identifier
                ignored_any
            }
        }
        let mut fields: &[&str] = &[];
        let result =
            <crate::config::Config as serde::Deserialize>::deserialize(Fields(&mut fields));
        assert!(result.is_err());
        fields
    }

    /// The other direction: a new setting must be added to one of the tables.
    #[test]
    fn every_config_field_can_be_imported() {
        let fields = config_fields();
        assert!(fields.contains(&"font-size"), "{fields:?}");
        for field in fields {
            let known = SUPPORTED.iter().any(|(key, _)| key == field)
                || NEEDS_MANUAL.iter().any(|(key, _)| key == field)
                || CONVERTED.contains(field);
            assert!(known, "`{field}` is missing from the import tables");
        }
    }
}
