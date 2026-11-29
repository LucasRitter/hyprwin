use std::cell::RefCell;
use std::mem::size_of;
use std::path::PathBuf;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, Result, w};

use crate::startup;

const CALLBACK: u32 = WM_APP + 1;
const CLASS: PCWSTR = w!("HyprWinTrayWindow");
const STARTUP_ITEM: usize = 5;

pub enum TrayAction {
    ToggleTiling,
    ToggleDiagnostics,
    ToggleAnimations,
    ToggleStartup,
    Exit,
}

#[derive(Default)]
struct State {
    actions: Vec<TrayAction>,
    tiling: bool,
    animations: bool,
    edit: HWND,
    taskbar_created: u32,
}

thread_local! { static STATE: RefCell<State> = RefCell::new(State::default()); }

pub struct Tray {
    window: HWND,
    config_path: Option<PathBuf>,
}

fn icon_data(window: HWND) -> Result<NOTIFYICONDATAW> {
    let mut data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: CALLBACK,
        hIcon: unsafe { LoadIconW(None, IDI_APPLICATION)? },
        ..Default::default()
    };
    for (dst, src) in data.szTip.iter_mut().zip("HyprWin".encode_utf16()) {
        *dst = src;
    }
    Ok(data)
}

impl Tray {
    pub fn new(config_path: Option<PathBuf>) -> Result<Self> {
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let class = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance.into(),
                lpszClassName: CLASS,
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 {
                return Err(windows::core::Error::from_thread());
            }
            STATE.with_borrow_mut(|state| {
                *state = State {
                    taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
                    ..Default::default()
                };
            });
            let window = match CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                CLASS,
                w!("HyprWin Diagnostics"),
                WS_OVERLAPPEDWINDOW,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                700,
                500,
                None,
                None,
                Some(instance.into()),
                None,
            ) {
                Ok(window) => window,
                Err(error) => {
                    let _ = UnregisterClassW(CLASS, Some(instance.into()));
                    return Err(error);
                }
            };
            let tray = Self {
                window,
                config_path,
            };
            let edit = CreateWindowExW(
                WS_EX_CLIENTEDGE,
                w!("EDIT"),
                w!(""),
                WS_CHILD
                    | WS_VISIBLE
                    | WS_VSCROLL
                    | WS_HSCROLL
                    | WINDOW_STYLE(
                        (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL | ES_AUTOHSCROLL) as u32,
                    ),
                0,
                0,
                0,
                0,
                Some(window),
                None,
                Some(instance.into()),
                None,
            )?;
            STATE.with_borrow_mut(|state| state.edit = edit);
            let mut rect = Default::default();
            GetClientRect(window, &mut rect)?;
            let _ = MoveWindow(edit, 0, 0, rect.right, rect.bottom, true);
            if !Shell_NotifyIconW(NIM_ADD, &icon_data(window)?).as_bool() {
                return Err(windows::core::Error::from_thread());
            }
            Ok(tray)
        }
    }

    pub fn take_actions(&mut self) -> Vec<TrayAction> {
        STATE.with_borrow_mut(|state| std::mem::take(&mut state.actions))
    }

    pub fn set_toggles(&self, tiling: bool, animations: bool) {
        STATE.with_borrow_mut(|state| {
            state.tiling = tiling;
            state.animations = animations;
        });
    }

    pub fn toggle_diagnostics(&self) {
        unsafe {
            if self.diagnostics_visible() {
                let _ = ShowWindow(self.window, SW_HIDE);
            } else {
                let _ = ShowWindow(self.window, SW_SHOW);
                let _ = SetForegroundWindow(self.window);
            }
        }
    }

    pub fn toggle_startup(&self) {
        if let Err(error) = startup::toggle(self.config_path.as_deref()) {
            let text: Vec<u16> = format!("Could not change Start on Login.\n\n{error}")
                .encode_utf16()
                .chain([0])
                .collect();
            unsafe {
                MessageBoxW(
                    Some(self.window),
                    PCWSTR(text.as_ptr()),
                    w!("HyprWin"),
                    MB_OK | MB_ICONERROR,
                );
            }
        }
    }

    pub fn diagnostics_visible(&self) -> bool {
        unsafe { IsWindowVisible(self.window).as_bool() }
    }

    pub fn set_diagnostics(&self, text: &str) {
        let text = text.replace("\r\n", "\n").replace('\n', "\r\n");
        let text: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
        let edit = STATE.with_borrow(|state| state.edit);
        unsafe {
            // Preserve the scroll position while the diagnostics refresh.
            const EM_GETFIRSTVISIBLELINE: u32 = 0x00ce;
            const EM_LINESCROLL: u32 = 0x00b6;
            let line = SendMessageW(edit, EM_GETFIRSTVISIBLELINE, None, None).0;
            let _ = SetWindowTextW(edit, PCWSTR(text.as_ptr()));
            let _ = SendMessageW(edit, EM_LINESCROLL, Some(WPARAM(0)), Some(LPARAM(line)));
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            if let Ok(data) = icon_data(self.window) {
                let _ = Shell_NotifyIconW(NIM_DELETE, &data);
            }
            let _ = DestroyWindow(self.window);
            if let Ok(instance) = GetModuleHandleW(None) {
                let _ = UnregisterClassW(CLASS, Some(instance.into()));
            }
        }
        STATE.with_borrow_mut(|state| *state = State::default());
    }
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        if STATE.with_borrow(|state| state.taskbar_created != 0 && message == state.taskbar_created)
        {
            if let Ok(data) = icon_data(window) {
                let _ = Shell_NotifyIconW(NIM_ADD, &data);
            }
            return LRESULT(0);
        }
        match message {
            CALLBACK if lparam.0 as u32 == WM_RBUTTONUP || lparam.0 as u32 == WM_CONTEXTMENU => {
                show_menu(window);
                LRESULT(0)
            }
            WM_COMMAND => {
                let action = match wparam.0 & 0xffff {
                    1 => Some(TrayAction::ToggleTiling),
                    2 => Some(TrayAction::ToggleDiagnostics),
                    3 => Some(TrayAction::ToggleAnimations),
                    4 => Some(TrayAction::Exit),
                    STARTUP_ITEM => Some(TrayAction::ToggleStartup),
                    _ => None,
                };
                if let Some(action) = action {
                    STATE.with_borrow_mut(|state| state.actions.push(action));
                }
                LRESULT(0)
            }
            WM_SIZE => {
                let edit = STATE.with_borrow(|state| state.edit);
                if !edit.is_invalid() {
                    let mut rect = Default::default();
                    if GetClientRect(window, &mut rect).is_ok() {
                        let _ = MoveWindow(edit, 0, 0, rect.right, rect.bottom, true);
                    }
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                let _ = ShowWindow(window, SW_HIDE);
                LRESULT(0)
            }
            _ => DefWindowProcW(window, message, wparam, lparam),
        }
    }
}

fn popup_menu(window: HWND) -> Result<HMENU> {
    unsafe {
        let menu = CreatePopupMenu()?;
        let (tiling, animations) = STATE.with_borrow(|state| (state.tiling, state.animations));
        let checked = |value| if value { MF_CHECKED } else { MF_UNCHECKED };
        let _ = AppendMenuW(menu, MF_STRING | checked(tiling), 1, w!("Toggle Tiling"));
        let _ = AppendMenuW(
            menu,
            MF_STRING | checked(IsWindowVisible(window).as_bool()),
            2,
            w!("Toggle Diagnostics"),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING | checked(animations),
            3,
            w!("Toggle Animations"),
        );
        let startup = match startup::enabled() {
            Ok(enabled) => checked(enabled),
            Err(error) => {
                eprintln!("Could not read Start on Login: {error}");
                MF_GRAYED
            }
        };
        let _ = AppendMenuW(
            menu,
            MF_STRING | startup,
            STARTUP_ITEM,
            w!("Start on Login"),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, 4, w!("Exit"));
        Ok(menu)
    }
}

unsafe fn show_menu(window: HWND) {
    let Ok(menu) = popup_menu(window) else {
        return;
    };
    unsafe {
        let mut point = POINT::default();
        if GetCursorPos(&mut point).is_ok() {
            let _ = SetForegroundWindow(window);
            let _ = TrackPopupMenu(menu, TPM_RIGHTBUTTON, point.x, point.y, None, window, None);
            let _ = PostMessageW(Some(window), WM_NULL, WPARAM(0), LPARAM(0));
        }
        let _ = DestroyMenu(menu);
    }
}
