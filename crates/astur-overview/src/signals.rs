//! Astur's Win+Tab, on a connection of its own: claimed, so the bar's view does
//! not open too, and given back by closing. A thread reads it; what is said to
//! it goes through a second writer on the same stream.

use crate::flyout::{Ask, Edge};
use crate::model::Rect;
use serde_json::Value;
use std::net::TcpStream;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tungstenite::protocol::Role;
use tungstenite::{Message, WebSocket};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

/// Posted to the window when something waits in the channel.
pub const WM_SIGNAL: u32 = WM_APP + 1;

#[derive(Debug, PartialEq)]
pub enum Signal {
    Press {
        shift: bool,
        first: bool,
        repeat: bool,
    },
    Release,
    /// Four fingers left or right: +1 next workspace, -1 previous.
    Swipe(isize),
    /// Four fingers down (1) or up (-1): done, on the way, or let go short.
    Vertical(isize),
    Progress(isize, f32),
    SwipeCancel(isize),
    /// The layout shortcut: `next`, `previous` or a layout's name.
    Layout(String),
    /// The drawer's shortcut with the view up.
    Drawer,
    Close,
    Cancel,
    /// `command overview open|toggle`, from the bar.
    Open {
        toggle: bool,
        workspace: Option<String>,
        /// The button to come out of; None: the full screen.
        panel: Option<Ask>,
    },
    /// The server went away: whatever it was holding is let go.
    Lost,
    /// Something for the log.
    Note(String),
}

pub type Writer = Arc<Mutex<Option<WebSocket<TcpStream>>>>;

/// Say something on the claiming connection, if there is one.
pub fn say(writer: &Writer, command: &str) {
    if let Some(socket) = writer.lock().unwrap().as_mut() {
        let _ = socket.send(Message::text(command));
    }
}

fn signal(text: &str) -> Option<Signal> {
    let v: Value = serde_json::from_str(text).ok()?;
    let data = &v["data"];
    if v["messageType"] != "event_subscription" || data["eventType"] != "task_switcher" {
        return None;
    }
    match data["action"].as_str()? {
        "press" => Some(Signal::Press {
            shift: data["shift"] == true,
            first: data["first"] == true,
            repeat: data["repeat"] == true,
        }),
        "release" => Some(Signal::Release),
        "swipe" => Some(Signal::Swipe(data["direction"].as_i64()?.signum() as isize)),
        "close" => Some(Signal::Close),
        "layout" => Some(Signal::Layout(data["layout"].as_str()?.to_string())),
        "drawer" => Some(Signal::Drawer),
        "cancel" => Some(Signal::Cancel),
        action @ ("open" | "toggle") => Some(Signal::Open {
            toggle: action == "toggle",
            workspace: data["workspace"].as_str().map(String::from),
            panel: anchored(data),
        }),
        "swipe_down" => Some(Signal::Vertical(1)),
        "swipe_up" => Some(Signal::Vertical(-1)),
        "swipe_progress" => Some(Signal::Progress(
            way(data)?,
            data["progress"].as_f64()?.clamp(0.0, 1.0) as f32,
        )),
        "swipe_cancel" => Some(Signal::SwipeCancel(way(data)?)),
        _ => None,
    }
}

fn anchored(data: &Value) -> Option<Ask> {
    if data["size"] != "panel" {
        return None;
    }
    let rect = |key: &str| {
        let n = |i: usize| Some(data[key].get(i)?.as_f64()? as f32);
        Some(Rect::new(n(0)?, n(1)?, n(2)?, n(3)?))
    };
    let button = rect("anchor")?;
    Some(Ask {
        button,
        bar: rect("bar").unwrap_or(button),
        edge: Edge::named(data["edge"].as_str().unwrap_or("top")),
    })
}

fn way(data: &Value) -> Option<isize> {
    match data["direction"].as_str()? {
        "down" => Some(1),
        "up" => Some(-1),
        _ => None,
    }
}

/// True when the server took the command.
fn ask(socket: &mut WebSocket<TcpStream>, command: &str) -> Option<bool> {
    socket.send(Message::text(command)).ok()?;
    loop {
        if let Message::Text(t) = socket.read().ok()? {
            let v: Value = serde_json::from_str(t.as_str()).ok()?;
            if v["messageType"] == "client_response" {
                return Some(v["success"] == true);
            }
        }
    }
}

pub fn listen(url: String, window: isize, events: Sender<Signal>, writer: Writer) {
    std::thread::spawn(move || {
        let tell = |s: Signal| {
            let _ = events.send(s);
            unsafe {
                let hwnd = HWND(window as *mut core::ffi::c_void);
                let _ = PostMessageW(hwnd, WM_SIGNAL, WPARAM(0), LPARAM(0));
            }
        };
        let mut refused = false;
        loop {
            let pause = match session(&url, &writer, &tell) {
                // A server without the claim: the bar keeps Win+Tab, and both
                // views would open if this one listened anyway.
                Some(false) => {
                    if !refused {
                        tell(Signal::Note(
                            "no claim here: Win+Tab stays the bar's".into(),
                        ));
                    }
                    refused = true;
                    5
                }
                _ => 1,
            };
            std::thread::sleep(Duration::from_secs(pause));
        }
    });
}

/// One connection, until it drops. Some(false): the server has no claim.
fn session(url: &str, writer: &Writer, tell: &impl Fn(Signal)) -> Option<bool> {
    let address = url.strip_prefix("ws://")?.trim_end_matches('/');
    let stream = TcpStream::connect(address).ok()?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let other = stream.try_clone().ok()?;
    let (mut socket, _) = tungstenite::client(url, stream).ok()?;
    if !ask(&mut socket, "command task_switcher claim")? {
        return Some(false);
    }
    if !ask(&mut socket, "sub -e task_switcher")? {
        return Some(false);
    }
    socket.get_ref().set_read_timeout(None).ok()?;
    *writer.lock().unwrap() = Some(WebSocket::from_raw_socket(other, Role::Client, None));
    tell(Signal::Note("Win+Tab is ours".into()));
    while let Ok(message) = socket.read() {
        if let Message::Text(text) = message {
            if let Some(s) = signal(text.as_str()) {
                tell(s);
            }
        }
    }
    *writer.lock().unwrap() = None;
    tell(Signal::Lost);
    Some(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_win_tab_events_are_heard() {
        let event = |data: &str| format!(r#"{{"messageType":"event_subscription","data":{data}}}"#);
        assert_eq!(
            signal(&event(
                r#"{"eventType":"task_switcher","action":"press","shift":true,"first":true}"#
            )),
            Some(Signal::Press {
                shift: true,
                first: true,
                repeat: false
            })
        );
        assert_eq!(
            signal(&event(
                r#"{"eventType":"task_switcher","action":"release"}"#
            )),
            Some(Signal::Release)
        );
        assert_eq!(
            signal(&event(
                r#"{"eventType":"task_switcher","action":"swipe_down"}"#
            )),
            Some(Signal::Vertical(1))
        );
        assert_eq!(
            signal(&event(
                r#"{"eventType":"task_switcher","action":"swipe_progress","direction":"up","progress":0.5}"#
            )),
            Some(Signal::Progress(-1, 0.5))
        );
        assert_eq!(signal(&event(r#"{"eventType":"workspace_updated"}"#)), None);
    }
}
