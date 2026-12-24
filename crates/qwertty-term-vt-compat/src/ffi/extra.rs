//! Terminal state behind [`crate::extra`].

use super::terminal::{Wrapper, wrapper};
use core::cell::{Cell, RefCell};
use qwertty_term_vt::apc::glyph::Glossary;
use qwertty_term_vt::dnd::{DragEvent, DropEvent};
use qwertty_term_vt::osc::KittyDesktopNotification;
use qwertty_term_vt::stream::TerminalHandler;
use qwertty_term_vt::terminal::Terminal as EngineTerminal;
use qwertty_term_vt::tmux::Notification;

#[derive(Default)]
pub(crate) struct Extras {
    pub(crate) drops: Cell<bool>,
    pub(crate) drags: Cell<bool>,
    pub(crate) drop_events: RefCell<Vec<DropEvent>>,
    pub(crate) drag_events: RefCell<Vec<DragEvent>>,
    pub(crate) notifications: Cell<bool>,
    pub(crate) notification_events: RefCell<Vec<KittyDesktopNotification>>,
    pub(crate) tmux: Cell<bool>,
    pub(crate) tmux_events: RefCell<Vec<Notification>>,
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
