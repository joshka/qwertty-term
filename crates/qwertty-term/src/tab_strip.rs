//! The flat tab strip in the title bar (ADR 008): what it shows, how wide its tabs are, where a
//! dragged tab lands, and its colors. `crate::app` has the views.

use crate::progress::ProgressDisplay;
use crate::tabs::TabId;

/// A color, 0–255 sRGB.
pub type Rgb = (u8, u8, u8);

/// The widest a tab gets.
pub const MAX_TAB: f64 = 200.0;
/// How far a tab shrinks to make room for others. Shorter titles keep their own width.
pub const MIN_TAB: f64 = 90.0;

/// One tab as the strip shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct StripTab {
    pub id: TabId,
    pub title: String,
    /// A bell rang since the user last looked.
    pub bell: bool,
    pub progress: Option<ProgressDisplay>,
}

/// Everything a strip shows.
#[derive(Debug, Clone, PartialEq)]
pub struct Strip {
    /// The tabs of the window, in order.
    pub tabs: Vec<StripTab>,
    /// The tab that the strip's own window holds. It is the selected one whenever the strip can be
    /// seen, because every tab has a window of its own.
    pub selected: TabId,
    /// Shown after the title of a lone tab, and in the tooltip.
    pub subtitle: String,
    /// Whether this is the window that the user works in.
    pub active: bool,
    /// The terminal's background.
    pub background: Rgb,
}

impl Strip {
    /// A lone tab looks like a window title.
    pub fn is_solo(&self) -> bool {
        self.tabs.len() == 1
    }
}

/// The widths of tabs that want to be `natural` wide, in a strip with `room` for them. The widest
/// shrink first. The sum is more than `room` if they don't fit even so.
pub fn tab_widths(natural: &[f64], room: f64) -> Vec<f64> {
    let wanted: Vec<f64> = natural.iter().map(|w| w.min(MAX_TAB)).collect();
    if wanted.iter().sum::<f64>() <= room {
        return wanted;
    }
    // Share the room out from the narrowest tab up: one that needs less than an equal share leaves
    // the rest to the others.
    let mut sorted = wanted.clone();
    sorted.sort_by(f64::total_cmp);
    let mut left = room;
    let mut cap = MIN_TAB;
    for (index, width) in sorted.iter().enumerate() {
        let share = left / (sorted.len() - index) as f64;
        if *width > share {
            cap = share.max(MIN_TAB);
            break;
        }
        left -= width;
    }
    wanted.into_iter().map(|w| w.min(cap)).collect()
}

/// How far to scroll so that the tab at `index` is in view, starting from `scroll`.
pub fn scroll_to_show(widths: &[f64], index: usize, scroll: f64, room: f64) -> f64 {
    let start: f64 = widths.iter().take(index).sum();
    let width = widths.get(index).copied().unwrap_or(0.0);
    clamp_scroll(widths, scroll.min(start).max(start + width - room), room)
}

/// `scroll` without going past either end.
pub fn clamp_scroll(widths: &[f64], scroll: f64, room: f64) -> f64 {
    let hidden = (widths.iter().sum::<f64>() - room).max(0.0);
    scroll.clamp(0.0, hidden)
}

/// The new index of the tab at `from` when its left edge has been dragged to `left`. It takes the
/// place of a tab once it covers half of it.
pub fn drop_index(widths: &[f64], from: usize, left: f64) -> usize {
    let mut start = 0.0;
    let others = widths
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != from);
    others
        .take_while(|(_, width)| {
            let middle = start + *width / 2.0;
            start += *width;
            middle < left
        })
        .count()
}

/// The colors of a strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StripColors {
    pub bar: Rgb,
    pub text: Rgb,
    /// Unselected tabs and buttons.
    pub dim: Rgb,
    /// The line under the selected tab.
    pub accent: Rgb,
}

/// The color of the bell dot.
pub const BELL: Rgb = (0xf5, 0xa6, 0x23);

impl StripColors {
    /// Colors that go with a terminal background, in the window that the user works in or another.
    pub fn new(background: Rgb, active: bool) -> Self {
        let light = is_light(background);
        let (ink, share, accent) = if light {
            ((0x14, 0x16, 0x1a), 0.07, (0x0a, 0x85, 0x73))
        } else {
            ((0xff, 0xff, 0xff), 0.08, (0x4f, 0xe0, 0xc8))
        };
        let bar = mix(background, ink, share);
        let dim = mix(bar, ink, if light { 0.68 } else { 0.55 });
        Self {
            bar,
            text: mix(bar, ink, if active { 0.88 } else { 0.62 }),
            dim,
            accent: if active { accent } else { mix(bar, ink, 0.4) },
        }
    }
}

/// Whether a background is light, as `window-theme = auto` decides it.
pub fn is_light((r, g, b): Rgb) -> bool {
    0.299 * f64::from(r) + 0.587 * f64::from(g) + 0.114 * f64::from(b) > 127.5
}

/// `from` with a `share` (0–1) of `to`.
fn mix(from: Rgb, to: Rgb, share: f64) -> Rgb {
    let channel = |a: u8, b: u8| (f64::from(a) + (f64::from(b) - f64::from(a)) * share) as u8;
    (
        channel(from.0, to.0),
        channel(from.1, to.1),
        channel(from.2, to.2),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabMenuAction {
    Close,
    CloseOthers,
    CloseToTheRight,
    MoveToNewWindow,
    ShowAll,
}

/// An item of the menu for a right click on a tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TabMenuItem {
    pub title: &'static str,
    pub does: TabMenuAction,
    pub enabled: bool,
    pub symbol: Option<&'static str>,
}

/// The menu of the tab at `index` of `count`. It has the items and symbols of the one that macOS
/// shows for its own tabs, and Close Tabs to the Right, as upstream does.
pub fn tab_menu(index: usize, count: usize) -> [TabMenuItem; 5] {
    let item = |title, does, enabled, symbol| TabMenuItem {
        title,
        does,
        enabled,
        symbol,
    };
    let has_others = count > 1;
    let has_right = index + 1 < count;
    let close = Some("xmark");
    [
        item("Close Tab", TabMenuAction::Close, true, close),
        item(
            "Close Other Tabs",
            TabMenuAction::CloseOthers,
            has_others,
            close,
        ),
        item(
            "Close Tabs to the Right",
            TabMenuAction::CloseToTheRight,
            has_right,
            close,
        ),
        item(
            "Move Tab to New Window",
            TabMenuAction::MoveToNewWindow,
            has_others,
            Some("macwindow.badge.plus"),
        ),
        item("Show All Tabs", TabMenuAction::ShowAll, true, None),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabs_are_as_wide_as_their_titles_if_there_is_room() {
        assert_eq!(tab_widths(&[50.0, 80.0], 400.0), [50.0, 80.0]);
        assert_eq!(tab_widths(&[50.0, 900.0], 400.0), [50.0, MAX_TAB]);
        assert!(tab_widths(&[], 400.0).is_empty());
    }

    #[test]
    fn the_widest_tabs_shrink_first() {
        let widths = tab_widths(&[50.0, 200.0, 180.0, 120.0], 450.0);
        assert_eq!(widths[0], 50.0);
        assert_eq!(widths[3], 120.0);
        assert_eq!(widths[1], widths[2]);
        assert!((widths.iter().sum::<f64>() - 450.0).abs() < 1e-9);
    }

    #[test]
    fn tabs_that_cannot_fit_stop_at_the_minimum() {
        assert_eq!(
            tab_widths(&[50.0, 150.0, 150.0], 100.0),
            [50.0, MIN_TAB, MIN_TAB]
        );
        // A window can be too narrow for anything.
        assert_eq!(tab_widths(&[50.0, 150.0], -20.0), [50.0, MIN_TAB]);
    }

    #[test]
    fn scrolls_only_as_far_as_needed() {
        let widths = [100.0; 5];
        assert_eq!(scroll_to_show(&widths, 0, 0.0, 250.0), 0.0);
        assert_eq!(scroll_to_show(&widths, 2, 0.0, 250.0), 50.0);
        assert_eq!(scroll_to_show(&widths, 4, 0.0, 250.0), 250.0);
        assert_eq!(scroll_to_show(&widths, 3, 250.0, 250.0), 250.0);
        assert_eq!(scroll_to_show(&widths, 1, 250.0, 250.0), 100.0);
        // Everything fits again.
        assert_eq!(scroll_to_show(&widths, 4, 250.0, 900.0), 0.0);
    }

    #[test]
    fn a_dragged_tab_lands_where_it_covers_half_of_another() {
        let widths = [100.0, 60.0, 80.0];
        assert_eq!(drop_index(&widths, 0, 0.0), 0);
        assert_eq!(drop_index(&widths, 0, 30.0), 0);
        assert_eq!(drop_index(&widths, 0, 31.0), 1);
        assert_eq!(drop_index(&widths, 0, 500.0), 2);
        // Each stays where it is until it moves.
        assert_eq!(drop_index(&widths, 1, 100.0), 1);
        assert_eq!(drop_index(&widths, 2, 160.0), 2);
        assert_eq!(drop_index(&widths, 2, 40.0), 0);
        assert_eq!(drop_index(&widths, 2, -10.0), 0);
    }

    #[test]
    fn colors_are_readable_on_any_background() {
        /// The WCAG contrast ratio.
        fn contrast(a: Rgb, b: Rgb) -> f64 {
            let luminance = |(r, g, b): Rgb| {
                let channel = |c: u8| {
                    let c = f64::from(c) / 255.0;
                    if c <= 0.04045 {
                        c / 12.92
                    } else {
                        ((c + 0.055) / 1.055).powf(2.4)
                    }
                };
                0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
            };
            let (a, b) = (luminance(a), luminance(b));
            (a.max(b) + 0.05) / (a.min(b) + 0.05)
        }
        // Black, white, and the backgrounds of common themes.
        for background in [
            (0x00, 0x00, 0x00),
            (0x14, 0x16, 0x1a),
            (0x28, 0x2c, 0x34),
            (0x00, 0x2b, 0x36),
            (0xfd, 0xf6, 0xe3),
            (0xff, 0xff, 0xff),
        ] {
            let colors = StripColors::new(background, true);
            assert!(contrast(colors.text, colors.bar) >= 7.0, "{background:?}");
            assert!(contrast(colors.dim, colors.bar) >= 3.5, "{background:?}");
            assert!(contrast(colors.accent, colors.bar) >= 3.0, "{background:?}");
            let inactive = StripColors::new(background, false);
            assert!(contrast(inactive.text, inactive.bar) >= 3.0);
            assert_ne!(inactive.accent, colors.accent);
        }
    }

    #[test]
    fn tab_menu_grays_what_has_no_tabs_to_act_on() {
        let gray = |index, count| {
            let items = tab_menu(index, count).into_iter();
            let gray = items.filter(|item| !item.enabled).map(|item| item.title);
            gray.collect::<Vec<_>>()
        };
        assert!(gray(0, 3).is_empty());
        assert!(gray(1, 3).is_empty());
        assert_eq!(gray(2, 3), ["Close Tabs to the Right"]);
        assert_eq!(
            gray(0, 1),
            [
                "Close Other Tabs",
                "Close Tabs to the Right",
                "Move Tab to New Window"
            ]
        );
    }
}
