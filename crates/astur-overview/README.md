# astur-overview

Every workspace and its windows, live: full screen, or as a panel hanging from a bar.

## Turning it on

In `astur.conf`, point Astur at the program; it starts it, keeps it running and hands it Win+Tab:

```
overview_program = C:\path\to\astur-overview.exe
```

Remove the line to go back to what was there before. A bar can open it with `command overview open|toggle`.

## Using it

- **Keyboard:** Win+Tab and Shift step, arrows move, Enter goes, Delete or Win+Q closes the window, Escape leaves. Astur's layout and drawer shortcuts work from the view.
- **Mouse:** click goes, middle click closes, the wheel scrolls the row. Drag a window to another workspace or to "Move to drawer".
- **Touchpad:** the vertical swipe opens and closes it; swiping again when open gives and springs back.
- **Files in hand:** rest on a window or a workspace to open it. Nothing is ever dropped or moved; a card says what resting does.

## Settings

Read at each opening, from the bar's `%LOCALAPPDATA%\YASB\dock.json` where there is one:

| Key | What it does |
|---|---|
| `themeMode`, `accentCustom` | theme and accent |
| `overviewBackdrop` | strength of the ground it ends on, 0 to 1 |
| `overviewFullBar` | keep the bar over the view instead of sliding it away |
| `overviewHiddenCount`, `overviewMinimized` | the hidden-windows count and the minimised windows |
| `overviewSwipe`, `overviewSwipeDirection` | the touchpad swipe |
| `overviewHotkey`, `overviewRelease` | a second shortcut, and what letting go of it does |
| `overviewScope`, `overviewLayouts`, `overviewRadius` | which workspaces, the layout choices, the corners |

From `astur.conf`: `drawer_blur` and `drawer_dim` give the blur shown while it opens.

## Files

| File | Holds |
|---|---|
| `main.rs` | the window, its events and its drawing |
| `model.rs` | what is on screen, without Windows calls, with the tests |
| `layer.rs` | the click-through layers over the thumbnails |
| `signals.rs` | the connection to Astur's server |
| `flyout.rs` | the panel by a bar |
| `files.rs` | files dragged over the view |
| `window.rs` | pictures and names of windows, the bar's shape |
| `fake.rs` | a stand-in server with test windows |

The dragged files' card is `../astur/src/drag_card.rs`, shared with the drawer.

## Trying it without touching your windows

```
astur-overview --fake-server 6199 --many
astur-overview --render view.png --url ws://127.0.0.1:6199
astur-overview --resident --away --url ws://127.0.0.1:6199 --log view.log
```

`--away` puts it off screen and takes no focus. The options are listed at the top of `main.rs`.
