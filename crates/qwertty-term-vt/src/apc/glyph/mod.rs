//! Session-local glyph registrations (vt-1.1.0, apc/glyph.zig).
//!
//! Applications submit simple TrueType outlines for private-use codepoints.
//! The terminal owns the outlines across screen switches. Font lookup and
//! rasterization are left to the embedder.

mod outline;
mod request;
mod response;

pub use outline::{Outline, Point};
pub use request::{Clear, Registration, Request};
pub use response::{Coverage, Formats, Reason, Response};
use std::collections::{HashMap, VecDeque};

const MAX_ENTRIES: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Size {
    None,
    Cover,
    Stretch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Start,
    Center,
    End,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub units_per_em: u32,
    pub advance_width: u32,
    pub line_height: u32,
    pub width: u8,
    pub size: Size,
    pub horizontal: Align,
    pub vertical: Align,
    /// Fractional insets in top, right, bottom, left order.
    pub padding: [f64; 4],
    pub outline: Outline,
}

#[derive(Debug, Default)]
pub struct Glossary {
    entries: HashMap<u32, Entry>,
    order: VecDeque<u32>,
    generation: u64,
}

fn private_use(cp: u32) -> Result<(), Reason> {
    match cp {
        0xe000..=0xf8ff | 0xf0000..=0xffffd | 0x100000..=0x10fffd => Ok(()),
        _ => Err(Reason::OutOfNamespace),
    }
}

impl Glossary {
    pub fn get(&self, cp: u32) -> Option<&Entry> {
        self.entries.get(&cp)
    }

    /// Pair this key with the terminal identity. It changes on successful writes, including
    /// replacements, resets and explicit clears even if the slot was empty.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub(crate) fn clear(&mut self) {
        *self = Self {
            generation: self.generation.wrapping_add(1),
            ..Self::default()
        };
    }

    fn register(&mut self, cp: u32, entry: Entry) -> Result<(), Reason> {
        private_use(cp)?;
        if self.entries.insert(cp, entry).is_some() {
            self.order.retain(|&key| key != cp);
        } else if self.order.len() == MAX_ENTRIES {
            let oldest = self.order.pop_front().expect("full glossary");
            self.entries.remove(&oldest);
        }
        self.order.push_back(cp);
        self.generation = self.generation.wrapping_add(1);
        Ok(())
    }

    fn delete(&mut self, clear: &Clear) -> Result<(), Reason> {
        match *clear {
            Clear::Invalid => return Err(Reason::MalformedPayload),
            Clear::All => self.clear(),
            Clear::One(cp) => {
                private_use(cp)?;
                self.entries.remove(&cp);
                self.order.retain(|&key| key != cp);
                self.generation = self.generation.wrapping_add(1);
            }
        }
        Ok(())
    }

    pub(crate) fn execute(&mut self, request: &Request) -> Option<Response> {
        Some(match request {
            Request::Support => Response::Support(Formats {
                glyf: true,
                ..Formats::default()
            }),
            Request::Query(cp) => {
                let cp = (*cp)?;
                Response::Query {
                    cp,
                    status: Coverage {
                        system: false,
                        glossary: self.entries.contains_key(&cp),
                    },
                }
            }
            Request::Register(reg) => {
                let cp = reg.cp();
                // As in execute.zig, malformed data takes precedence over a
                // namespace error when the codepoint parsed successfully.
                let result = cp
                    .ok_or(Reason::MalformedPayload)
                    .and_then(|cp| self.register(cp, reg.entry()?));
                if !reg.should_reply(result.is_err()) {
                    return None;
                }
                Response::Register {
                    cp: cp.unwrap_or(0),
                    status: u8::from(result.is_err()),
                    reason: result.err(),
                }
            }
            Request::Clear(clear) => {
                let result = self.delete(clear);
                Response::Clear {
                    status: u8::from(result.is_err()),
                    reason: result.err(),
                }
            }
        })
    }
}

#[cfg(test)]
mod tests;
