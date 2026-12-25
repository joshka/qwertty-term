//! OSC 66: kitty text sizing protocol. Port of
//! `osc/parsers/kitty_text_sizing.zig`.

use crate::log::{Level, Log};
use crate::osc::Command;

/// The scope of log messages from here.
const SCOPE: &str = "kitty_text_sizing";

pub const MAX_PAYLOAD_LENGTH: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VAlign {
    #[default]
    Top,
    Bottom,
    Center,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HAlign {
    #[default]
    Left,
    Right,
    Center,
}

/// OSC 66 command payload. Port of `kitty_text_sizing.zig` `OSC`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KittyTextSizing {
    pub scale: u8,
    pub width: u8,
    pub numerator: u8,
    pub denominator: u8,
    pub valign: VAlign,
    pub halign: HAlign,
    pub text: String,
}

impl Default for KittyTextSizing {
    fn default() -> Self {
        KittyTextSizing {
            scale: 1,
            width: 0,
            numerator: 0,
            denominator: 0,
            valign: VAlign::default(),
            halign: HAlign::default(),
            text: String::new(),
        }
    }
}

impl KittyTextSizing {
    fn update(&mut self, key: u8, value: &[u8]) -> Result<(), UpdateError> {
        use UpdateError::InvalidValue;
        let value = std::str::from_utf8(value).map_err(|_| InvalidValue)?;
        let v: u8 = crate::parse_int::parse_unsigned(value).ok_or(InvalidValue)?;
        if v > 15 {
            return Err(InvalidValue);
        }
        match key {
            b's' => {
                if v == 0 {
                    return Err(InvalidValue);
                }
                if v > 7 {
                    return Err(InvalidValue);
                }
                self.scale = v;
            }
            b'w' => {
                if v > 7 {
                    return Err(InvalidValue);
                }
                self.width = v;
            }
            b'n' => self.numerator = v,
            b'd' => self.denominator = v,
            b'v' => {
                self.valign = match v {
                    0 => VAlign::Top,
                    1 => VAlign::Bottom,
                    2 => VAlign::Center,
                    _ => return Err(InvalidValue),
                }
            }
            b'h' => {
                self.halign = match v {
                    0 => HAlign::Left,
                    1 => HAlign::Right,
                    2 => HAlign::Center,
                    _ => return Err(InvalidValue),
                }
            }
            _ => return Err(UpdateError::UnknownKey),
        }
        Ok(())
    }
}

/// Why a parameter is skipped.
enum UpdateError {
    UnknownKey,
    InvalidValue,
}

/// Parse OSC 66. Port of `kitty_text_sizing.zig` `parse`. Requires
/// unbounded capture (checked by the caller). Only the text has to be UTF-8:
/// a parameter that isn't is skipped like any other invalid one.
pub fn parse(rest: &[u8], log: &Log) -> Option<Command> {
    let data = rest.strip_prefix(b";")?;

    let warn = |message: std::fmt::Arguments<'_>| log.warn(SCOPE, message);
    let Some(payload_start) = data.iter().position(|&b| b == b';') else {
        warn(format_args!("missing semicolon before payload"));
        return None;
    };
    let payload = &data[payload_start + 1..];

    if payload.len() > MAX_PAYLOAD_LENGTH {
        warn(format_args!("payload is too long"));
        return None;
    }
    let payload = std::str::from_utf8(payload).ok();
    let Some(payload) = payload.filter(|s| crate::osc::parsers::is_safe_utf8(s)) else {
        warn(format_args!("payload is not escape code safe UTF-8"));
        return None;
    };

    let mut cmd = KittyTextSizing {
        text: payload.to_string(),
        ..KittyTextSizing::default()
    };

    if payload_start > 0 {
        for kv in data[..payload_start].split(|&b| b == b':') {
            let mut it = kv.splitn(2, |&b| b == b'=');
            let Some(k) = it.next() else { continue };
            let &[key] = k else {
                warn(format_args!("key must be a single character"));
                continue;
            };
            let Some(value) = it.next() else {
                warn(format_args!("missing value"));
                continue;
            };
            if let Err(error) = cmd.update(key, value) {
                log.write(Level::Warning, SCOPE, |m| {
                    let (before, after) = match error {
                        UpdateError::UnknownKey => ("unknown key: '", "'"),
                        UpdateError::InvalidValue => {
                            ("invalid value for key '", "': error.InvalidValue")
                        }
                    };
                    m.text(format_args!("{before}"));
                    m.bytes(&[key]);
                    m.text(format_args!("{after}"));
                });
            }
        }
    }

    Some(Command::KittyTextSizing(cmd))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::osc;

    fn run(body: &str) -> Option<Command> {
        let mut p = osc::Parser::with_allocator();
        for c in body.bytes() {
            p.next(c);
        }
        p.end(Some(0x1b))
    }

    /// The expected results are those of `ghostty_osc_end` in 1.1.0.
    #[test]
    fn osc_66_only_the_text_has_to_be_safe_utf8() {
        let parse = |body: &[u8]| {
            let mut p = osc::Parser::with_allocator();
            for &c in body {
                p.next(c);
            }
            p.end(Some(0x07))
        };
        for text in [
            b"a\xffb".as_slice(),
            b"\xc3",
            b"\xed\xa0\x80",
            b"\xc0\x80",
            b"\xf4\x90\x80\x80",
            b"a\x7f",
            b"\xc2\x85",
        ] {
            assert_eq!(parse(&[b"66;;", text].concat()), None, "{text:x?}");
        }
        for (body, scale, text) in [
            (b"66;;\xe2\x98\x80".as_slice(), 1, "\u{2600}"),
            (b"66;s=\xff;ok", 1, "ok"),
            (b"66;\xff=2:s=2;ok", 2, "ok"),
        ] {
            let Some(Command::KittyTextSizing(t)) = parse(body) else {
                panic!("{body:x?} was rejected")
            };
            assert_eq!((t.scale, t.text.as_str()), (scale, text));
        }
    }

    // Zig: kitty_text_sizing.zig "OSC 66: empty parameters".
    #[test]
    fn osc_66_empty_parameters() {
        let cmd = run("66;;bobr").unwrap();
        let Command::KittyTextSizing(t) = cmd else {
            panic!()
        };
        assert_eq!(t.scale, 1);
        assert_eq!(t.text, "bobr");
    }

    // Zig: kitty_text_sizing.zig "OSC 66: single parameter".
    #[test]
    fn osc_66_single_parameter() {
        let cmd = run("66;s=2;kurwa").unwrap();
        let Command::KittyTextSizing(t) = cmd else {
            panic!()
        };
        assert_eq!(t.scale, 2);
        assert_eq!(t.text, "kurwa");
    }

    // Zig: kitty_text_sizing.zig "OSC 66: multiple parameters".
    #[test]
    fn osc_66_multiple_parameters() {
        let cmd = run("66;s=2:w=7:n=13:d=15:v=1:h=2;long").unwrap();
        let Command::KittyTextSizing(t) = cmd else {
            panic!()
        };
        assert_eq!(t.scale, 2);
        assert_eq!(t.width, 7);
        assert_eq!(t.numerator, 13);
        assert_eq!(t.denominator, 15);
        assert_eq!(t.valign, VAlign::Bottom);
        assert_eq!(t.halign, HAlign::Center);
        assert_eq!(t.text, "long");
    }

    // Zig: kitty_text_sizing.zig "OSC 66: scale is zero".
    #[test]
    fn osc_66_scale_is_zero() {
        let cmd = run("66;s=0;nope").unwrap();
        let Command::KittyTextSizing(t) = cmd else {
            panic!()
        };
        assert_eq!(t.scale, 1);
    }

    // Zig: kitty_text_sizing.zig "OSC 66: invalid parameters".
    #[test]
    fn osc_66_invalid_parameters() {
        let cmd = run("66;w=8:v=3:n=16;").unwrap();
        let Command::KittyTextSizing(t) = cmd else {
            panic!()
        };
        assert_eq!(t.width, 0);
        assert_eq!(t.valign, VAlign::Top);
        assert_eq!(t.numerator, 0);
    }

    // Zig: kitty_text_sizing.zig "OSC 66: UTF-8".
    #[test]
    fn osc_66_utf8() {
        let cmd = run("66;;👻魑魅魍魉ゴースッティ").unwrap();
        let Command::KittyTextSizing(t) = cmd else {
            panic!()
        };
        assert_eq!(t.text, "👻魑魅魍魉ゴースッティ");
    }

    // Zig: kitty_text_sizing.zig "OSC 66: unsafe UTF-8".
    #[test]
    fn osc_66_unsafe_utf8() {
        assert_eq!(run("66;;\n"), None);
    }

    // Not in Zig: bytes that aren't UTF-8 are skipped in the parameters, and
    // rejected in the text.
    #[test]
    fn invalid_utf8_parameters_are_skipped() {
        let mut p = osc::Parser::with_allocator();
        p.next_slice(b"66;\xffa:s=\xff:w=2;hi");
        assert_eq!(
            p.end(None),
            Some(Command::KittyTextSizing(KittyTextSizing {
                width: 2,
                text: "hi".to_string(),
                ..KittyTextSizing::default()
            }))
        );
        p.reset();
        p.next_slice(b"66;;h\xff");
        assert_eq!(p.end(None), None);
    }

    // Zig: kitty_text_sizing.zig "OSC 66: overlong UTF-8".
    #[test]
    fn osc_66_overlong_utf8() {
        let long = "bobr".repeat(1025);
        let body = format!("66;;{long}");
        assert_eq!(run(&body), None);
    }

    // Zig: kitty_text_sizing.zig "OSC 66: numeric fields reject digit
    // separators".
    #[test]
    fn numeric_fields_reject_digit_separators() {
        let mut p = osc::Parser::new();
        p.next_slice(b"66;s=0_2;text");
        assert_eq!(
            p.end(None),
            Some(Command::KittyTextSizing(KittyTextSizing {
                text: "text".to_string(),
                ..KittyTextSizing::default()
            }))
        );
    }
}
