//! OSC 8: hyperlinks. Port of `osc/parsers/hyperlink.zig`.

use crate::log::{Level, Log};
use crate::osc::Command;

/// Parse OSC 8. Port of `hyperlink.zig` `parse`. The id and URI are kept as
/// raw bytes, which need not be UTF-8.
pub fn parse(rest: &[u8], log: &Log) -> Option<Command> {
    // `<key=value:key=value:...>;<uri>`
    let data = rest.strip_prefix(b";")?;
    let sep = data.iter().position(|b| *b == b';')?;
    let (mut options, uri) = (&data[..sep], &data[sep + 1..]);

    let mut id: Option<&[u8]> = None;
    while !options.is_empty() {
        // Zig looks for the end of an option after its first byte. An empty
        // one therefore joins the next, whose key is then unknown.
        let end = options[1..]
            .iter()
            .position(|b| *b == b':')
            .map_or(options.len(), |i| i + 1);
        let option = &options[..end];
        // An option without `=` ends the list.
        let Some(eq) = option.iter().position(|b| *b == b'=') else {
            break;
        };
        let (key, value) = (&option[..eq], &option[eq + 1..]);
        if key != b"id" {
            log.write(Level::Warning, "osc_hyperlink", |m| {
                m.text(format_args!("unknown hyperlink option: '"));
                // Zig has replaced the colon of an empty option by then.
                if let [b':', key @ ..] = key {
                    m.bytes(&[0]);
                    m.bytes(key);
                } else {
                    m.bytes(key);
                }
                m.text(format_args!("'"));
            });
        } else if !value.is_empty() {
            id = Some(value);
        }
        options = options.get(end + 1..).unwrap_or_default();
    }

    match (uri, id) {
        (b"", Some(_)) => None,
        (b"", None) => Some(Command::HyperlinkEnd),
        _ => Some(Command::HyperlinkStart {
            id: id.map(<[u8]>::to_vec),
            uri: uri.to_vec(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::osc;

    fn run(body: &str) -> Option<Command> {
        let mut p = osc::Parser::new();
        for c in body.bytes() {
            p.next(c);
        }
        p.end(Some(0x1b))
    }

    // Zig: hyperlink.zig "OSC 8: hyperlink".
    #[test]
    fn osc_8_hyperlink() {
        assert_eq!(
            run("8;;http://example.com"),
            Some(Command::HyperlinkStart {
                id: None,
                uri: b"http://example.com".to_vec()
            })
        );
    }

    // Zig: hyperlink.zig "OSC 8: hyperlink with id set".
    #[test]
    fn osc_8_hyperlink_with_id_set() {
        assert_eq!(
            run("8;id=foo;http://example.com"),
            Some(Command::HyperlinkStart {
                id: Some(b"foo".to_vec()),
                uri: b"http://example.com".to_vec()
            })
        );
    }

    // Zig: hyperlink.zig "OSC 8: hyperlink with empty id".
    #[test]
    fn osc_8_hyperlink_with_empty_id() {
        assert_eq!(
            run("8;id=;http://example.com"),
            Some(Command::HyperlinkStart {
                id: None,
                uri: b"http://example.com".to_vec()
            })
        );
    }

    // Zig: hyperlink.zig "OSC 8: hyperlink with incomplete key".
    #[test]
    fn osc_8_hyperlink_with_incomplete_key() {
        assert_eq!(
            run("8;id;http://example.com"),
            Some(Command::HyperlinkStart {
                id: None,
                uri: b"http://example.com".to_vec()
            })
        );
    }

    // Zig: hyperlink.zig "OSC 8: hyperlink with empty key".
    #[test]
    fn osc_8_hyperlink_with_empty_key() {
        assert_eq!(
            run("8;=value;http://example.com"),
            Some(Command::HyperlinkStart {
                id: None,
                uri: b"http://example.com".to_vec()
            })
        );
    }

    // Zig: hyperlink.zig "OSC 8: hyperlink with empty key and id".
    #[test]
    fn osc_8_hyperlink_with_empty_key_and_id() {
        assert_eq!(
            run("8;=value:id=foo;http://example.com"),
            Some(Command::HyperlinkStart {
                id: Some(b"foo".to_vec()),
                uri: b"http://example.com".to_vec()
            })
        );
    }

    // Zig: hyperlink.zig "OSC 8: hyperlink with empty uri".
    #[test]
    fn osc_8_hyperlink_with_empty_uri() {
        assert_eq!(run("8;id=foo;"), None);
    }

    // Zig: hyperlink.zig "OSC 8: hyperlink end".
    #[test]
    fn osc_8_hyperlink_end() {
        assert_eq!(run("8;;"), Some(Command::HyperlinkEnd));
    }

    // Zig has no test for this.
    #[test]
    fn osc_8_invalid_utf8_is_kept() {
        let mut p = osc::Parser::new();
        p.next_slice(b"8;id=\xfe;http://\xff/\xc3");
        assert_eq!(
            p.end(Some(0x1b)),
            Some(Command::HyperlinkStart {
                id: Some(b"\xfe".to_vec()),
                uri: b"http://\xff/\xc3".to_vec()
            })
        );
    }

    // Zig has no test for this. An empty option hides the one after it.
    #[test]
    fn osc_8_empty_options() {
        let id = |options: &str| match run(&format!("8;{options};x")) {
            Some(Command::HyperlinkStart { id, .. }) => id,
            other => panic!("{options:?}: {other:?}"),
        };
        for options in ["id=a:", "id=a::", "k=v:id=a", "id=a::id=b", "id=a:k:id=b"] {
            assert_eq!(id(options), Some(b"a".to_vec()), "{options:?}");
        }
        for options in ["", ":", "::", ":id=a", "k=v::id=a"] {
            assert_eq!(id(options), None, "{options:?}");
        }
    }
}
