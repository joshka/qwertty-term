//! OSC 777: rxvt extension (only `notify` is recognized). Port of
//! `osc/parsers/rxvt_extension.zig`.

use crate::log::{Level, Log};
use crate::osc::Command;

/// The scope of log messages from here.
const SCOPE: &str = "osc_rxvt_extension";

/// Parse OSC 777. Port of `rxvt_extension.zig` `parse`.
pub fn parse(rest: &[u8], log: &Log) -> Option<Command> {
    let data = rest.strip_prefix(b";")?;
    let split = data.iter().position(|b| *b == b';')?;
    let (extension, data) = (&data[..split], &data[split + 1..]);
    if extension != b"notify" {
        log.write(Level::Warning, SCOPE, |m| {
            m.text(format_args!("unknown rxvt extension: "));
            m.bytes(extension);
        });
        return None;
    }
    let Some(sep) = data.iter().position(|b| *b == b';') else {
        log.warn(
            SCOPE,
            format_args!("rxvt notify extension is missing the title"),
        );
        return None;
    };
    Some(Command::ShowDesktopNotification {
        title: data[..sep].to_vec(),
        body: data[sep + 1..].to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::osc;

    // Zig: rxvt_extension.zig "OSC: OSC 777 show desktop notification with title".
    #[test]
    fn osc_777_show_desktop_notification_with_title() {
        let mut p = osc::Parser::new();
        for c in "777;notify;Title;Body".bytes() {
            p.next(c);
        }
        assert_eq!(
            p.end(Some(0x1b)),
            Some(Command::ShowDesktopNotification {
                title: b"Title".to_vec(),
                body: b"Body".to_vec(),
            })
        );
    }
}
