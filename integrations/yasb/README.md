# YASB workspaces

Astur can serve the workspace part of GlazeWM's localhost WebSocket protocol.
Use YASB's existing `glazewm.workspaces.GlazewmWorkspacesWidget`; no YASB fork,
GlazeWM process, helper script, or custom plugin is required.

## Setup

In **Astur Settings > Status bar**, turn on **YASB workspaces** and choose the
port (changes apply as you make them): Astur serves its workspaces while you set
YASB up. The same page can copy the server address, widget YAML with your port,
and example CSS. Follow its YASB setup steps, then on the **Status bar** page set
**Status bar** to **YASB**, which keeps the server on by itself and hides the bar
you had. To go back, pick **Legacy** (Astur's own bar) or **RSB** there; turn off
**YASB workspaces** too if nothing else uses it.

For manual configuration (the portable Astur has no Settings app):

1. Use Astur 3.0 or later. In `astur.conf` (Settings > Troubleshooting > Files
   lists the file Astur reads and opens it; normally in `%APPDATA%\Astur`, or
   `%USERPROFILE%\.astur` with `config_folder = home`), set these (change the
   lines already there, or add them):

   ```ini
   status_bar = yasb
   yasb_port = 6123
   ```

   It hot-reloads. `ipc_enabled` is separate and can stay false. (Before 3.0 this
   was `yasb_enabled = true`, plus `enabled = false` in `navbar.conf`.)

2. Merge the widget definition in [workspaces.yaml](workspaces.yaml) into your
   YASB configuration. Add `astur_workspaces` to your bar's `widgets.left` list.
   In that bar's `window_flags`, set `windows_app_bar: true`. This reserves space;
   Astur responds to Windows work-area changes and tiles below/above the bar.
   Existing GlazeWM workspace CSS works; the example CSS supplies a basic style.

3. Restart/reload YASB. Use `ws://127.0.0.1:6123` explicitly. If another app owns
   port 6123, choose a free port in **both** Astur and the widget configuration.
   Stop GlazeWM if it is running: two window managers must not manage the desktop.

## Supported behavior

- Live active, focused, occupied, and empty workspace indicators.
- Configured workspace labels and optional app icons, including floating-window
  filtering. YASB reads icons from the real window handles.
- Click to focus a workspace; wheel to cycle. With `monitor_exclusive: true`,
  wheel targets the monitor under the cursor. With `false`, wheel cycles globally.
- Shared workspace numbering and per-monitor workspaces. The latter use unique
  internal names (`m<monitor-handle>-w<number>`) while displaying friendly labels.
- Reconnect after restarting Astur, and hot enable/disable/port changes.

## Layout and workspace state

Astur adds its own fields to `query monitors`. YASB's GlazeWM widget ignores
them and its service does not pass them to QML, so a widget that needs them
opens its own connection (`import QtWebSockets`).

| On | Field | Meaning |
|---|---|---|
| monitor | `x`, `y`, `width`, `height` | The whole monitor, in physical pixels: match it to your bar's screen. |
| monitor | `tiling` | `false` while tiling is toggled off (one switch for all monitors). |
| workspace | `layout` | `dwindle`, `master`, `columns`, `rows`, `grid`, `monocle`, `scrolling`, `scrolling_vertical`, `mosaic` or `floating`. |
| workspace | `icon` | Its `workspace_icons` entry, `""` when it has none. `displayName` is unchanged. |
| workspace | `wallpaper` | Its `workspace_wallpapers` path, `null` when none is set (Windows then keeps the previous picture). A change sends `workspace_updated`. |
| workspace | `windows`, `empty` | Number of windows on the workspace, tiled and floating, minimised ones and those of a hidden workspace included (a toggled-away scratchpad is not), and whether that is zero. |

Beside `monitors`, `layout_cycle` lists the layouts `next` / `previous` step
through, in order, for a widget's own layout menu.

The monitor's current layout is that of its child with `isDisplayed: true`.
Send `sub -e workspace_updated`, then `query monitors` after the subscription
reply and after every `event_subscription` message: any change to these fields
(layout keys, hotkeys, the pipe, a bar click, a config reload) sends one. No
polling is needed.

```json
{"type": "workspace", "name": "2", "isDisplayed": true, "hasFocus": true,
 "layout": "mosaic", "icon": "", "windows": 0, "empty": true, "children": []}
```

A widget changes a layout over the same connection:

- `command layout next` / `command layout previous` step through `layout_cycle`
  (every layout when it is empty), on the focused monitor's shown workspace.
- `command layout <name>` sets that layout, in the cycle or not.
- Add `--workspace <name>` (the `name` from `query monitors`) to step that
  workspace instead, on any monitor, shown or hidden. Focus does not move and no
  workspace is switched.

The reply has `"success": false` for an unknown workspace or anything else.
`"success": true` means the command was queued, not that the layout changed (a
screen may leave in between): the change itself arrives as `workspace_updated`.

A focus command can also leave the pointer alone. With
`cursor_follows_focus = true`, add `--keep-cursor` as the last word of
`command focus --workspace <name>` (or of a `--next-…` / `--prev-…` form) and
that command does not move the cursor; keys still do. `query monitors` lists
the options this build takes in `focus_flags`, beside `monitors`: send one only
when it is there, as GlazeWM and older builds refuse it.

Scripts can ask the named pipe instead (`ipc_enabled = true`, whatever the
status bar is): send `layouts`, read one line, `ok ` followed by this JSON
(shown wrapped), or `error layouts not ready` during startup.

```json
{"tiling": true, "layout_cycle": ["scrolling", "mosaic"], "monitors": [
  {"monitor": 1, "handle": 65537, "x": 0, "y": 0, "width": 2560, "height": 1440,
   "focused": true, "active_workspace": 1, "layout": "scrolling", "empty": false,
   "workspaces": [
     {"workspace": 1, "layout": "scrolling", "icon": "", "windows": 3, "empty": false}]}]}
```

`monitor` counts from 1, leftmost first. `workspace` is the number the bar
shows: global in shared mode, per monitor with `per_monitor`. A reply sent in
the same message as a `layout` command may still show the previous layout.

## A bar that reserves its own space

A bar that does not register as a Windows appbar (an auto-hiding one, say) can
ask Astur to keep its strip free, instead of a hand-tuned outer gap:

```
command reserve --monitor <handle> --edge <top|right|bottom|left> --size <px>
```

`handle` is the monitor's, from `query monitors`; `size` is in physical pixels,
measured from the screen's edge (bar thickness plus its margin), at most half
the screen. Tiles stop there, with the outer gap on top, and so does the
workspace slide, so the bar stays put. Maximized and fullscreen windows still
take the whole screen. `--size 0` releases the strip at once.

Add `--maximized on` to keep the strip from maximized windows too (an expanded
bar, say): they then stop before it, and so does the slide of a switch with one.
A strip only a few pixels wider than what Windows already keeps on that edge
(a hidden taskbar) is reserved through Windows itself, which would otherwise
undo so small a move; Windows gets the space back with the strip or the process.
`--maximized off`, or leaving it out, keeps the default, so an auto-hiding bar
still lets a maximized window cover the screen. A window that is fullscreen by
itself (F11, a video, a game) always keeps the whole screen. The flag is part of
each declaration: send it again with the size, and `off` gives the screen back
at once. `query monitors` lists `reserve_maximized: true` when this build takes
it.

The reservation belongs to the connection. When it closes, Astur holds the
strip for 10 seconds, so that a bar that reloads or restarts and declares it
again moves no window. Nothing is saved: declare it after every connect, and
again when the monitor's handle or the bar's size changes. `query monitors`
lists the edges this build takes in `reserve_edges`, beside `monitors`: send
the command only when it is there.

## Knowing at once that a window is maximized

Each monitor in `query monitors` has `maximized`: `true` while a maximized window
is shown on it (one with a title bar: an app's own fullscreen does not count).
Send `sub -e maximized_changed` to hear of a change as soon as Astur sees it,
before the window has finished maximizing. The event does not turn
`workspace_updated` on, and `all` does not include it. It is sent only for a
monitor whose state changed, after the subscription reply:

```json
{"messageType": "event_subscription", "subscriptionId": "astur-workspaces",
 "success": true, "error": null,
 "data": {"eventType": "maximized_changed", "monitor": 65537, "maximized": true}}
```

`monitor` is the handle from `query monitors`. Send the subscription only when
`maximized_events: true` is there, beside `monitors`.

Only the workspace widget is supported. This is not a full GlazeWM API: binding
modes, tiling-direction controls, other commands, and window title/process
metadata are not exposed. Unsupported commands return a failure response.

The server binds **127.0.0.1 only**, rejects browser Origin headers, and caps
clients/messages/buffers. Like GlazeWM's local WebSocket model, native local
processes can connect without a token, read workspace/window handles, and switch
workspaces. This is separate from Astur's owner-only named pipe. Do not proxy the
port to other machines. Binding errors are recorded in Astur's log. The server
also runs when RSB is the status bar (the default for new installs since 3.0): RSB reads Astur's
workspaces through it, on the same port.

Protocol checked against [YASB's client](https://github.com/amnweb/yasb/blob/5520b42b769d0136929a33eab5460d19f4f3f405/src/core/widgets/services/glazewm/client.py).
Loopback protocol tests cover subscriptions, state updates, switching commands,
reconnects, incomplete handshakes, and browser rejection. Visual styling and
mixed-monitor behavior should also be checked in your installed YASB version.

## Windows, for a switcher or an overview

Each workspace's `children` in `query monitors` are its windows:

| Field | Meaning |
|---|---|
| `id`, `handle` | `window-<handle>`, and the Win32 window handle. |
| `title`, `className`, `processName` | Read when you ask; `processName` has no `.exe`. |
| `hasFocus` | The focused window. |
| `focusOrder` | 0 = most recently focused; `null` = not focused since Astur started. |
| `displayState`, `state.type` | `shown` / `hidden` workspace; `tiling` / `floating`. |
| `rect` | `x`, `y`, `width`, `height` in physical pixels, same space as the monitor. A tiled window: where the layout puts it, also on a hidden workspace (scrolling columns may lie off screen). Others: the current frame; `null` when minimised. |

`command focus --container-id <id>` shows that window's workspace, restores it
if minimised and focuses it. Send it only when `query monitors` has
`window_focus: true`. A title change alone sends no `workspace_updated`: query
when the switcher opens. Windows of hidden workspaces are hidden, so a live
DWM thumbnail of them stays blank.

`command move --container-id <id> --workspace <name>` sends a window to the
workspace of that `name` (from `query monitors`) without going there: no switch,
no pointer move. Send it only when `query monitors` has `window_move: true`.
`success` means queued; errors are `unknown window`, `unknown workspace` and
`tiling is off`. `workspace_updated` follows.

## The drawer

`query monitors` has `drawer: true` while `drawer_enabled` is on. `command
drawer add --container-id <id>` puts a window away in the drawer, `command
drawer remove --container-id <id>` takes it out onto the workspace. A listed window of the drawer (on screen while the
drawer is open) has `drawer: true`; windows put away are not listed under a
workspace.

`query monitors` also has `drawer_state`, for an indicator or a list:

```json
{"open": false, "monitor": null, "windows": [
  {"id": "window-1", "handle": 1, "title": "...", "className": "...",
   "processName": "...", "focusOrder": null, "auto": true}]}
```

`windows` holds every window of the drawer, open or not, in the drawer's
order. `auto` is true for a window that went there by itself (an app named in
`drawer_apps`, or with mode `own` the window the drawer's start opened), false
for a window put there by hand. `monitor` is the handle of the monitor it is shown on.
A `workspace_updated` event follows each change, so query again. The `drawer`
commands do not take the id of a window that is put away.

`command drawer open` and `command drawer close` (no other argument) show and
hide the drawer, and leave the pointer where it is. The error `the drawer is
off` means `drawer_enabled` is off; `success` means queued. Opening does nothing
while the view is up: send `swipe_capture off` first. Closing a closed drawer,
or opening an open one, does nothing.

While a button held elsewhere (a file being dragged) goes from a drawer window
to the dim and rests there for half a second, the drawer closes so the drop can
land underneath. A drawer opened mid drag stays until the drag has been over one
of its windows.

A client says which way its workspace view opens with `command overview_swipe
up|down|off`; `drawer_swipe = auto` then opens the drawer the other way. The
drawer does not open while the view is up (`swipe_capture on`), and closes when
the view opens.

## Taking Win+Tab over

A second view can have Win+Tab to itself while another client, the bar, keeps
listening: it sends `command task_switcher claim`, and `sub -e task_switcher`.
Once claimed, `press`, `release`, `close`, `cancel` and the swipes up and down
(`query monitors` then has `claim_swipes`) go to the claiming client only;
swipes sideways still go to everyone, except while its view is up
(`swipe_capture on`), when they are its own too. `command task_switcher release` or
disconnecting gives Win+Tab back. A server without it answers `claim` with an
error: do not subscribe then, or both views would open.

## Four-finger swipes for the bar's own view

`query monitors` has `swipe_capture` (`true` while `touchpad_swipe` is on). A
client sends `command swipe_capture on` when its view opens and `command
swipe_capture off` when it closes; disconnecting ends it too. While captured,
and while a client listens with `sub -e task_switcher`, a swipe switches no
workspace: each one that would have switched is sent on release as
`{"eventType": "task_switcher", "action": "swipe", "direction": 1}`
(`1` next, `-1` previous).

A **vertical** four-finger swipe is sent on release, captured or not, as
`{"eventType": "task_switcher", "action": "swipe_down"}` (or `"swipe_up"`); it
switches nothing. The client picks which one opens its view.

While the fingers move, `"action": "swipe_progress"` gives `"direction"`
(`"down"` or `"up"`) and `"progress"` (0 to 1, from 0 with no jump), for a view
that follows them. The release is then `swipe_down` / `swipe_up`, or
`swipe_cancel` (with `"direction"`) when the view should go back.

## Win+Tab for the bar's own switcher

Turn on **Win+Tab for the bar** (`yasb_win_tab = true`). A client sends
`sub -e task_switcher` (`all` does not include it). While one is connected,
Win+Tab goes to it instead of Task View; `query monitors` has
`task_switcher: true` when the option is on. Events have `eventType:
"task_switcher"` and:

| `action` | When | Extra fields |
|---|---|---|
| `press` | Tab with Win held | `first` (open the switcher), `shift` (step back), `repeat` (held Tab) |
| `release` | Win released: take the selection | |
| `cancel` | Escape, or a release Astur could not see: close | |
| `close` | Win + the close-window key with the view up: close the selected window, keep the view | |

The switcher needs no keyboard focus: move the selection on `press`, then on
`release` send `command focus --container-id <id>`. Over a window running as
administrator Astur sees no keys, so Windows Task View opens.
