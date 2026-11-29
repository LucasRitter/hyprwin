use std::{collections::HashMap, mem::size_of, path::Path};

use crate::{
    config::{Edge, StickyRule},
    layout::{Rect, WindowId},
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, HWND, LPARAM, RECT},
        Graphics::{
            Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
            Gdi::{
                DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplayMonitors, EnumDisplaySettingsW,
                GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO,
                MONITORINFOEXW, MonitorFromWindow,
            },
        },
        Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
        System::Threading::{
            GetCurrentProcessId, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
            PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
        },
        UI::WindowsAndMessaging::{
            EnumWindows, GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetClassNameW, GetForegroundWindow,
            GetWindow, GetWindowLongW, GetWindowPlacement, GetWindowRect, GetWindowThreadProcessId,
            IsIconic, IsWindow, IsWindowVisible, IsZoomed, SW_HIDE, SW_SHOWMINNOACTIVE, SW_SHOWNA,
            SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOZORDER, SetForegroundWindow,
            SetWindowPlacement, SetWindowPos, ShowWindow, WINDOWPLACEMENT, WS_CAPTION,
            WS_EX_DLGMODALFRAME, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_THICKFRAME,
        },
    },
    core::{BOOL, PCWSTR, PWSTR},
};

#[derive(Clone, Copy, Debug)]
pub struct Monitor {
    pub id: usize,
    pub screen: Rect,
    pub work: Rect,
    pub refresh_hz: Option<u32>,
}
pub struct StickyWindow {
    pub id: WindowId,
    pub monitor: usize,
    pub edge: Edge,
    pub bounds: Option<Rect>,
}
#[derive(Clone, Debug)]
pub struct Window {
    pub id: WindowId,
    pub process_id: u32,
    pub monitor: usize,
    pub exe: String,
    pub minimized: bool,
    pub maximized: bool,
    pub visible: bool,
}
#[derive(Clone)]
pub struct Placement(WINDOWPLACEMENT);

#[derive(Clone, Copy, Debug)]
pub struct WindowState {
    pub visible: bool,
    pub cloaked: bool,
    pub minimized: bool,
}

pub fn window_state(id: WindowId) -> Option<WindowState> {
    unsafe {
        let h = hwnd(id);
        if !IsWindow(Some(h)).as_bool() {
            return None;
        }
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(
            h,
            DWMWA_CLOAKED,
            &mut cloaked as *mut _ as *mut _,
            size_of::<u32>() as u32,
        );
        Some(WindowState {
            visible: IsWindowVisible(h).as_bool(),
            cloaked: cloaked != 0,
            minimized: IsIconic(h).as_bool(),
        })
    }
}

fn hwnd(id: WindowId) -> HWND {
    HWND(id as *mut _)
}
fn from_rect(r: RECT) -> Rect {
    Rect {
        x: r.left,
        y: r.top,
        width: r.right - r.left,
        height: r.bottom - r.top,
    }
}

pub fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn callback(
        monitor: HMONITOR,
        _: HDC,
        _: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo).as_bool() } {
            let mut mode = DEVMODEW {
                dmSize: size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            let refresh_hz = unsafe {
                EnumDisplaySettingsW(
                    PCWSTR(info.szDevice.as_ptr()),
                    ENUM_CURRENT_SETTINGS,
                    &mut mode,
                )
            }
            .as_bool()
            .then_some(mode.dmDisplayFrequency)
            .filter(|&hz| hz > 1);
            unsafe { &mut *(data.0 as *mut Vec<Monitor>) }.push(Monitor {
                id: monitor.0 as usize,
                screen: from_rect(info.monitorInfo.rcMonitor),
                work: from_rect(info.monitorInfo.rcWork),
                refresh_hz,
            });
        }
        BOOL(1)
    }
    let mut result = Vec::new();
    if !unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(callback),
            LPARAM(&mut result as *mut _ as isize),
        )
        .as_bool()
    } {
        eprintln!("Could not enumerate monitors");
    }
    result
}

// A failed process or token query is excluded: elevation must be known before managing it.
fn process_info(pid: u32, require_unelevated: bool) -> Option<String> {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let result = (|| {
            if require_unelevated {
                let mut token = HANDLE::default();
                OpenProcessToken(process, TOKEN_QUERY, &mut token).ok()?;
                let mut elevation = TOKEN_ELEVATION::default();
                let mut size = 0;
                let queried = GetTokenInformation(
                    token,
                    TokenElevation,
                    Some(&mut elevation as *mut _ as *mut _),
                    size_of::<TOKEN_ELEVATION>() as u32,
                    &mut size,
                )
                .is_ok();
                let _ = CloseHandle(token);
                if !queried || elevation.TokenIsElevated != 0 {
                    return None;
                }
            }
            let mut name = vec![0u16; 32768];
            let mut len = name.len() as u32;
            QueryFullProcessImageNameW(
                process,
                PROCESS_NAME_WIN32,
                PWSTR(name.as_mut_ptr()),
                &mut len,
            )
            .ok()?;
            let path = String::from_utf16_lossy(&name[..len as usize]);
            Some(Path::new(&path).file_name()?.to_string_lossy().into_owned())
        })();
        let _ = CloseHandle(process);
        result
    }
}

pub fn windows() -> Vec<Window> {
    #[derive(Default)]
    struct Context {
        windows: Vec<Window>,
        processes: HashMap<u32, Option<String>>,
    }
    unsafe extern "system" fn callback(h: HWND, data: LPARAM) -> BOOL {
        let context = unsafe { &mut *(data.0 as *mut Context) };
        unsafe {
            let style = GetWindowLongW(h, GWL_STYLE) as u32;
            let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
            if style & WS_CAPTION.0 != WS_CAPTION.0
                || style & WS_THICKFRAME.0 == 0
                || ex & (WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0 | WS_EX_DLGMODALFRAME.0) != 0
                || GetWindow(h, GW_OWNER).is_ok()
            {
                return BOOL(1);
            }
            let mut cloaked = 0u32;
            if DwmGetWindowAttribute(
                h,
                DWMWA_CLOAKED,
                &mut cloaked as *mut _ as *mut _,
                size_of::<u32>() as u32,
            )
            .is_ok()
                && cloaked != 0
            {
                return BOOL(1);
            }
            let mut pid = 0;
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid == 0 || pid == GetCurrentProcessId() {
                return BOOL(1);
            }
            let Some(exe) = context
                .processes
                .entry(pid)
                .or_insert_with(|| process_info(pid, true))
                .clone()
            else {
                return BOOL(1);
            };
            context.windows.push(Window {
                id: h.0 as usize,
                process_id: pid,
                monitor: MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST).0 as usize,
                exe,
                minimized: IsIconic(h).as_bool(),
                maximized: IsZoomed(h).as_bool(),
                visible: IsWindowVisible(h).as_bool(),
            });
        }
        BOOL(1)
    }
    let mut context = Context::default();
    if let Err(error) =
        unsafe { EnumWindows(Some(callback), LPARAM(&mut context as *mut _ as isize)) }
    {
        eprintln!("Could not enumerate windows: {error}");
    }
    context.windows
}

pub fn sticky_windows(rules: &[StickyRule]) -> Vec<StickyWindow> {
    if rules.is_empty() {
        return Vec::new();
    }
    struct Context<'a> {
        rules: &'a [StickyRule],
        windows: Vec<StickyWindow>,
        processes: HashMap<u32, Option<String>>,
    }
    unsafe extern "system" fn callback(h: HWND, data: LPARAM) -> BOOL {
        let context = unsafe { &mut *(data.0 as *mut Context<'_>) };
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        if pid == 0 || pid == unsafe { GetCurrentProcessId() } {
            return BOOL(1);
        }
        let Some(exe) = context
            .processes
            .entry(pid)
            .or_insert_with(|| process_info(pid, false))
        else {
            return BOOL(1);
        };
        let mut matches = context
            .rules
            .iter()
            .filter(|rule| rule.exe.eq_ignore_ascii_case(exe));
        let Some(first) = matches.next() else {
            return BOOL(1);
        };
        let rule = if first.class.is_some() {
            let mut class = [0u16; 256];
            let length = unsafe { GetClassNameW(h, &mut class) } as usize;
            let class = String::from_utf16_lossy(&class[..length]);
            std::iter::once(first).chain(matches).find(|rule| {
                rule.class
                    .as_ref()
                    .is_none_or(|expected| expected.eq_ignore_ascii_case(&class))
            })
        } else {
            Some(first)
        };
        if let Some(rule) = rule {
            let id = h.0 as WindowId;
            let bounds = window_state(id)
                .filter(|state| state.visible && !state.minimized && !state.cloaked)
                .and_then(|_| rect(id));
            context.windows.push(StickyWindow {
                id,
                monitor: unsafe { MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST) }.0 as usize,
                edge: rule.edge,
                bounds,
            });
        }
        BOOL(1)
    }
    let mut context = Context {
        rules,
        windows: Vec::new(),
        processes: HashMap::new(),
    };
    if let Err(error) =
        unsafe { EnumWindows(Some(callback), LPARAM(&mut context as *mut _ as isize)) }
    {
        eprintln!("Could not enumerate sticky windows: {error}");
    }
    context.windows
}

pub fn foreground() -> Option<WindowId> {
    let h = unsafe { GetForegroundWindow() };
    (!h.0.is_null()).then_some(h.0 as usize)
}
pub fn focus(id: WindowId) -> bool {
    let focused = unsafe { SetForegroundWindow(hwnd(id)).as_bool() };
    if !focused {
        eprintln!("Could not focus window {id:#x}");
    }
    focused
}
pub fn is_window(id: WindowId) -> bool {
    unsafe { IsWindow(Some(hwnd(id))).as_bool() }
}
pub fn rect(id: WindowId) -> Option<Rect> {
    unsafe {
        let mut raw = RECT::default();
        if DwmGetWindowAttribute(
            hwnd(id),
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut raw as *mut _ as *mut _,
            size_of::<RECT>() as u32,
        )
        .is_err()
        {
            GetWindowRect(hwnd(id), &mut raw).ok()?;
        }
        Some(from_rect(raw))
    }
}
pub fn is_app_fullscreen(id: WindowId) -> bool {
    unsafe {
        let h = hwnd(id);
        let style = GetWindowLongW(h, GWL_STYLE) as u32;
        if style & WS_CAPTION.0 == WS_CAPTION.0 && style & WS_POPUP.0 == 0 {
            return false;
        }
        let monitor = MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return false;
        }
        let screen = info.rcMonitor;
        // Some borderless popups retain caption flags and extend one pixel past the monitor.
        rect(id).is_some_and(|frame| {
            frame.x.abs_diff(screen.left) <= 1
                && frame.y.abs_diff(screen.top) <= 1
                && (frame.x + frame.width).abs_diff(screen.right) <= 1
                && (frame.y + frame.height).abs_diff(screen.bottom) <= 1
        })
    }
}
pub fn move_window(id: WindowId, target: Rect) {
    unsafe {
        let mut raw = RECT::default();
        if GetWindowRect(hwnd(id), &mut raw).is_err() {
            return;
        }
        let outer = from_rect(raw);
        let frame = rect(id).unwrap_or(outer);
        let x = target.x + outer.x - frame.x;
        let y = target.y + outer.y - frame.y;
        let width = target.width + outer.width - frame.width;
        let height = target.height + outer.height - frame.height;
        if let Err(error) = SetWindowPos(
            hwnd(id),
            None,
            x,
            y,
            width.max(1),
            height.max(1),
            SWP_NOACTIVATE | SWP_NOZORDER,
        ) {
            eprintln!("Could not move window {id:#x}: {error}");
        }
    }
}
pub fn show(id: WindowId, visible: bool) -> bool {
    unsafe {
        let hwnd = hwnd(id);
        if IsWindowVisible(hwnd).as_bool() != visible {
            let command = if !visible {
                SW_HIDE
            } else if IsIconic(hwnd).as_bool() {
                SW_SHOWMINNOACTIVE
            } else {
                SW_SHOWNA
            };
            return ShowWindow(hwnd, command).as_bool() != visible;
        }
    }
    false
}
pub fn restore(id: WindowId) {
    let Some(Placement(mut placement)) = capture(id) else {
        return;
    };
    placement.showCmd = SW_SHOWNOACTIVATE.0 as u32;
    restore_placement(id, &Placement(placement));
}
pub fn capture(id: WindowId) -> Option<Placement> {
    let mut placement = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    unsafe {
        GetWindowPlacement(hwnd(id), &mut placement).ok()?;
    }
    Some(Placement(placement))
}
pub fn restore_placement(id: WindowId, placement: &Placement) {
    if let Err(error) = unsafe { SetWindowPlacement(hwnd(id), &placement.0) } {
        eprintln!("Could not restore window {id:#x}: {error}");
    }
}
