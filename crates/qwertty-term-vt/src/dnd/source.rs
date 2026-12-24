//! Outgoing drag state machine (kitty/dnd_drag.zig).
use super::*;
use crate::base64_stream::StreamDecoder;

#[derive(Default, PartialEq)]
enum Phase {
    #[default]
    Idle,
    Building,
    Starting,
    Started,
    Dropped,
}
#[derive(Default)]
struct Part {
    decoder: StreamDecoder,
    data: Vec<u8>,
    present: bool,
    requested: bool,
}
struct Thumbnail {
    format: i32,
    width: u32,
    height: u32,
    opacity: u32,
    part: Part,
}
#[derive(Default)]
pub(super) struct Source {
    pub enabled: bool,
    client: u32,
    image_index: u32,
    offer: Building,
}
#[derive(Default)]
struct Building {
    phase: Phase,
    allowed: u32,
    names: Vec<u8>,
    items: Vec<Part>,
    images: [Option<Thumbnail>; 16],
    present_bytes: usize,
    image_bytes: usize,
}
type Fault = &'static str;
const BAD_DATA: Fault = "EINVAL:error while decoding base64 pre-sent data";
const BAD_IMAGE: Fault = "EINVAL:could not base64 decode drag thumbnail data";
const BAD_ITEM: Fault = "EINVAL:failed to base64 decode drag source item data";

impl Source {
    fn active(&self) -> bool {
        matches!(
            self.offer.phase,
            Phase::Starting | Phase::Started | Phase::Dropped
        )
    }
    fn running(&self) -> bool {
        matches!(self.offer.phase, Phase::Started | Phase::Dropped)
    }
    fn cancel(&mut self, out: &mut Output) {
        if self.active() {
            out.drag_event(DragEvent::Cancel);
        }
        self.offer = Building::default();
    }

    pub fn command(
        &mut self,
        m: Meta,
        p: &[u8],
        continued: bool,
        end: Terminator,
        limits: Limits,
        out: &mut Output,
    ) {
        if let Err(message) = self.apply(m, p, continued, limits, out) {
            reply(
                &mut out.bytes,
                "t=E",
                self.client,
                message.as_bytes(),
                false,
                end,
            );
            self.cancel(out);
        }
    }

    fn apply(
        &mut self,
        m: Meta,
        p: &[u8],
        continued: bool,
        limits: Limits,
        out: &mut Output,
    ) -> Result<(), Fault> {
        match m.kind {
            b'o' => match m.x {
                1 if !self.enabled => {
                    self.enabled = true;
                    out.drag_event(DragEvent::Offers(true));
                }
                2 if self.enabled => {
                    self.cancel(out);
                    self.enabled = false;
                    out.drag_event(DragEvent::Offers(false));
                }
                0 => {
                    // The spelling in errors is part of the wire protocol.
                    if !self.enabled {
                        return Err("EINVAL:cannot add drag source mimes as not offerring drag");
                    }
                    if !continued && self.offer.phase == Phase::Building {
                        self.offer = Building::default();
                    }
                    if self.offer.allowed == 0 {
                        self.offer.allowed = m.op;
                    }
                    if self.offer.allowed == 0 {
                        return Err(
                            "EINVAL:cannot add drag source mimes as allowed operations are not set",
                        );
                    }
                    if self.active() {
                        return Err(
                            "EINVAL:cannot add drag source mimes as drag source is not being built",
                        );
                    }
                    self.client = m.id;
                    let offer = &mut self.offer;
                    offer.phase = Phase::Building;
                    if offer.names.len() + p.len() > MAX_MIMES {
                        return Err("EFBIG:drag source mimes size too large");
                    }
                    offer.names.extend_from_slice(p);
                    if !m.more {
                        offer.items = mimes(&offer.names, b' ').map(|_| Part::default()).collect();
                        offer.present_bytes = 0;
                    }
                }
                _ => {}
            },
            b'p' => self.offer.present(m, p, limits)?,
            b'P' if m.x >= 0 => {
                self.image_index = m.x as u32;
                if self.offer.phase == Phase::Started {
                    out.drag_event(DragEvent::Image(Some(self.image_index)));
                }
            }
            b'P' => out.drag_event(DragEvent::Start(
                self.offer.start(self.image_index, limits)?,
            )),
            b'E' if m.y == -1 => self.cancel(out),
            b'e' | b'E' => {
                if !self.running() {
                    return Err(
                        "EINVAL:cannot process drag source item data as drag has not been started",
                    );
                }
                let item = self.offer.items.get_mut(m.y as usize).ok_or(
                    "EINVAL:cannot process drag source item data as item index is out of bounds",
                )?;
                // Delivery drains every decoded byte immediately, leaving only the
                // partial base64 group in this item between commands.
                let mut bytes = Vec::new();
                let status = if m.kind == b'E' {
                    Status::Failed
                } else if !m.more && p.is_empty() {
                    item.decoder
                        .finish_unpadded(&mut bytes)
                        .map_err(|_| BAD_ITEM)?;
                    Status::Complete
                } else {
                    if item.decoder.max_len(p.len()) > limits.buffered_bytes {
                        return Err("EFBIG:too much drag source item data");
                    }
                    item.decoder.feed(p, &mut bytes).map_err(|_| BAD_ITEM)?;
                    Status::Pending
                };
                if status != Status::Pending {
                    *item = Part::default();
                }
                if status != Status::Pending || !bytes.is_empty() {
                    out.drag_event(DragEvent::Data {
                        index: m.y as u32,
                        bytes,
                        status,
                    });
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub fn input(&mut self, input: DragInput, out: &mut Output) -> Result<(), InputError> {
        if !self.enabled {
            return Err(InputError::Inactive);
        }
        let header = match input {
            DragInput::Gesture(p) => format!(
                "t=o:x={}:y={}:X={}:Y={}",
                p.cell_x, p.cell_y, p.pixel_x, p.pixel_y
            ),
            DragInput::StartResult(result) => {
                if self.offer.phase != Phase::Starting {
                    return Err(InputError::Rejected);
                }
                let msg = match result {
                    StartResult::Started => "OK",
                    StartResult::Denied => {
                        "EPERM:permission to start drag denied, this can happen if the user has already released the drag or if the mouse has moved out of the window"
                    }
                    StartResult::Failed => "EIO:failed to start drag in OS",
                };
                if result == StartResult::Started {
                    self.offer.phase = Phase::Started;
                } else {
                    self.offer = Building::default();
                }
                reply(
                    &mut out.bytes,
                    "t=E",
                    self.client,
                    msg.as_bytes(),
                    false,
                    Terminator::St,
                );
                return Ok(());
            }
            DragInput::RequestData(i) => {
                if !self.running() {
                    return Err(InputError::Inactive);
                }
                let item = self
                    .offer
                    .items
                    .get_mut(i as usize)
                    .ok_or(InputError::Inactive)?;
                if item.requested {
                    return Ok(());
                }
                *item = Part {
                    requested: true,
                    ..Default::default()
                };
                format!("t=e:x=5:y={i}")
            }
            _ if !self.running() => return Ok(()),
            DragInput::Accepted(Some(i)) => format!("t=e:x=1:y={i}"),
            DragInput::Accepted(None) => "t=e:x=1".into(),
            DragInput::Operation(op) => {
                format!("t=e:x=2:o={}", if op == Operation::Move { 2 } else { 1 })
            }
            DragInput::Dropped => {
                self.offer.phase = Phase::Dropped;
                "t=e:x=3".into()
            }
            DragInput::Finished(cancelled) => {
                self.offer = Building::default();
                format!("t=e:x=4:y={}", u8::from(cancelled))
            }
        };
        reply(
            &mut out.bytes,
            &header,
            self.client,
            &[],
            false,
            Terminator::St,
        );
        Ok(())
    }
}

impl Building {
    fn present(&mut self, m: Meta, p: &[u8], limits: Limits) -> Result<(), Fault> {
        if m.x < 0 {
            if self.phase != Phase::Building {
                return Err(
                    "EINVAL:cannot add drag thumbnail as drag source not currently being built",
                );
            }
            let n = m.x.unsigned_abs() as usize;
            if n + 1 >= self.images.len() {
                return Err("EFBIG:too many drag thumbnails");
            }
            self.image_bytes += p.len();
            if self.image_bytes > limits.present_bytes {
                return Err("EFBIG:drag thumbnails too large");
            }
            if self.images[n].is_none() {
                if !matches!(m.y, 0 | 24 | 32 | 100) {
                    return Err("EINVAL:unknown drag thumbnail format");
                }
                if m.y != 0 && (m.px < 1 || m.py < 1) {
                    return Err("EINVAL:invalid drag thumbnail image dimensions");
                }
                self.images[n] = Some(Thumbnail {
                    format: m.y,
                    width: m.px.max(0) as u32,
                    height: m.py.max(0) as u32,
                    opacity: m.op,
                    part: Part::default(),
                });
            }
            let part = &mut self.images[n].as_mut().unwrap().part;
            return part.decoder.feed(p, &mut part.data).map_err(|_| BAD_IMAGE);
        }
        let item = self
            .items
            .get_mut(m.x as usize)
            .ok_or("EINVAL:pre-sent data item idx too large")?;
        if self.phase != Phase::Building {
            return Err("EINVAL:drag source not being currently built, cannot add pre-sent data");
        }
        self.present_bytes += p.len();
        if self.present_bytes > limits.present_bytes {
            return Err("EFBIG:too much pre-sent data");
        }
        item.decoder.feed(p, &mut item.data).map_err(|_| BAD_DATA)?;
        item.present = true;
        Ok(())
    }

    fn start(&mut self, index: u32, limits: Limits) -> Result<Offer, Fault> {
        if self.phase != Phase::Building {
            return Err("EINVAL:cannot start drag as drag source is not being built");
        }
        for item in &mut self.items {
            item.decoder
                .finish_unpadded(&mut item.data)
                .map_err(|_| BAD_DATA)?;
        }
        for img in self.images.iter_mut().flatten() {
            img.part
                .decoder
                .finish_unpadded(&mut img.part.data)
                .map_err(|_| BAD_IMAGE)?;
        }
        let mut images = Vec::new();
        let mut total = 0usize;
        for img in std::mem::take(&mut self.images).into_iter().flatten() {
            let Thumbnail {
                width,
                height,
                opacity,
                format,
                part,
            } = img;
            let mut data = part.data;
            if data.is_empty() {
                continue;
            }
            let pixels = u64::from(width) * u64::from(height);
            let format = match format {
                24 => {
                    if data.len() as u64 != pixels * 3 {
                        return Err("EINVAL:drag thumbnail RGB data not correct size");
                    }
                    data = data
                        .chunks_exact(3)
                        .flat_map(|c| [c[0], c[1], c[2], 255])
                        .collect();
                    ImageFormat::Rgba
                }
                32 => {
                    if data.len() as u64 != pixels * 4 {
                        return Err("EINVAL:drag thumbnail size incorrect");
                    }
                    ImageFormat::Rgba
                }
                100 => ImageFormat::Png,
                _ => ImageFormat::Text,
            };
            total += data.len();
            if total > limits.present_bytes.saturating_mul(2) {
                return Err("EFBIG:too large a drag thumbnail");
            }
            images.push(Image {
                width,
                height,
                opacity,
                format,
                data,
            });
        }
        self.phase = Phase::Starting;
        let items = mimes(&self.names, b' ')
            .zip(&mut self.items)
            .map(|(mime, part)| {
                let part = std::mem::take(part);
                Item {
                    mime: mime.to_vec(),
                    pre_sent: part.present.then_some(part.data),
                }
            })
            .collect();
        let operations = Operations {
            copy: self.allowed & 1 != 0,
            r#move: self.allowed & 2 != 0,
        };
        let image = ((index as usize) < images.len()).then_some(index);
        Ok(Offer {
            items,
            images,
            image,
            operations,
        })
    }
}
