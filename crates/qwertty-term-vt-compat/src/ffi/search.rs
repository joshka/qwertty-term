//! Finding text in a terminal.
//!
//! Ports `src/terminal/c/search.zig` at `vt-1.1.0`.

use super::grid::ref_c;
use super::support::{self, free_handle, new_handle, put, setting};
use super::terminal::{terminal_ref, wrapper};
use super::*;
use core::ffi::c_void;
use qwertty_term_vt::highlight::Flattened;
use qwertty_term_vt::search::{
    Results, ScreenSearch, Select, SelectScroll, Status, TerminalSearch,
};
use qwertty_term_vt::terminal::Terminal as EngineTerminal;

/// The value behind a `Search` handle.
pub(super) struct State {
    /// Null once the terminal is freed.
    terminal: Terminal,
    /// `None` while there is no needle.
    search: Option<TerminalSearch>,
    scroll: SelectScroll,
}

impl State {
    /// Detach a search that outlives its terminal.
    ///
    /// # Safety
    ///
    /// `this` must be live.
    pub(super) unsafe fn detach(this: *mut Self) {
        // SAFETY: Upheld by the caller.
        unsafe { (*this).terminal = core::ptr::null_mut() };
    }

    /// End a search and detach it from its terminal.
    ///
    /// # Safety
    ///
    /// `this` must be live, and nothing else may be using the terminal.
    #[cfg(feature = "extra")]
    pub(super) unsafe fn release(this: *mut Self) {
        // SAFETY: Upheld by the caller.
        unsafe {
            if let Some(t) = terminal_ref((*this).terminal) {
                (*this).replace(t, None);
            }
            Self::detach(this);
        }
    }

    /// With no needle there is nothing left to look for.
    fn status(&self) -> SearchStatus::Type {
        match self.search.as_ref().map(TerminalSearch::status) {
            Some(Status::Running) => SearchStatus::RUNNING,
            Some(Status::FeedRequired) => SearchStatus::FEED_REQUIRED,
            Some(Status::Complete) | None => SearchStatus::COMPLETE,
        }
    }

    fn screen(&self) -> Option<&ScreenSearch> {
        self.search.as_ref()?.active_screen_search()
    }

    /// Replace the search, and release what the old one tracks in the terminal.
    fn replace(&mut self, t: &mut EngineTerminal, new: Option<TerminalSearch>) {
        if let Some(old) = core::mem::replace(&mut self.search, new) {
            old.deinit(t);
        }
    }
}

/// # Safety
///
/// `search` must be null or a live handle that nothing else is using.
unsafe fn state<'a>(search: Search) -> Option<&'a mut State> {
    // SAFETY: Upheld by the caller.
    unsafe { search.cast::<State>().as_mut() }
}

fn match_c(found: &Flattened) -> Selection {
    let found = found.untracked();
    Selection {
        start: ref_c(found.start),
        end: ref_c(found.end),
        rectangle: false,
    }
}

/// Copy matches to the caller's buffer. If they do not fit, report how many there are.
///
/// # Safety
///
/// `out` must be null or point to a `SelectionBuffer` whose pointer is null or valid for `cap`
/// selections.
unsafe fn copy_matches<'a>(
    out: *mut c_void,
    total: usize,
    matches: impl Iterator<Item = &'a Flattened>,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    let Some(out) = (unsafe { out.cast::<SelectionBuffer>().as_mut() }) else {
        return Result::INVALID_VALUE;
    };
    if out.cap < total {
        out.len = total;
        return Result::OUT_OF_SPACE;
    }
    if total > 0 && out.ptr.is_null() {
        return Result::INVALID_VALUE;
    }
    for (i, found) in matches.take(total).enumerate() {
        // SAFETY: `i` is below `total`, which fits in the caller's buffer.
        unsafe { out.ptr.add(i).write(match_c(found)) };
    }
    out.len = total;
    Result::SUCCESS
}

pub unsafe extern "C" fn ghostty_search_new(
    _allocator: *const Allocator,
    out_search: *mut Search,
    terminal: Terminal,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let Some(out) = out_search.as_mut() else {
            return Result::INVALID_VALUE;
        };
        *out = core::ptr::null_mut();
        let Some(w) = wrapper(terminal) else {
            return Result::INVALID_VALUE;
        };
        let state = State {
            terminal,
            search: None,
            scroll: SelectScroll::default(),
        };
        let result = new_handle(out, state);
        w.searches.borrow_mut().insert(out.cast());
        result
    }
}

pub unsafe extern "C" fn ghostty_search_free(search: Search) {
    // SAFETY: Upheld by the caller.
    unsafe {
        let Some(s) = state(search) else {
            return;
        };
        if let Some(w) = wrapper(s.terminal) {
            w.searches.borrow_mut().remove(&search.cast());
        }
        // Without a terminal, the pins went away with it.
        if let Some(t) = terminal_ref(s.terminal) {
            s.replace(t, None);
        }
        free_handle::<State, _>(search);
    }
}

pub unsafe extern "C" fn ghostty_search_tick(
    search: Search,
    out_status: *mut SearchStatus::Type,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let Some(s) = state(search).filter(|s| !s.terminal.is_null()) else {
            return Result::INVALID_VALUE;
        };
        if let Some(search) = &mut s.search {
            search.tick();
        }
        if let Some(out) = out_status.as_mut() {
            *out = s.status();
        }
    }
    Result::SUCCESS
}

pub unsafe extern "C" fn ghostty_search_feed(search: Search) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let Some((t, s)) = state(search).and_then(|s| Some((terminal_ref(s.terminal)?, s))) else {
            return Result::INVALID_VALUE;
        };
        // Callers cannot say whether the active area changed, so it is always searched again.
        if let Some(search) = &mut s.search {
            search.feed(t, true);
        }
    }
    Result::SUCCESS
}

pub unsafe extern "C" fn ghostty_search_run(search: Search) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let Some((t, s)) = state(search).and_then(|s| Some((terminal_ref(s.terminal)?, s))) else {
            return Result::INVALID_VALUE;
        };
        let Some(search) = &mut s.search else {
            return Result::SUCCESS;
        };
        // A complete search only knows the terminal as of its last feed, so start with one.
        search.feed(t, true);
        loop {
            match search.status() {
                Status::Complete => return Result::SUCCESS,
                Status::FeedRequired => search.feed(t, true),
                Status::Running => {
                    search.tick();
                }
            }
        }
    }
}

/// # Safety
///
/// As [`state`].
unsafe fn select(search: Search, to: Select) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let Some((t, s)) = state(search).and_then(|s| Some((terminal_ref(s.terminal)?, s))) else {
            return Result::INVALID_VALUE;
        };
        let search = s.search.as_mut();
        if search.is_some_and(|search| search.select(t, to, s.scroll)) {
            Result::SUCCESS
        } else {
            Result::NO_VALUE
        }
    }
}

pub unsafe extern "C" fn ghostty_search_select_next(search: Search) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe { select(search, Select::Next) }
}

pub unsafe extern "C" fn ghostty_search_select_prev(search: Search) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe { select(search, Select::Prev) }
}

pub unsafe extern "C" fn ghostty_search_set(
    search: Search,
    option: SearchOption::Type,
    value: *const c_void,
) -> Result::Type {
    use SearchOption as O;
    // SAFETY: Each option's value has the type the C library documents. The rest is upheld by the
    // caller.
    unsafe {
        match (option, state(search)) {
            (O::NEEDLE, Some(s)) => {
                let Some(t) = terminal_ref(s.terminal) else {
                    return Result::INVALID_VALUE;
                };
                let needle = setting::<String>(value).unwrap_or_default();
                if needle.len == 0 {
                    s.replace(t, None);
                    return Result::SUCCESS;
                }
                let Some(needle) = support::slice(needle.ptr, needle.len) else {
                    return Result::INVALID_VALUE;
                };
                // Setting the same needle again keeps the results. Case does not matter, as in
                // matching.
                let same = s
                    .search
                    .as_ref()
                    .is_some_and(|s| s.needle().eq_ignore_ascii_case(needle));
                if !same {
                    s.replace(t, Some(TerminalSearch::new(needle)));
                }
                Result::SUCCESS
            }
            (O::SELECT_SCROLL, Some(s)) => {
                s.scroll = match setting(value) {
                    None | Some(SearchScroll::IF_NEEDED) => SelectScroll::IfNeeded,
                    Some(SearchScroll::NONE) => SelectScroll::Never,
                    Some(_) => return Result::INVALID_VALUE,
                };
                Result::SUCCESS
            }
            (O::INVALID | O::NEEDLE | O::SELECT_SCROLL, _) => Result::INVALID_VALUE,
            _ => Result::UNSUPPORTED,
        }
    }
}

pub unsafe extern "C" fn ghostty_search_get(
    search: Search,
    data: SearchData::Type,
    value: *mut c_void,
) -> Result::Type {
    use SearchData as D;
    if value.is_null() {
        return Result::INVALID_VALUE;
    }
    if !(D::INVALID..=D::SELECT_SCROLL).contains(&data) {
        return Result::UNSUPPORTED;
    }
    // SAFETY: Each key's value has the type the C library documents. The rest is upheld by the
    // caller.
    unsafe {
        let Some(s) = state(search) else {
            return Result::INVALID_VALUE;
        };
        // Unlike the C library, never return references to pages that are gone.
        let results = match data {
            D::SELECTED_MATCH => Some(Results::Selected),
            D::MATCHES => Some(Results::Matches),
            D::VIEWPORT_MATCHES => Some(Results::Viewport),
            _ => None,
        };
        if let (Some(results), Some(search)) = (results, &mut s.search) {
            let Some(t) = terminal_ref(s.terminal) else {
                return Result::INVALID_VALUE;
            };
            search.refresh(t, results);
        }
        match data {
            D::STATUS => put(value, s.status()),
            D::NEEDLE => match &s.search {
                Some(search) => put(value, String::from(search.needle())),
                None => Result::NO_VALUE,
            },
            D::TOTAL_MATCHES => put(value, s.screen().map_or(0, ScreenSearch::matches_len)),
            D::SELECTED_INDEX => match s.screen().and_then(ScreenSearch::selected_index) {
                Some(index) => put(value, index),
                None => Result::NO_VALUE,
            },
            D::SELECTED_MATCH => match s.screen().and_then(ScreenSearch::selected_match) {
                Some(found) => put(value, match_c(found)),
                None => Result::NO_VALUE,
            },
            D::MATCHES => match s.screen() {
                Some(screen) => copy_matches(value, screen.matches_len(), screen.matches()),
                None => copy_matches(value, 0, core::iter::empty()),
            },
            D::VIEWPORT_MATCHES => {
                let matches = s
                    .search
                    .as_mut()
                    .map_or(&[][..], TerminalSearch::viewport_matches);
                copy_matches(value, matches.len(), matches.iter())
            }
            D::SELECT_SCROLL => put(
                value,
                match s.scroll {
                    SelectScroll::IfNeeded => SearchScroll::IF_NEEDED,
                    SelectScroll::Never => SearchScroll::NONE,
                },
            ),
            _ => Result::INVALID_VALUE,
        }
    }
}

pub unsafe extern "C" fn ghostty_search_get_multi(
    search: Search,
    count: usize,
    keys: *const SearchData::Type,
    values: *mut *mut c_void,
    out_written: *mut usize,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        support::get_multi(count, keys, values, out_written, |key, value| {
            ghostty_search_get(search, key, value)
        })
    }
}
