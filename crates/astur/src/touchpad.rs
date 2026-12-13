//! Four-finger horizontal swipe on a precision touchpad (`touchpad_swipe`),
//! read as raw HID input. Windows still runs its own four-finger gesture, so
//! that one has to be set to "Nothing" in Windows Settings.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU8, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use windows::core::w;
use windows::Win32::Devices::HumanInterfaceDevice::*;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Fraction of the pad's width that moves one whole workspace.
const FULL: f32 = 0.35;
/// Travel before a swipe is recognised.
const START: f32 = 0.03;
/// Released past this much of the way, the switch happens.
const COMMIT: f32 = 0.35;
/// A flick: this fast (workspaces per second) commits from nearly anywhere.
const FLICK: f32 = 1.2;

#[derive(Debug, PartialEq)]
pub enum Event {
    /// +1 = next workspace (fingers moved left, as Windows desktops).
    Start(i32),
    /// Released: whether the switch stays.
    End(bool),
    /// A vertical swipe, on release, under the same commit rule: +1 down,
    /// -1 up.
    Vertical(i32),
    /// Where the fingers are in that swipe, in percent of its travel; 0 as it
    /// is recognised.
    VerticalMove(i32, u8),
    /// Released short of the commit rule.
    VerticalCancel(i32),
}

/// Where the fingers are, shared with the slide that follows them.
static PROGRESS: AtomicU32 = AtomicU32::new(0);
/// 0 = fingers down, 1 = released and switching, 2 = released and going back.
static ENDED: AtomicU8 = AtomicU8::new(0);
static ENABLED: AtomicBool = AtomicBool::new(false);
static HWND_SINK: AtomicIsize = AtomicIsize::new(0);

pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// 0.0 = the workspace left, 1.0 = the new one.
pub fn progress() -> f32 {
    f32::from_bits(PROGRESS.load(Ordering::Relaxed))
}

/// None while the fingers are down, then whether the switch stays.
pub fn released() -> Option<bool> {
    match ENDED.load(Ordering::Acquire) {
        0 => None,
        v => Some(v == 1),
    }
}

#[derive(Clone, Copy)]
pub struct Contact {
    pub id: u32,
    /// Both 0..1 across the pad.
    pub x: f32,
    pub y: f32,
}

#[derive(Default)]
pub struct Gesture {
    last: HashMap<u32, (f32, f32)>,
    dx: f32,
    dy: f32,
    dir: i32,
    /// Vertical or finished: ignore until every finger is up.
    spent: bool,
    tracking: bool,
    pub progress: f32,
    speed: f32,
    at: u64,
    /// The vertical swipe under way (+1 down, -1 up, 0 none), with its own
    /// travel, so that it never moves `progress`, which a slide may still be
    /// reading.
    vertical: i32,
    vertical_progress: f32,
    /// Last percent told.
    vertical_percent: u8,
}

impl Gesture {
    fn finish(&mut self) -> Event {
        let commit = self.progress >= COMMIT || (self.speed >= FLICK && self.progress > 0.05);
        self.dir = 0;
        self.spent = true;
        self.tracking = false;
        Event::End(commit)
    }

    fn finish_vertical(&mut self) -> Option<Event> {
        let commit = self.vertical_progress >= COMMIT
            || (self.speed >= FLICK && self.vertical_progress > 0.05);
        let dir = std::mem::take(&mut self.vertical);
        self.spent = true;
        self.tracking = false;
        Some(if commit {
            Event::Vertical(dir)
        } else {
            Event::VerticalCancel(dir)
        })
    }

    /// One complete touch frame at `now` (ms).
    pub fn feed(&mut self, contacts: &[Contact], now: u64) -> Option<Event> {
        let count = contacts.len();
        // Mean movement of the fingers present in this frame and the last one.
        let (mut mx, mut my, mut n) = (0.0f32, 0.0f32, 0u32);
        for c in contacts {
            if let Some((x, y)) = self.last.get(&c.id) {
                mx += c.x - x;
                my += c.y - y;
                n += 1;
            }
        }
        if n > 0 {
            mx /= n as f32;
            my /= n as f32;
        }
        self.last = contacts.iter().map(|c| (c.id, (c.x, c.y))).collect();
        let dt = now.saturating_sub(self.at);
        self.at = now;

        if self.dir != 0 {
            if count < 3 {
                let event = self.finish();
                self.spent = count > 0;
                return Some(event);
            }
            self.dx += mx;
            let progress = (-(self.dir as f32) * self.dx / FULL).clamp(0.0, 1.0);
            if dt > 0 {
                let speed = (progress - self.progress) * 1000.0 / dt as f32;
                self.speed = 0.5 * self.speed + 0.5 * speed;
            }
            self.progress = progress;
            return None;
        }
        if self.vertical != 0 {
            if count < 3 {
                let event = self.finish_vertical();
                self.spent = count > 0;
                return event;
            }
            self.dy += my;
            let progress = (self.vertical as f32 * self.dy / FULL).clamp(0.0, 1.0);
            if dt > 0 {
                let speed = (progress - self.vertical_progress) * 1000.0 / dt as f32;
                self.speed = 0.5 * self.speed + 0.5 * speed;
            }
            self.vertical_progress = progress;
            let percent = (progress * 100.0).round() as u8;
            if percent == self.vertical_percent {
                return None;
            }
            self.vertical_percent = percent;
            return Some(Event::VerticalMove(self.vertical, percent));
        }
        if count == 0 {
            self.spent = false;
            self.tracking = false;
            return None;
        }
        if self.spent || count != 4 {
            // A fifth finger or a lifted one before the start: not this gesture.
            if self.tracking {
                self.tracking = false;
                self.spent = true;
            }
            return None;
        }
        if !self.tracking {
            self.tracking = true;
            (self.dx, self.dy) = (0.0, 0.0);
            return None;
        }
        self.dx += mx;
        self.dy += my;
        if self.dx.abs() >= START && self.dx.abs() > 1.5 * self.dy.abs() {
            self.dir = if self.dx < 0.0 { 1 } else { -1 };
            // The slide starts where the fingers are now: no jump.
            self.dx = 0.0;
            self.progress = 0.0;
            self.speed = 0.0;
            return Some(Event::Start(self.dir));
        }
        // Clearly vertical (a pad's y grows toward the user). As early as a
        // horizontal one, and from where the fingers are: no jump.
        if self.dy.abs() >= START && self.dy.abs() > 1.5 * self.dx.abs() {
            self.vertical = if self.dy > 0.0 { 1 } else { -1 };
            self.dy = 0.0;
            self.vertical_progress = 0.0;
            self.vertical_percent = 0;
            self.speed = 0.0;
            return Some(Event::VerticalMove(self.vertical, 0));
        }
        if self.dy.abs() >= 3.0 * START {
            self.spent = true;
            self.tracking = false;
        }
        None
    }

    /// The touchpad went quiet mid-swipe.
    pub fn stall(&mut self) -> Option<Event> {
        self.last.clear();
        if self.vertical != 0 {
            let event = self.finish_vertical();
            self.spent = false;
            return event;
        }
        (self.dir != 0).then(|| {
            let event = self.finish();
            self.spent = false;
            event
        })
    }
}

struct Device {
    preparsed: Vec<u64>,
    /// Link collections that describe one finger each.
    fingers: Vec<u16>,
    x_range: (i32, i32),
    y_range: (i32, i32),
    /// Contacts of the frame being assembled (large frames span reports).
    frame: Vec<Contact>,
    expected: usize,
    seen: usize,
}

struct State {
    devices: HashMap<isize, Option<Device>>,
    gesture: Gesture,
    sink: fn(Event),
    last_report: Instant,
    epoch: Instant,
}
static STATE: Mutex<Option<State>> = Mutex::new(None);

unsafe fn open_device(handle: HANDLE) -> Option<Device> {
    let mut size = 0u32;
    GetRawInputDeviceInfoW(handle, RIDI_PREPARSEDDATA, None, &mut size);
    if size == 0 {
        return None;
    }
    let mut preparsed = vec![0u64; (size as usize).div_ceil(8)];
    let got = GetRawInputDeviceInfoW(
        handle,
        RIDI_PREPARSEDDATA,
        Some(preparsed.as_mut_ptr().cast()),
        &mut size,
    );
    if got == u32::MAX {
        return None;
    }
    let data = PHIDP_PREPARSED_DATA(preparsed.as_ptr() as isize);
    let mut caps = HIDP_CAPS::default();
    if HidP_GetCaps(data, &mut caps).is_err() {
        return None;
    }
    let mut len = caps.NumberInputValueCaps;
    let mut values = vec![HIDP_VALUE_CAPS::default(); usize::from(len)];
    if HidP_GetValueCaps(HidP_Input, values.as_mut_ptr(), &mut len, data).is_err() {
        return None;
    }
    let mut fingers = Vec::new();
    let (mut x_range, mut y_range) = ((0, 0), (0, 0));
    for v in &values[..usize::from(len)] {
        let usage = if v.IsRange.as_bool() {
            v.Anonymous.Range.UsageMin
        } else {
            v.Anonymous.NotRange.Usage
        };
        match (v.UsagePage, usage) {
            (0x01, 0x30) => {
                x_range = (v.LogicalMin, v.LogicalMax);
                fingers.push(v.LinkCollection);
            }
            (0x01, 0x31) => y_range = (v.LogicalMin, v.LogicalMax),
            _ => {}
        }
    }
    fingers.sort_unstable();
    fingers.dedup();
    (x_range.1 > x_range.0 && y_range.1 > y_range.0 && !fingers.is_empty()).then_some(Device {
        preparsed,
        fingers,
        x_range,
        y_range,
        frame: Vec::new(),
        expected: 0,
        seen: 0,
    })
}

/// Add one HID report to `device`'s frame; true when the frame is complete.
unsafe fn read_report(device: &mut Device, report: &mut [u8]) -> bool {
    let data = PHIDP_PREPARSED_DATA(device.preparsed.as_ptr() as isize);
    let value = |page: u16, link: u16, usage: u16, report: &[u8]| {
        let mut v = 0u32;
        HidP_GetUsageValue(HidP_Input, page, link, usage, &mut v, data, report)
            .is_ok()
            .then_some(v)
    };
    let Some(count) = value(0x0D, 0, 0x54, report) else {
        return false;
    };
    if count > 0 {
        device.frame.clear();
        device.expected = count as usize;
        device.seen = 0;
    }
    let norm = |v: u32, (lo, hi): (i32, i32)| (v as i32 - lo) as f32 / (hi - lo) as f32;
    let fingers = device.fingers.clone();
    for link in fingers {
        if device.seen >= device.expected {
            break;
        }
        device.seen += 1;
        let mut usages = [0u16; 8];
        let mut len = usages.len() as u32;
        let tip = HidP_GetUsages(
            HidP_Input,
            0x0D,
            link,
            usages.as_mut_ptr(),
            &mut len,
            data,
            report,
        )
        .is_ok()
            && usages[..(len as usize).min(usages.len())].contains(&0x42);
        if !tip {
            continue;
        }
        if let (Some(id), Some(x), Some(y)) = (
            value(0x0D, link, 0x51, report),
            value(0x01, link, 0x30, report),
            value(0x01, link, 0x31, report),
        ) {
            device.frame.push(Contact {
                id,
                x: norm(x, device.x_range),
                y: norm(y, device.y_range),
            });
        }
    }
    device.seen >= device.expected
}

fn publish(state: &mut State, event: Option<Event>) {
    PROGRESS.store(state.gesture.progress.to_bits(), Ordering::Relaxed);
    let Some(event) = event else {
        return;
    };
    match event {
        Event::Start(_) => ENDED.store(0, Ordering::Release),
        Event::End(commit) => ENDED.store(if commit { 1 } else { 2 }, Ordering::Release),
        Event::Vertical(_) | Event::VerticalMove(..) | Event::VerticalCancel(_) => {}
    }
    (state.sink)(event);
}

unsafe fn on_input(lparam: LPARAM) {
    let input = HRAWINPUT(lparam.0 as *mut c_void);
    let header = std::mem::size_of::<RAWINPUTHEADER>() as u32;
    let mut size = 0u32;
    GetRawInputData(input, RID_INPUT, None, &mut size, header);
    if size == 0 {
        return;
    }
    let mut buf = vec![0u64; (size as usize).div_ceil(8)];
    if GetRawInputData(
        input,
        RID_INPUT,
        Some(buf.as_mut_ptr().cast()),
        &mut size,
        header,
    ) == u32::MAX
    {
        return;
    }
    let raw = buf.as_mut_ptr().cast::<RAWINPUT>();
    if (*raw).header.dwType != RIM_TYPEHID.0 {
        return;
    }
    let handle = (*raw).header.hDevice;
    let hid = std::ptr::addr_of_mut!((*raw).data.hid);
    let (each, reports) = ((*hid).dwSizeHid as usize, (*hid).dwCount as usize);
    let bytes = std::ptr::addr_of_mut!((*hid).bRawData).cast::<u8>();
    let mut guard = STATE.lock().unwrap();
    let Some(state) = guard.as_mut() else {
        return;
    };
    let now = state.epoch.elapsed().as_millis() as u64;
    for i in 0..reports {
        let report = std::slice::from_raw_parts_mut(bytes.add(i * each), each);
        let device = state
            .devices
            .entry(handle.0 as isize)
            .or_insert_with(|| unsafe { open_device(handle) });
        let Some(device) = device else {
            return;
        };
        if !read_report(device, report) {
            continue;
        }
        let frame = std::mem::take(&mut device.frame);
        device.expected = 0;
        state.last_report = Instant::now();
        let event = state.gesture.feed(&frame, now);
        publish(state, event);
    }
}

unsafe extern "system" fn sink_wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_INPUT && ENABLED.load(Ordering::Relaxed) {
        on_input(lp);
    } else if msg == WM_TIMER {
        if let Some(state) = STATE.lock().unwrap().as_mut() {
            if state.last_report.elapsed().as_millis() > 500 {
                let event = state.gesture.stall();
                if event.is_some() {
                    publish(state, event);
                }
            }
        }
    }
    DefWindowProcW(h, msg, wp, lp)
}

/// Listen for swipes and hand them to `sink`. Never returns while it works.
pub fn run(sink: fn(Event)) {
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else {
            return;
        };
        let class = w!("astur_touchpad");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(sink_wndproc),
            hInstance: module.into(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);
        *STATE.lock().unwrap() = Some(State {
            devices: HashMap::new(),
            gesture: Gesture::default(),
            sink,
            last_report: Instant::now(),
            epoch: Instant::now(),
        });
        let instance: windows::Win32::Foundation::HINSTANCE = module.into();
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class,
            w!(""),
            WINDOW_STYLE::default(),
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            None,
            instance,
            None,
        ) else {
            return;
        };
        HWND_SINK.store(hwnd.0 as isize, Ordering::Relaxed);
        let devices = [RAWINPUTDEVICE {
            usUsagePage: 0x0D,
            usUsage: 0x05,
            dwFlags: RIDEV_INPUTSINK,
            hwndTarget: hwnd,
        }];
        if RegisterRawInputDevices(&devices, std::mem::size_of::<RAWINPUTDEVICE>() as u32).is_err()
        {
            return;
        }
        SetTimer(hwnd, 1, 200, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fingers(n: u32, x: f32, y: f32) -> Vec<Contact> {
        (0..n)
            .map(|id| Contact {
                id,
                x: x + id as f32 * 0.1,
                y,
            })
            .collect()
    }

    fn swipe(g: &mut Gesture, to: f32, steps: u32, ms: u64) -> Vec<Event> {
        let mut out = Vec::new();
        for i in 0..=steps {
            let x = 0.5 + (to - 0.5) * i as f32 / steps as f32;
            out.extend(g.feed(&fingers(4, x, 0.5), u64::from(i) * ms));
        }
        out
    }

    #[test]
    fn a_long_swipe_left_goes_to_the_next_workspace() {
        let mut g = Gesture::default();
        assert_eq!(swipe(&mut g, 0.2, 30, 20), [Event::Start(1)]);
        assert!(g.progress > 0.6);
        assert_eq!(g.feed(&[], 700), Some(Event::End(true)));
    }

    #[test]
    fn a_short_slow_swipe_goes_back() {
        let mut g = Gesture::default();
        assert_eq!(swipe(&mut g, 0.58, 20, 100), [Event::Start(-1)]);
        assert_eq!(g.feed(&[], 2_100), Some(Event::End(false)));
    }

    #[test]
    fn a_three_finger_swipe_is_ignored() {
        let mut g = Gesture::default();
        for i in 0..20 {
            let x = 0.6 - i as f32 * 0.02;
            assert_eq!(g.feed(&fingers(3, x, 0.5), 400 + i * 10), None);
        }
    }

    /// Four fingers from (0.3, 0.2) moved by (`dx`, `dy`), then lifted.
    fn drag(g: &mut Gesture, dx: f32, dy: f32, ms: u64) -> Vec<Event> {
        let mut out = Vec::new();
        for i in 0..=20 {
            let t = i as f32 / 20.0;
            out.extend(g.feed(&fingers(4, 0.3 + dx * t, 0.2 + dy * t), i * ms));
        }
        // Only the fingers' place is told before the lift.
        assert!(out
            .iter()
            .all(|e| !matches!(e, Event::Vertical(_) | Event::VerticalCancel(_))));
        out.retain(|e| !matches!(e, Event::VerticalMove(..)));
        out.extend(g.feed(&[], 21 * ms));
        out
    }

    #[test]
    fn a_vertical_swipe_is_told_once_on_release() {
        let mut g = Gesture::default();
        assert_eq!(drag(&mut g, 0.02, -0.2, 20), [Event::Vertical(-1)]);
        assert_eq!(drag(&mut g, 0.02, 0.5, 20), [Event::Vertical(1)]);
        assert_eq!(g.progress, 0.0, "a slide's progress is left alone");
        assert_eq!(g.feed(&[], 500), None);
        // Once more, after every finger was up.
        assert_eq!(drag(&mut g, 0.0, 0.4, 20), [Event::Vertical(1)]);
    }

    #[test]
    fn a_slight_vertical_swipe_or_a_diagonal_says_nothing() {
        for (dx, dy, ms) in [(0.0, -0.1, 100), (0.0, 0.1, 100), (0.3, 0.3, 20)] {
            let mut g = Gesture::default();
            let out = drag(&mut g, dx, dy, ms);
            let told = out.iter().any(|e| matches!(e, Event::Vertical(_)));
            assert!(!told, "{dx} {dy}: {out:?}");
        }
        // Drawn back up before the lift: followed both ways, then cancelled.
        let mut g = Gesture::default();
        let told: Vec<Event> = [0.2, 0.2, 0.25, 0.3, 0.45, 0.3, 0.25, 0.25]
            .into_iter()
            .enumerate()
            .filter_map(|(i, y)| g.feed(&fingers(4, 0.3, y), i as u64 * 100))
            .collect();
        assert_eq!(told[0], Event::VerticalMove(1, 0), "no jump");
        assert!(told.contains(&Event::VerticalMove(1, 57)), "{told:?}");
        assert_eq!(told.last(), Some(&Event::VerticalMove(1, 0)));
        assert_eq!(g.feed(&[], 900), Some(Event::VerticalCancel(1)));
    }

    #[test]
    fn lifting_fingers_one_by_one_neither_jumps_nor_restarts() {
        let mut g = Gesture::default();
        swipe(&mut g, 0.2, 30, 20);
        let before = g.progress;
        assert_eq!(g.feed(&fingers(3, 0.2, 0.5), 640), None);
        assert!((g.progress - before).abs() < 0.001);
        assert!(matches!(
            g.feed(&fingers(2, 0.2, 0.5), 660),
            Some(Event::End(true))
        ));
        assert_eq!(g.feed(&fingers(4, 0.2, 0.5), 680), None, "until all are up");
    }
}
