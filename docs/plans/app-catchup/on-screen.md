# Checks that need a real screen

Tests can't show these. Each takes about a minute with a release build:
`cargo run -p qwertty-term --release`.

## Drawing only what changed

A failed check shows an old picture, or a pane that stands still.

1. **The first tab goes away.** Open two tabs, run `while sleep 0.1; do date; done` in the second,
   and close the first. The second keeps going.
2. **The first window is minimized.** Do the same with two windows, and minimize the first.
3. **Switching tabs.** Switch between two tabs with different text. The right text is there at once,
   without a flash of an old or empty frame.
4. **Hidden and shown again.** Cover the window with another one for a few seconds, or minimize it,
   while `date` runs in it. When it's back, it shows the current time.
5. **Zoomed split.** Split a window, zoom one pane, and zoom out. The other pane is complete.
6. **Small changes.** In an idle window: select text and clear the selection, hold Command over a
   link, search, scroll, change the font size, and click another app. Each shows at once.
7. **Bars over the text.** Run `printf '\e]9;4;1;50\a'`. The progress bar shows, and is gone after
   15 seconds. Resize the window. The size shows, and goes away.

## Menus

The rest of the menus has been checked in the running app.

1. **View and Window menus.** Clear Screen, Increase Font Size and Minimize work.
2. **Quick terminal.** With it open, Copy, Paste and Increase Font Size act on it.
3. **Help.** The help item opens the project's page.
4. **Right click on a pane.** With two panes, right-click the one without the focus. Find and Clear
   Screen act on that pane. In `vim`, Clear Screen is gray. On macOS 26 the items have fitting
   icons.
5. **Dock.** With the app behind another one, New Window and New Tab in its Dock menu bring it to
   the front.
