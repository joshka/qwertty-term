//! OSC 777: rxvt extension (only `notify` is recognized). Port of
//! `osc/parsers/rxvt_extension.zig`.

use crate::osc::Command;

/// Parse OSC 777. Port of `rxvt_extension.zig` `parse`.
pub fn parse(rest: &[u8]) -> Option<Command> {
    let data = rest.strip_prefix(b";")?.strip_prefix(b"notify;")?;
    let sep = data.iter().position(|b| *b == b';')?;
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
