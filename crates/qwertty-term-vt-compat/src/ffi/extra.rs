//! Terminal state behind [`crate::extra`].

use super::terminal::{Wrapper, wrapper};
use core::cell::{Cell, RefCell};
use qwertty_term_vt::apc::glyph::Glossary;
use qwertty_term_vt::dnd::{DragEvent, DropEvent};
use qwertty_term_vt::osc::KittyDesktopNotification;
use qwertty_term_vt::stream::TerminalHandler;
use qwertty_term_vt::terminal::Terminal as EngineTerminal;
use qwertty_term_vt::tmux::Notification;
use std::collections::VecDeque;

#[derive(Default)]
pub(crate) struct Extras {
    pub(crate) drops: Cell<bool>,
    pub(crate) drags: Cell<bool>,
    pub(crate) drop_events: Events<DropEvent>,
    pub(crate) drag_events: Events<DragEvent>,
    pub(crate) notifications: Cell<bool>,
    pub(crate) notification_events: Events<KittyDesktopNotification>,
    pub(crate) tmux: Cell<bool>,
    pub(crate) tmux_events: Events<Notification>,
}

/// The most memory that one list of events uses, in bytes.
const MAX_EVENT_BYTES: usize = 64 << 20;

/// Events that wait until the program takes them. If it doesn't, the oldest ones are dropped.
pub(crate) struct Events<T>(RefCell<Waiting<T>>);

struct Waiting<T> {
    /// Each event with its size.
    events: VecDeque<(T, usize)>,
    bytes: usize,
}

impl<T> Default for Events<T> {
    fn default() -> Self {
        Self(RefCell::new(Waiting {
            events: VecDeque::new(),
            bytes: 0,
        }))
    }
}

impl<T: Size> Events<T> {
    pub(crate) fn push(&self, event: T) {
        self.push_within(MAX_EVENT_BYTES, event);
    }

    /// The newest event always stays, whatever its size.
    fn push_within(&self, limit: usize, event: T) {
        let waiting = &mut *self.0.borrow_mut();
        let size = size_of::<(T, usize)>() + event.data_len();
        while waiting.bytes + size > limit {
            let Some((_, oldest)) = waiting.events.pop_front() else {
                break;
            };
            waiting.bytes -= oldest;
        }
        waiting.bytes += size;
        waiting.events.push_back((event, size));
    }

    pub(crate) fn take(&self) -> Vec<T> {
        let waiting = &mut *self.0.borrow_mut();
        waiting.bytes = 0;
        let events = std::mem::take(&mut waiting.events);
        events.into_iter().map(|(event, _)| event).collect()
    }
}

pub(crate) trait Size {
    /// About how many bytes this has on the heap.
    fn data_len(&self) -> usize;
}

fn list_len(list: &[Vec<u8>]) -> usize {
    list.iter().map(|item| size_of_val(item) + item.len()).sum()
}

impl Size for DropEvent {
    fn data_len(&self) -> usize {
        match self {
            Self::Registration { mimes, .. } | Self::Acceptance { mimes, .. } => list_len(mimes),
            Self::DataRequest { mime, .. } => mime.len(),
            Self::Concluded(_) => 0,
        }
    }
}

impl Size for DragEvent {
    fn data_len(&self) -> usize {
        match self {
            Self::Start(offer) => {
                let items = offer.items.iter().map(|item| {
                    size_of_val(item) + item.mime.len() + item.pre_sent.as_ref().map_or(0, Vec::len)
                });
                let images = offer.images.iter();
                let images = images.map(|image| size_of_val(image) + image.data.len());
                items.chain(images).sum()
            }
            Self::Data { bytes, .. } => bytes.len(),
            Self::Offers(_) | Self::Image(_) | Self::Cancel => 0,
        }
    }
}

impl Size for KittyDesktopNotification {
    fn data_len(&self) -> usize {
        self.metadata.len() + self.payload.len()
    }
}

impl Size for Notification {
    fn data_len(&self) -> usize {
        match self {
            Self::BlockEnd(data) | Self::BlockErr(data) | Self::Output { data, .. } => data.len(),
            Self::SessionChanged { name, .. } | Self::WindowRenamed { name, .. } => name.len(),
            Self::LayoutChange {
                layout,
                visible_layout,
                raw_flags,
                ..
            } => layout.len() + visible_layout.len() + raw_flags.len(),
            Self::ClientDetached { client } => client.len(),
            Self::ClientSessionChanged { client, name, .. } => client.len() + name.len(),
            Self::Enter
            | Self::Exit
            | Self::SessionsChanged
            | Self::WindowAdd { .. }
            | Self::WindowClose { .. }
            | Self::WindowPaneChanged { .. }
            | Self::SessionWindowChanged { .. } => 0,
        }
    }
}

fn wrapper_of<'t>(terminal: &'t crate::Terminal<'_>) -> &'t Wrapper {
    // SAFETY: The handle is live for as long as the `Terminal` that owns it.
    unsafe { wrapper(terminal.inner.as_raw()) }.expect("a terminal handle is never null")
}

pub(crate) fn extras<'t>(terminal: &'t mut crate::Terminal<'_>) -> &'t Extras {
    &wrapper_of(terminal).extras
}

pub(crate) fn glossary<'t>(terminal: &'t crate::Terminal<'_>) -> &'t Glossary {
    // SAFETY: The caller's borrow of the terminal ends before anything can change the glossary,
    // which only writes and settings do.
    unsafe { &wrapper_of(terminal).handler().terminal.glyph_glossary }
}

/// Use the engine's handler as a write does, which may run callbacks.
pub(crate) fn with_handler<R>(
    terminal: &mut crate::Terminal<'_>,
    run: impl FnOnce(&mut TerminalHandler) -> R,
) -> R {
    let w = wrapper_of(terminal);
    // SAFETY: The terminal is borrowed exclusively, so no callback is running and nothing else
    // refers to the handler. Callbacks made by `run` reach it through the reference lent to them.
    let result = run(unsafe { w.handler() });
    w.finish_write();
    result
}

/// Call `run` with a terminal of this crate's type that shows `engine`.
///
/// `run` cannot keep anything that refers to it: what it leaves behind is detached, as if the
/// terminal had been freed.
pub(crate) fn lend<R>(
    engine: &mut EngineTerminal,
    run: impl FnOnce(&crate::Terminal<'_>) -> R,
) -> crate::error::Result<R> {
    /// Puts the engine's terminal back, even if `run` panics.
    struct Loan<'a> {
        terminal: crate::Terminal<'static>,
        engine: &'a mut EngineTerminal,
    }
    impl Loan<'_> {
        fn swap(&mut self) {
            // SAFETY: The loan owns the terminal, and `run` is not running.
            unsafe { wrapper_of(&self.terminal).swap(self.engine) };
        }
    }
    impl Drop for Loan<'_> {
        fn drop(&mut self) {
            self.swap();
        }
    }
    let mut loan = Loan {
        terminal: crate::Terminal::new(1, 1)?,
        engine,
    };
    loan.swap();
    Ok(run(&loan.terminal))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_oldest_events_are_dropped() {
        let events = Events::default();
        let data = |index: u32, len: usize| DragEvent::Data {
            index,
            bytes: vec![0; len],
            status: qwertty_term_vt::dnd::Status::Pending,
        };
        for index in 0..5 {
            events.push_within(3000, data(index, 900));
        }
        assert_eq!(events.take(), [data(2, 900), data(3, 900), data(4, 900)]);
        assert_eq!(events.take(), []);

        events.push_within(3000, data(5, 900));
        events.push_within(3000, data(6, 9000));
        assert_eq!(events.take(), [data(6, 9000)]);
    }
}
