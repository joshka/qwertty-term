//! OSC 99: Kitty desktop notifications. Port of
//! `osc/parsers/kitty_desktop_notification.zig`.
//!
//! Specification: <https://sw.kovidgoyal.net/kitty/desktop-notifications/>

use crate::log::Log;
use crate::osc::kitty_metadata::Values;
use crate::osc::{Command, Terminator};
use crate::parse_int::parse_signed;

pub const MAX_PLAIN_PAYLOAD_BYTES: usize = 2048;
pub const MAX_ENCODED_PAYLOAD_BYTES: usize = 4096;

/// OSC 99 command. Port of `kitty_desktop_notification.zig` `OSC`.
///
/// The methods read one metadata key each. Unknown and malformed values are
/// ignored: a key with a protocol default returns that default, and any other
/// key returns `None`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KittyDesktopNotification {
    /// The raw metadata.
    pub metadata: Vec<u8>,
    /// The raw payload. It is base64 if [`encoded`](Self::encoded) is true.
    pub payload: String,
    /// How the program ended the sequence, for responses.
    pub terminator: Terminator,
}

/// What happens when a notification is clicked (`a`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotificationAction {
    pub focus: bool,
    pub report: bool,
}

impl Default for NotificationAction {
    fn default() -> Self {
        NotificationAction {
            focus: true,
            report: false,
        }
    }
}

impl NotificationAction {
    /// Parse a comma-separated list, where a leading `-` turns an action off.
    /// Any unknown action makes the whole value the default.
    fn parse(s: &str) -> NotificationAction {
        let mut result = NotificationAction::default();
        for raw in s.split(',') {
            let part = raw.trim_ascii();
            let (name, value) = match part.strip_prefix('-') {
                Some(name) => (name, false),
                None => (part, true),
            };
            match name {
                "focus" => result.focus = value,
                "report" => result.report = value,
                _ => return NotificationAction::default(),
            }
        }
        result
    }
}

/// When to honor the request (`o`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NotificationOccasion {
    #[default]
    Always,
    Invisible,
    Unfocused,
}

/// What the payload is (`p`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NotificationPayload {
    Alive,
    Body,
    Buttons,
    Close,
    Icon,
    /// Sent as `?`.
    Query,
    #[default]
    Title,
    /// A payload type this parser doesn't know. The command should be ignored.
    Unknown,
}

/// The urgency of the notification (`u`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NotificationUrgency {
    Low,
    #[default]
    Normal,
    High,
}

impl KittyDesktopNotification {
    fn values(&self, key: &'static str) -> impl Iterator<Item = &str> {
        // Allowed value bytes are all ASCII.
        Values::with_allowed(&self.metadata, key, is_value_byte)
            .filter_map(|v| std::str::from_utf8(v).ok())
    }

    fn first(&self, key: &'static str) -> Option<&str> {
        self.values(key).next()
    }

    fn bool(&self, key: &'static str) -> Option<bool> {
        parse_bool(self.first(key)?)
    }

    /// `a`: what to do when the notification is clicked.
    pub fn action(&self) -> NotificationAction {
        self.first("a")
            .map_or_else(Default::default, NotificationAction::parse)
    }

    /// `c`: whether to tell the program when the notification is closed.
    pub fn report_close(&self) -> bool {
        self.bool("c").unwrap_or(false)
    }

    /// `d`: whether the notification is complete and ready to show.
    pub fn done(&self) -> bool {
        self.bool("d").unwrap_or(true)
    }

    /// `e`: whether the payload is base64.
    pub fn encoded(&self) -> bool {
        self.bool("e").unwrap_or(false)
    }

    /// `f`: the name of the application, in base64.
    pub fn application(&self) -> Option<&str> {
        self.first("f")
    }

    /// `g`: identifier for icon data.
    pub fn icon_id(&self) -> Option<&str> {
        self.first("g").filter(|v| is_identifier(v))
    }

    /// `i`: identifier for the notification.
    pub fn id(&self) -> Option<&str> {
        self.first("i").filter(|v| is_identifier(v))
    }

    /// `n`: icon names, in base64. May be repeated.
    pub fn icon_names(&self) -> impl Iterator<Item = &str> {
        self.values("n")
    }

    /// `o`: when to honor the request.
    pub fn occasion(&self) -> NotificationOccasion {
        match self.first("o") {
            Some("invisible") => NotificationOccasion::Invisible,
            Some("unfocused") => NotificationOccasion::Unfocused,
            _ => NotificationOccasion::Always,
        }
    }

    /// `p`: what the payload is.
    pub fn payload_type(&self) -> NotificationPayload {
        match self.first("p") {
            None | Some("title") => NotificationPayload::Title,
            Some("alive") => NotificationPayload::Alive,
            Some("body") => NotificationPayload::Body,
            Some("buttons") => NotificationPayload::Buttons,
            Some("close") => NotificationPayload::Close,
            Some("icon") => NotificationPayload::Icon,
            Some("?") => NotificationPayload::Query,
            Some(_) => NotificationPayload::Unknown,
        }
    }

    /// `s`: the sound to play, in base64, or `system`.
    pub fn sound(&self) -> &str {
        self.first("s").unwrap_or("system")
    }

    /// `t`: notification types, in base64. May be repeated.
    pub fn types(&self) -> impl Iterator<Item = &str> {
        self.values("t")
    }

    /// `u`: the urgency.
    pub fn urgency(&self) -> NotificationUrgency {
        match self.first("u") {
            Some("0") => NotificationUrgency::Low,
            Some("2") => NotificationUrgency::High,
            _ => NotificationUrgency::Normal,
        }
    }

    /// `w`: milliseconds until the notification closes itself. 0 is never, and
    /// -1 leaves it to the terminal.
    pub fn expires_after(&self) -> i32 {
        self.first("w")
            .and_then(parse_signed)
            .filter(|&w: &i32| w >= -1)
            .unwrap_or(-1)
    }
}

fn parse_bool(s: &str) -> Option<bool> {
    match s {
        "0" => Some(false),
        "1" => Some(true),
        _ => None,
    }
}

fn is_identifier_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"-_+.".contains(&b)
}

fn is_identifier(s: &str) -> bool {
    s.bytes().all(is_identifier_byte)
}

/// Bytes allowed in a metadata value. `=` and `?` are not in the
/// specification's list, but base64 padding and `p=?` need them.
fn is_value_byte(b: u8) -> bool {
    is_identifier_byte(b) || b"/,(){}[]*&^%$#@!`~=?".contains(&b)
}

/// Parse OSC 99. Port of `kitty_desktop_notification.zig` `parse`.
pub fn parse(rest: &[u8], terminator: Terminator, log: &Log) -> Option<Command> {
    let data = rest.strip_prefix(b";")?;
    let warn = |message: std::fmt::Arguments<'_>| log.warn("kitty_desktop_notification", message);
    let Some(split) = data.iter().position(|&b| b == b';') else {
        warn(format_args!("missing semicolon before payload"));
        return None;
    };
    let (metadata, payload) = (&data[..split], &data[split + 1..]);

    let encoded = Values::with_allowed(metadata, "e", is_value_byte).next() == Some(b"1");
    let max = if encoded {
        MAX_ENCODED_PAYLOAD_BYTES
    } else {
        MAX_PLAIN_PAYLOAD_BYTES
    };
    if payload.len() > max {
        let size = payload.len();
        warn(format_args!("payload is too large: size={size} max={max}"));
        return None;
    }

    let payload = std::str::from_utf8(payload).ok();
    let Some(payload) = payload.filter(|s| super::is_safe_utf8(s)) else {
        warn(format_args!("payload is not escape code safe UTF-8"));
        return None;
    };
    Some(Command::KittyDesktopNotification(
        KittyDesktopNotification {
            metadata: metadata.to_vec(),
            payload: payload.to_string(),
            terminator,
        },
    ))
}

#[cfg(test)]
mod tests;
