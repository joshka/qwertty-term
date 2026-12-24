//! OSC 72 callback delivery. A host may answer a request from its callback.
use super::{EffectKind, TerminalHandler};
use crate::dnd::{DragInput, DropInput, Event, InputError, Output, State};
use crate::osc::KittyDndProtocol;

impl TerminalHandler {
    pub(super) fn handle_dnd(&mut self, cmd: &KittyDndProtocol) {
        let drop = self.supports(EffectKind::Drop);
        let drag = self.supports(EffectKind::Drag);
        if !drop && !drag {
            return;
        }
        let out = State::command(
            &mut self.terminal.dnd,
            cmd,
            drop,
            drag,
            self.terminal.dnd_limits,
        );
        self.deliver_dnd(out);
    }

    /// Send a native drop event or serve the current request. An inactive
    /// target lets the host fall back to ordinary paste. The next data request
    /// or the conclusion of a displaced drop arrives via Effects::drop_event.
    /// Calls inside callbacks update state immediately. Their output is delivered
    /// in order once the callback returns.
    pub fn drop_input(&mut self, input: DropInput) -> Result<(), InputError> {
        let out = self
            .terminal
            .dnd
            .as_mut()
            .ok_or(InputError::Inactive)?
            .drop_input(input)?;
        self.deliver_dnd(out);
        Ok(())
    }
    /// Send a native drag gesture, respond to a start offer or request item data.
    /// As with drop_input, nested replies wait for the current callback to return.
    pub fn drag_input(&mut self, input: DragInput) -> Result<(), InputError> {
        let out = self
            .terminal
            .dnd
            .as_mut()
            .ok_or(InputError::Inactive)?
            .drag_input(input)?;
        self.deliver_dnd(out);
        Ok(())
    }
    fn deliver_dnd(&mut self, out: Output) {
        // with_effects temporarily takes the callback object. Defer nested
        // writes until it is back, without borrowing the callback twice.
        if let Some(queue) = &mut self.dnd_events {
            queue.extend(out.finish());
            return;
        }
        self.dnd_events = Some(out.finish());
        self.drain_dnd();
    }

    pub(super) fn drain_dnd(&mut self) {
        // Events own their payloads. The only paired notifications are
        // cancellation followed by disabling offers or registration.
        while let Some(event) = self.dnd_events.as_mut().and_then(|q| q.pop_front()) {
            match event {
                Event::Write(bytes) => self.write_pty(&bytes),
                Event::Drop(e) if self.supports(EffectKind::Drop) => {
                    self.with_effects(|fx, ctx| fx.drop_event(ctx, &e));
                }
                Event::Drag(e) if self.supports(EffectKind::Drag) => {
                    self.with_effects(|fx, ctx| fx.drag_event(ctx, &e));
                }
                _ => {}
            }
        }
        self.dnd_events = None;
    }
}
