//! Glyph replies, including APC framing (apc/glyph/response.zig).
use std::fmt::{self, Write};

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Formats {
    pub glyf: bool,
    pub colrv0: bool,
    pub colrv1: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Coverage {
    pub system: bool,
    pub glossary: bool,
}

impl Coverage {
    pub fn parse(value: &str) -> Self {
        let mut status = Self::default();
        for name in value.split(',') {
            match name {
                "system" => status.system = true,
                "glossary" => status.glossary = true,
                _ => {}
            }
        }
        status
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    OutOfNamespace,
    CompositeUnsupported,
    HintingUnsupported,
    MalformedPayload,
    PayloadTooLarge,
    Other(&'static str),
}

impl Reason {
    pub fn name(self) -> &'static str {
        match self {
            Self::OutOfNamespace => "out_of_namespace",
            Self::CompositeUnsupported => "composite_unsupported",
            Self::HintingUnsupported => "hinting_unsupported",
            Self::MalformedPayload => "malformed_payload",
            Self::PayloadTooLarge => "payload_too_large",
            Self::Other(value) => value,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Response {
    Support(Formats),
    Query {
        cp: u32,
        status: Coverage,
    },
    Register {
        cp: u32,
        status: u8,
        reason: Option<Reason>,
    },
    Clear {
        status: u8,
        reason: Option<Reason>,
    },
}

fn names(f: &mut fmt::Formatter<'_>, fields: &[(bool, &str)]) -> fmt::Result {
    let mut comma = false;
    for &(present, name) in fields {
        if present {
            if comma {
                f.write_char(',')?;
            }
            f.write_str(name)?;
            comma = true;
        }
    }
    Ok(())
}

impl fmt::Display for Response {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("\x1b_25a1;")?;
        match self {
            Self::Support(fmt) => {
                f.write_str("s;fmt=")?;
                names(
                    f,
                    &[
                        (fmt.glyf, "glyf"),
                        (fmt.colrv0, "colrv0"),
                        (fmt.colrv1, "colrv1"),
                    ],
                )?;
            }
            Self::Query { cp, status } => {
                write!(f, "q;cp={cp:x};status=")?;
                names(
                    f,
                    &[(status.system, "system"), (status.glossary, "glossary")],
                )?;
            }
            Self::Register { status, reason, .. } | Self::Clear { status, reason } => {
                if let Self::Register { cp, .. } = self {
                    write!(f, "r;cp={cp:x}")?;
                } else {
                    f.write_char('c')?;
                }
                write!(f, ";status={status}")?;
                if let Some(reason) = reason {
                    write!(f, ";reason={}", reason.name())?;
                }
            }
        }
        f.write_str("\x1b\\")
    }
}
