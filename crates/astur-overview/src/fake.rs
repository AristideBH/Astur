//! A stand-in for Astur, for tests: its own windows, kept off screen, and a
//! server that says they are on three workspaces, with a fourth left empty.
//! Commands are only written down. `emit <data>` sends that `task_switcher`
//! event to whoever subscribed. Test window 4 refuses to close; the others
//! close and leave the reply. No window of anyone else is touched.

use serde_json::{json, Value};
use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Instant;
use tungstenite::protocol::Role;
use tungstenite::{Message, WebSocket};
use windows::core::{w, HSTRING};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

unsafe extern "system" fn wndproc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER => {
            let _ = InvalidateRect(h, None, false);
            LRESULT(0)
        }
        // As an app that asks first.
        WM_CLOSE if GetWindowLongPtrW(h, GWLP_USERDATA) == 3 => LRESULT(0),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(h, &mut ps);
            let mut r = RECT::default();
            let _ = GetClientRect(h, &mut r);
            let n = GetWindowLongPtrW(h, GWLP_USERDATA) as u32;
            // 0x00BBGGRR
            let colors = [
                0x005a_3a1f,
                0x0030_4f2a,
                0x0028_2e6b,
                0x0062_2f55,
                0x0020_5a6b,
            ];
            let brush = CreateSolidBrush(COLORREF(colors[n as usize % colors.len()]));
            FillRect(dc, &r, brush);
            let _ = DeleteObject(brush);
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, COLORREF(0x00ff_ffff));
            let font = CreateFontW(120, 0, 0, 0, 600, 0, 0, 0, 0, 0, 0, 0, 0, w!("Segoe UI"));
            let old = SelectObject(dc, font);
            static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
            let seconds = START.get_or_init(Instant::now).elapsed().as_secs_f32();
            let mut text: Vec<u16> = format!("Test window {}\n{seconds:.1} s", n + 1)
                .encode_utf16()
                .collect();
            let mut at = r;
            at.top = r.bottom / 3;
            DrawTextW(dc, &mut text, &mut at, DT_CENTER);
            SelectObject(dc, old);
            let _ = DeleteObject(font);
            // A bar that moves, to see that the thumbnail is live.
            let x = ((seconds * 300.0) as i32) % r.right.max(1);
            let bar = CreateSolidBrush(COLORREF(0x00ff_ffff));
            FillRect(
                dc,
                &RECT {
                    left: x,
                    top: r.bottom - 60,
                    right: x + 200,
                    bottom: r.bottom - 20,
                },
                bar,
            );
            let _ = DeleteObject(bar);
            let _ = EndPaint(h, &ps);
            LRESULT(0)
        }
        _ => DefWindowProcW(h, msg, w, l),
    }
}

/// (workspace, x, y, width, height) on a 3120x2080 screen; 0 wide = minimised.
fn plan(many: bool) -> Vec<(usize, i32, i32, i32, i32)> {
    let mut plan = vec![
        (0, 16, 100, 1540, 1960),
        (0, 1568, 100, 1540, 1960),
        (0, 3120, 100, 1540, 1960),
        (1, 16, 100, 3088, 1960),
        (2, 16, 100, 1540, 972),
        (2, 16, 1088, 1540, 972),
        (2, 1568, 100, 1540, 1960),
        (2, 0, 0, 0, 0),
        // Behind the one before it, as in a monocle.
        (2, 1568, 100, 1540, 1960),
    ];
    if many {
        for space in 3..9 {
            plan.push((space, 16, 100, 1540, 1960));
            plan.push((space, 1568, 100, 1540, 1960));
        }
    }
    plan
}

pub fn run(port: u16, out: Option<String>, many: bool, two: bool) {
    let Ok(listener) = TcpListener::bind(("127.0.0.1", port)) else {
        return;
    };
    let (ready, windows) = mpsc::channel();
    let windows_plan = plan(many);
    std::thread::spawn(move || unsafe {
        let Ok(module) = GetModuleHandleW(None) else {
            return;
        };
        let class = w!("astur_overview_test");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: module.into(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let mut made = Vec::new();
        for (n, &(_, _, _, w, h)) in windows_plan.iter().enumerate() {
            let (w, h) = if w == 0 { (800, 600) } else { (w, h) };
            // A tool window far off screen: Astur and the user never see it.
            let Ok(hwnd) = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class,
                &HSTRING::from(format!("Test window {}", n + 1)),
                WS_POPUP,
                -30000,
                -30000,
                w,
                h,
                None,
                None,
                HINSTANCE(module.0),
                None,
            ) else {
                return;
            };
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, n as isize);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            SetTimer(hwnd, 1, 100, None);
            made.push(hwnd.0 as isize);
        }
        let _ = ready.send(made);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
    });
    let Ok(handles) = windows.recv() else { return };
    let listeners: Arc<Mutex<Vec<WebSocket<TcpStream>>>> = Arc::default();
    // Each layout asked for mirrors the windows, so that they have somewhere to go.
    let mirrored: Arc<std::sync::atomic::AtomicBool> = Arc::default();
    for stream in listener.incoming().flatten() {
        let (handles, out, listeners) = (handles.clone(), out.clone(), listeners.clone());
        let mirrored = mirrored.clone();
        std::thread::spawn(move || {
            let Ok(other) = stream.try_clone() else {
                return;
            };
            let Ok(mut socket) = tungstenite::accept(stream) else {
                return;
            };
            let mut other = Some(other);
            let done = json!({"messageType": "client_response", "success": true}).to_string();
            while let Ok(message) = socket.read() {
                let Message::Text(text) = message else {
                    continue;
                };
                let text = text.as_str();
                let answer = if text == "query monitors" {
                    let mut reply = monitors(&plan(many), &handles);
                    if two {
                        second_screen(&mut reply);
                    }
                    if mirrored.load(std::sync::atomic::Ordering::Relaxed) {
                        mirror(&mut reply);
                    }
                    reply.to_string()
                } else {
                    if text.starts_with("command layout ") {
                        mirrored.fetch_xor(true, std::sync::atomic::Ordering::Relaxed);
                    }
                    if let Some(path) = &out {
                        if let Ok(mut f) = std::fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(path)
                        {
                            let _ = writeln!(f, "received: {text}");
                        }
                    }
                    if let Some(data) = text.strip_prefix("emit ") {
                        let event =
                            format!(r#"{{"messageType":"event_subscription","data":{data}}}"#);
                        listeners
                            .lock()
                            .unwrap()
                            .retain_mut(|l| l.send(Message::text(event.as_str())).is_ok());
                    }
                    done.clone()
                };
                if socket.send(Message::Text(answer.into())).is_err() {
                    break;
                }
                if text == "sub -e task_switcher" {
                    if let Some(stream) = other.take() {
                        listeners.lock().unwrap().push(WebSocket::from_raw_socket(
                            stream,
                            Role::Server,
                            None,
                        ));
                    }
                }
            }
        });
    }
}

fn monitors(plan: &[(usize, i32, i32, i32, i32)], handles: &[isize]) -> Value {
    // One more than are used: an empty workspace.
    let count = plan.iter().map(|p| p.0).max().unwrap_or(0) + 2;
    let spaces: Vec<Value> = (0..count)
        .map(|space| {
            let windows: Vec<Value> = plan
                .iter()
                .zip(handles)
                .enumerate()
                .filter(|(_, (p, &handle))| {
                    let hwnd = HWND(handle as *mut core::ffi::c_void);
                    p.0 == space && unsafe { IsWindow(hwnd) }.as_bool()
                })
                .map(|(n, (&(_, x, y, w, h), &handle))| {
                    json!({
                        "type": "window", "id": format!("window-{handle}"), "handle": handle,
                        "title": format!("Test window {}", n + 1), "hasFocus": n == 0,
                        "focusOrder": n, "drawer": n == 3,
                        "rect": if w == 0 { Value::Null }
                            else { json!({"x": x, "y": y, "width": w, "height": h}) },
                    })
                })
                .collect();
            json!({
                "name": (space + 1).to_string(),
                "wallpaper": if space == 1 {
                    json!(r"C:\Windows\Web\Wallpaper\Windows\img0.jpg")
                } else {
                    Value::Null
                },
                "layout": if space == 0 { "scrolling" } else { "dwindle" },
                "isDisplayed": space == 0, "hasFocus": space == 0, "children": windows,
            })
        })
        .collect();
    let shown = std::env::var_os("OVERVIEW_FAKE_SHOWN").is_some();
    json!({"messageType": "client_response", "success": true, "data": {"drawer": true, "claim_swipes": true, "focus_flags": ["--keep-cursor", "--instant"], "overview": {"ready": true, "hidden_count": shown, "minimized": shown}, "layout_cycle": ["dwindle", "scrolling", "columns"], "monitors": [
        {"x": 0, "y": 0, "width": 3120, "height": 2080, "children": spaces}
    ]}})
}

/// The first screen's windows, left for right.
fn mirror(reply: &mut Value) {
    let Some(spaces) = reply["data"]["monitors"][0]["children"].as_array_mut() else {
        return;
    };
    for window in spaces
        .iter_mut()
        .filter_map(|s| s["children"].as_array_mut())
        .flatten()
    {
        let rect = &mut window["rect"];
        if let (Some(x), Some(w)) = (rect["x"].as_i64(), rect["width"].as_i64()) {
            rect["x"] = (3120 - x - w).into();
        }
    }
}

/// The workspaces from the third on moved to a smaller screen on the right.
fn second_screen(reply: &mut Value) {
    let monitors = &mut reply["data"]["monitors"];
    let Some(spaces) = monitors[0]["children"].as_array_mut() else {
        return;
    };
    let mut moved = spaces.split_off(2);
    for window in moved
        .iter_mut()
        .flat_map(|s| s["children"].as_array_mut().into_iter().flatten())
    {
        for (key, offset) in [("x", 3120), ("y", 0), ("width", 0), ("height", 0)] {
            if let Some(n) = window["rect"][key].as_i64() {
                window["rect"][key] = json!(n * 6 / 10 + offset);
            }
        }
    }
    let second = json!({"x": 3120, "y": 0, "width": 1920, "height": 1200, "children": moved});
    if let Some(list) = monitors.as_array_mut() {
        list.push(second);
    }
}
