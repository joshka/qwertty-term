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

## Tabs in the title bar

1. **Looks.** Open three tabs. There is one row beside the window buttons, and the selected tab has
   a green line. In a light theme, and behind another app, the titles can still be read.
2. **Mouse.** Hover over a tab and click its close button. Middle-click another one. Double-click
   the empty part of the row: the window zooms.
3. **Dragging.** Drag a tab along the row, to the row of another window, and out to a new window.
   The windows keep their size.
4. **Many tabs.** Open 15. They shrink, then scroll, and the button at the end lists them all.
5. **Full screen.** The row stays. Tabs can be switched, opened and closed.
6. **Bell.** Run `sleep 3; printf '\a'` and switch to another tab. A dot shows until you go back.
7. **VoiceOver.** It reads each tab's title and says which one is selected.
8. **Menu of a tab.** With three tabs, right-click the first one while another is selected. Close Tabs
   to the Right closes the second and third. On the last tab it is gray. Move Tab to New Window and
   Show All Tabs work.
9. **Tabs in the menu bar.** Show Previous Tab, Show Next Tab and Move Tab to New Window in the Window
   menu work, and so does Show All Tabs, which macOS adds.

## The installed app

Run `cargo xtask install`, and start the app from Finder or Spotlight.

1. **Shell.** It starts in the home directory. `echo $PATH` has the same directories as in another
   terminal, `echo $LANG` ends in `UTF-8`, and `echo é` shows an é.
2. **Shell integration.** `cd /tmp` and Cmd-T: the new tab opens in `/tmp`. Cmd-Shift-Up jumps to the
   prompt before.
3. **tmux.** `tmux -CC` opens its windows as tabs.
4. **Icon.** The Dock, Finder and Cmd-Tab show the keyboard icon. Close all windows and click the one
   in the Dock: a window opens.
5. **Permissions.** `ls ~/Documents` asks once, in the name of qwertty-term.
