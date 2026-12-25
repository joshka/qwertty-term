//! A write in progress: data and aliases that arrive over several packets.
//!
//! Port of `kitty/clipboard_write.zig` at `vt-1.1.0`.

use super::{MAX_MIME_LEN, Metadata, decode_text, mime_types};
use crate::base64_stream::StreamDecoder;
use crate::clipboard::Content;
use crate::log::{Level, Log};
use crate::osc::ClipboardStatus;

/// The scope of log messages from here.
const SCOPE: &str = "kitty_clipboard";

/// The most decoded bytes in one write, unless the embedder sets a limit.
pub(crate) const MAX_WRITE_SIZE: usize = 64 * 1024 * 1024;
const MAX_MIMES: usize = 64;
const MAX_ALIASES: usize = 64;

/// Why a write failed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WriteError {
    TooLarge,
    Invalid,
}

impl WriteError {
    pub(crate) fn status(self) -> ClipboardStatus {
        match self {
            WriteError::TooLarge => ClipboardStatus::Efbig,
            WriteError::Invalid => ClipboardStatus::Einval,
        }
    }
}

/// One write, from its `type=write` packet on. It has no `Debug`, because it
/// holds clipboard contents.
pub(crate) struct WriteState {
    /// From the packet that began the write.
    pub(crate) meta: Metadata,
    max_size: usize,
    /// All decoded data. Entries refer to parts of it.
    spool: Vec<u8>,
    entries: Vec<Entry>,
    aliases: Vec<Alias>,
    /// The entry that is receiving data.
    current: Option<usize>,
    decoder: StreamDecoder,
    log: Log,
}

struct Entry {
    mime: String,
    start: usize,
    end: usize,
}

struct Alias {
    name: String,
    target: String,
}

impl WriteState {
    pub(crate) fn new(meta: Metadata, max_size: usize, log: Log) -> Self {
        Self {
            meta,
            max_size,
            spool: Vec::new(),
            entries: Vec::new(),
            aliases: Vec::new(),
            current: None,
            decoder: StreamDecoder::default(),
            log,
        }
    }

    /// Add data for a MIME type. The payloads for one type form one base64
    /// stream, split anywhere. After an error the write has to be dropped.
    pub(crate) fn data(&mut self, mime: &str, payload: &str) -> Result<(), WriteError> {
        if self.current.is_none_or(|i| self.entries[i].mime != mime) {
            self.finish_current()?;
            let start = self.spool.len();
            // A type that comes back later starts over.
            if let Some(i) = self.entries.iter().position(|e| e.mime == mime) {
                (self.entries[i].start, self.entries[i].end) = (start, start);
                self.current = Some(i);
            } else if self.entries.len() < MAX_MIMES {
                self.entries.push(Entry {
                    mime: mime.to_owned(),
                    start,
                    end: start,
                });
                self.current = Some(self.entries.len() - 1);
            } else {
                self.log.write(Level::Warning, SCOPE, |m| {
                    m.text(format_args!(
                        "clipboard write has too many MIME types, ignoring mime={mime}"
                    ));
                });
                return Ok(());
            }
        }
        self.decoder
            .feed(payload.as_bytes(), &mut self.spool)
            .map_err(|_| WriteError::Invalid)?;
        if self.spool.len() > self.max_size {
            return Err(WriteError::TooLarge);
        }
        Ok(())
    }

    /// End the data of the current entry, which must have been padded.
    fn finish_current(&mut self) -> Result<(), WriteError> {
        if let Some(i) = self.current.take() {
            self.decoder.finish().map_err(|_| WriteError::Invalid)?;
            self.entries[i].end = self.spool.len();
        }
        Ok(())
    }

    /// Offer the data of `target` under the names in the payload too.
    pub(crate) fn alias(&mut self, target: &str, payload: &str) -> Result<(), WriteError> {
        let names = decode_text(payload).ok_or(WriteError::Invalid)?;
        for name in mime_types(&names).filter(|name| name.len() <= MAX_MIME_LEN) {
            if let Some(alias) = self.aliases.iter_mut().find(|a| a.name == name) {
                alias.target = target.to_owned();
            } else if self.aliases.len() < MAX_ALIASES {
                self.aliases.push(Alias {
                    name: name.to_owned(),
                    target: target.to_owned(),
                });
            } else {
                self.log.warn(
                    SCOPE,
                    format_args!("clipboard write has too many aliases, ignoring"),
                );
                return Ok(());
            }
        }
        Ok(())
    }

    /// End the write and return each representation, in the order they came,
    /// followed by the aliases. An alias can refer to an earlier one, replaces
    /// a type with the same name, and is dropped if its target has no data.
    pub(crate) fn commit(&mut self) -> Result<Vec<Content<'_>>, WriteError> {
        self.finish_current()?;
        Ok(self.contents())
    }

    /// The bytes of data in all [`contents`](Self::contents), or the bytes held
    /// if that is more: data that was sent again is still there.
    pub(crate) fn expanded_len(&self) -> usize {
        self.contents()
            .iter()
            .fold(0usize, |len, content| {
                len.saturating_add(content.data.len())
            })
            .max(self.spool.len())
    }

    /// What [`commit`](Self::commit) returned. Only valid after it.
    pub(crate) fn contents(&self) -> Vec<Content<'_>> {
        let mut contents: Vec<_> = self
            .entries
            .iter()
            .map(|entry| Content {
                mime: entry.mime.as_bytes(),
                data: &self.spool[entry.start..entry.end],
            })
            .collect();
        for alias in &self.aliases {
            let (name, target) = (alias.name.as_bytes(), alias.target.as_bytes());
            let Some(data) = contents.iter().find(|c| c.mime == target).map(|c| c.data) else {
                continue;
            };
            match contents.iter_mut().find(|c| c.mime == name) {
                Some(content) => content.data = data,
                None => contents.push(Content { mime: name, data }),
            }
        }
        contents
    }
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;

    use super::WriteError::{Invalid, TooLarge};
    use super::*;

    const TEXT: &str = "text/plain";

    fn write(max_size: usize) -> WriteState {
        WriteState::new(
            Metadata::parse("type=write").unwrap(),
            max_size,
            Log::default(),
        )
    }

    /// Feed (type, base64) chunks and commit.
    fn commit(
        max_size: usize,
        chunks: &[(&str, &str)],
    ) -> Result<Vec<(String, Vec<u8>)>, WriteError> {
        let mut state = write(max_size);
        for (mime, payload) in chunks {
            state.data(mime, payload)?;
        }
        committed(&mut state)
    }

    fn committed(state: &mut WriteState) -> Result<Vec<(String, Vec<u8>)>, WriteError> {
        let owned = |c: Content<'_>| (String::from_utf8(c.mime.to_vec()).unwrap(), c.data.to_vec());
        Ok(state.commit()?.into_iter().map(owned).collect())
    }

    fn content(mime: &str, data: &[u8]) -> (String, Vec<u8>) {
        (mime.to_owned(), data.to_vec())
    }

    // Zig: "write: basic transaction", "... chunked data accumulates",
    // "... independently padded chunks accumulate".
    #[test]
    fn padded_chunks_accumulate() {
        assert_eq!(
            commit(100, &[(TEXT, "SGVsbG8="), (TEXT, "V29ybGQ=")]).unwrap(),
            [content(TEXT, b"HelloWorld")]
        );
        assert_eq!(commit(100, &[]).unwrap(), []);
    }

    // Zig: "write: multiple mimes in order", "... reused mime overwrites".
    #[test]
    fn types_keep_their_order_and_start_over_when_reused() {
        let html = "text/html";
        assert_eq!(
            commit(100, &[(TEXT, "YQ=="), (html, "Yg==")]).unwrap(),
            [content(TEXT, b"a"), content(html, b"b")]
        );
        assert_eq!(
            commit(100, &[(TEXT, "YQ=="), (html, "Yg=="), (TEXT, "Yw==")]).unwrap(),
            [content(TEXT, b"c"), content(html, b"b")]
        );
    }

    // Zig: "write: invalid base64 chunk aborts the transaction", "... data
    // after padding within one chunk aborts".
    #[test]
    fn invalid_base64_fails() {
        for payload in [
            "!!!",
            "SGVs!!!bG8=",
            "\nZGF0YSB3aXRoIGEgbmV3bGluZQ==",
            "Z29vZA==bW9yZQ==",
        ] {
            assert_eq!(write(100).data(TEXT, payload), Err(Invalid), "{payload:?}");
            let chunks = [(TEXT, "Z29vZA=="), (TEXT, payload)];
            assert_eq!(commit(100, &chunks), Err(Invalid), "{payload:?}");
        }
    }

    // Zig: "write: chunks split one base64 stream at arbitrary boundaries".
    #[test]
    fn chunks_split_anywhere() {
        let encoded = "c29tZSBkYXRh";
        for size in 1..=encoded.len() {
            let mut state = write(100);
            for chunk in encoded.as_bytes().chunks(size) {
                state
                    .data(TEXT, std::str::from_utf8(chunk).unwrap())
                    .unwrap();
            }
            assert_eq!(
                committed(&mut state).unwrap(),
                [content(TEXT, b"some data")]
            );
        }
    }

    // Zig: "write: incorrectly padded stream aborts at commit", "... at MIME
    // switch".
    #[test]
    fn missing_padding_fails_at_the_end_of_a_type() {
        let mut state = write(100);
        state.data(TEXT, "SGVsbG8").unwrap();
        assert_eq!(state.commit(), Err(Invalid));
        let mut state = write(100);
        state.data(TEXT, "SGVsbG8").unwrap();
        assert_eq!(state.data("text/html", "PGI+aGk8L2I+"), Err(Invalid));
    }

    // Zig: "write: aliases resolve at commit", "... alias without data target
    // is dropped", "... alias payload must be valid utf8".
    #[test]
    fn aliases() {
        let mut state = write(100);
        state.data(TEXT, "R2hvc3R0eQ==").unwrap();
        state.data("text/html", "Yg==").unwrap();
        state.alias(TEXT, "VEVYVCBVVEY4X1NUUklORw==").unwrap();
        let encode = |names: &str| STANDARD.encode(names);
        // An alias of an alias, a type that is replaced, and a missing target.
        state.alias("TEXT", &encode("chained text/html")).unwrap();
        state.alias("missing", &encode("dropped")).unwrap();
        state
            .alias(TEXT, &encode(&"x".repeat(MAX_MIME_LEN + 1)))
            .unwrap();
        assert_eq!(
            committed(&mut state).unwrap(),
            [TEXT, "text/html", "TEXT", "UTF8_STRING", "chained"].map(|m| content(m, b"Ghostty"))
        );
        assert_eq!(write(100).alias(TEXT, "/w=="), Err(Invalid));
        assert_eq!(write(100).alias(TEXT, "YQ"), Err(Invalid));
    }

    // Zig: "write: repeated alias updates do not grow memory".
    #[test]
    fn number_of_types_and_aliases_is_bounded() {
        let mut state = write(1000);
        for i in 0..MAX_MIMES + 5 {
            state.data(&format!("a/{i}"), "YQ==").unwrap();
        }
        for i in 0..MAX_ALIASES + 5 {
            state
                .alias("a/0", &STANDARD.encode(format!("b/{i}")))
                .unwrap();
        }
        assert_eq!(state.commit().unwrap().len(), MAX_MIMES + MAX_ALIASES);
        // The data of an ignored type isn't kept.
        assert_eq!(state.spool.len(), MAX_MIMES);

        let mut state = write(0);
        state.alias("a/0", "YQ==").unwrap();
        state.alias("a/1", "YQ==").unwrap();
        assert_eq!(state.aliases.len(), 1);
        assert_eq!(state.aliases[0].target, "a/1");
    }

    // Zig: "write: text over limit rejects transaction", "... text crossing
    // limit across chunks", "... data exactly at limit is accepted", "...
    // non-text ..." (both), "... total data across MIME types is limited".
    #[test]
    fn total_size_is_limited() {
        let (hello, world, png) = ("SGVsbG8=", "V29ybGQ=", "image/png");
        assert_eq!(
            commit(5, &[(TEXT, hello)]).unwrap(),
            [content(TEXT, b"Hello")]
        );
        assert_eq!(
            commit(8, &[(png, "iVBORw==")]).unwrap(),
            [content(png, b"\x89PNG")]
        );
        for mime in [TEXT, png] {
            assert_eq!(commit(8, &[(mime, "SGVsbG9Xb3JsZA==")]), Err(TooLarge));
            assert_eq!(commit(8, &[(TEXT, hello), (mime, world)]), Err(TooLarge));
        }
    }
}
