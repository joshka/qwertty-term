//! Drop target and ordered request queue (kitty/dnd_drop.zig).
use super::*;

const MAX_REQUESTS: usize = 128;
#[derive(Default)]
pub(super) struct Target {
    pub registered: bool,
    client: u32,
    registration: Vec<u8>,
    next_id: u32,
    session: Session,
}
#[derive(Default)]
struct Session {
    hovered: bool,
    dropped: bool,
    offered: Vec<Vec<u8>>,
    accepted: Option<Operation>,
    accepting: bool,
    accepted_mimes: Vec<u8>,
    queue: VecDeque<(Meta, Terminator)>,
    serving: Option<u32>,
}

fn error(out: &mut Output, m: Meta, id: u32, end: Terminator, msg: &str) {
    let mut header = String::from("t=R");
    if m.x != 0 {
        header += &format!(":x={}", m.x);
    }
    if m.py != 0 {
        header += &format!(":Y={}", m.py);
    } else if m.y != 0 {
        header += &format!(":y={}", m.y);
    }
    reply(&mut out.bytes, &header, id, msg.as_bytes(), false, end);
}
impl Target {
    pub fn command(
        &mut self,
        m: Meta,
        p: &[u8],
        continued: bool,
        end: Terminator,
        out: &mut Output,
    ) {
        let s = &mut self.session;
        match m.kind {
            b'a' if m.x != 1 => {
                self.registered = true;
                self.client = m.id;
                if !continued {
                    self.registration.clear();
                }
                if self.registration.len() + p.len() > MAX_MIMES {
                    return;
                }
                self.registration.extend_from_slice(p);
                if !m.more {
                    out.drop_event(DropEvent::Registration {
                        accepting: true,
                        mimes: mimes(&self.registration, b' ')
                            .map(<[u8]>::to_vec)
                            .collect(),
                    });
                }
            }
            b'A' if self.registered => {
                if s.dropped {
                    out.drop_event(DropEvent::Concluded(Operation::None));
                }
                *self = Self::default();
                out.drop_event(DropEvent::Registration {
                    accepting: false,
                    mimes: vec![],
                });
            }
            b'm' if self.registered => {
                if !s.accepting {
                    s.accepted_mimes.clear();
                    s.accepted = Some(m.op.into());
                    s.accepting = true;
                }
                if s.accepted_mimes.len() + p.len() > MAX_MIMES {
                    return;
                }
                s.accepted_mimes.extend_from_slice(p);
                if !m.more {
                    s.accepting = false;
                    s.accepted_mimes
                        .iter_mut()
                        .filter(|b| **b == b' ')
                        .for_each(|b| *b = 0);
                    out.drop_event(DropEvent::Acceptance {
                        operation: s.accepted.unwrap(),
                        mimes: mimes(&s.accepted_mimes, 0).map(<[u8]>::to_vec).collect(),
                    });
                }
            }
            b'r' if m.x == 0 && m.y == 0 && m.py == 0 => {
                if s.dropped {
                    out.drop_event(DropEvent::Concluded(m.op.into()));
                }
                *s = Session::default();
            }
            b'r' if !s.dropped => error(
                out,
                m,
                self.client,
                end,
                "EPERM:drop data can only be requested after a drop",
            ),
            b'r' if s.queue.len() >= MAX_REQUESTS => {
                error(
                    out,
                    m,
                    self.client,
                    end,
                    "EMFILE:too many drop data requests",
                );
                out.drop_event(DropEvent::Concluded(if s.accepting {
                    Operation::None
                } else {
                    s.accepted.unwrap_or_default()
                }));
                *s = Session::default();
            }
            b'r' => {
                s.queue.push_back((m, end));
                if s.serving.is_none() {
                    self.advance(out);
                }
            }
            _ => {}
        }
    }

    // Only a host-confirmed drop authorizes a request. A program can name an
    // offered MIME index, never a file, URI, directory or arbitrary host type.
    fn advance(&mut self, out: &mut Output) {
        let s = &mut self.session;
        while let Some(&(m, end)) = s.queue.front() {
            if m.py != 0 || m.y != 0 {
                error(
                    out,
                    m,
                    self.client,
                    end,
                    "EINVAL:remote drop data is not supported",
                );
            } else if m.x > 0 && (m.x as usize) <= s.offered.len() {
                let index = (m.x - 1) as usize;
                self.next_id = self.next_id.wrapping_add(1).max(1);
                s.serving = Some(self.next_id);
                out.drop_event(DropEvent::DataRequest {
                    id: self.next_id,
                    mime_index: index as u32,
                    mime: s.offered[index].clone(),
                });
                return;
            } else {
                error(
                    out,
                    m,
                    self.client,
                    end,
                    "ENOENT:drop data request index out of bounds",
                );
            }
            s.queue.pop_front();
        }
    }

    pub fn input(&mut self, input: DropInput, out: &mut Output) -> Result<(), InputError> {
        if !self.registered {
            return Err(InputError::Inactive);
        }
        let s = &mut self.session;
        let drop = matches!(input, DropInput::Drop(_));
        match input {
            DropInput::Move(ev) | DropInput::Drop(ev) => {
                if !s.hovered {
                    if s.dropped {
                        out.drop_event(DropEvent::Concluded(Operation::None));
                    }
                    *s = Session::default();
                }
                s.hovered = !drop;
                s.dropped = drop;
                s.offered = ev.mimes;
                let mut payload = Vec::new();
                for mime in &s.offered {
                    payload.extend_from_slice(mime);
                    payload.push(b' ');
                }
                let kind = if drop { 'M' } else { 'm' };
                let pos = ev.position;
                let ops = u8::from(ev.operations.copy) + 2 * u8::from(ev.operations.r#move);
                reply(
                    &mut out.bytes,
                    &format!(
                        "t={kind}:x={}:y={}:X={}:Y={}:o={ops}",
                        pos.cell_x, pos.cell_y, pos.pixel_x, pos.pixel_y
                    ),
                    self.client,
                    &payload,
                    false,
                    Terminator::St,
                );
            }
            DropInput::Leave => {
                if s.hovered {
                    s.hovered = false;
                    s.offered.clear();
                    reply(
                        &mut out.bytes,
                        "t=m:x=-1:y=-1",
                        self.client,
                        &[],
                        false,
                        Terminator::St,
                    );
                }
            }
            DropInput::Data { id, .. } | DropInput::End(id) | DropInput::Fail { id, .. } => {
                if s.serving != Some(id) {
                    return Err(InputError::Rejected);
                }
                let (m, end) = s.queue[0];
                let header = format!("t=r:x={}", m.x);
                match input {
                    DropInput::Data { bytes, .. } => {
                        if !bytes.is_empty() {
                            reply(&mut out.bytes, &header, self.client, &bytes, true, end);
                        }
                        return Ok(());
                    }
                    DropInput::End(_) => {
                        reply(&mut out.bytes, &header, self.client, &[], true, end)
                    }
                    DropInput::Fail { reason, .. } => {
                        let code = match reason {
                            DropError::Io => "EIO",
                            DropError::NotFound => "ENOENT",
                            DropError::Denied => "EPERM",
                            DropError::TooLarge => "EFBIG",
                            DropError::OutOfMemory => "ENOMEM",
                        };
                        error(
                            out,
                            m,
                            self.client,
                            end,
                            &format!("{code}:drop data request failed to read data"),
                        );
                    }
                    _ => unreachable!(),
                }
                s.queue.pop_front();
                s.serving = None;
                self.advance(out);
            }
        }
        Ok(())
    }
}
