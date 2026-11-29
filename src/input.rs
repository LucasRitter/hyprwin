use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::{
    ERROR_HOTKEY_ALREADY_REGISTERED, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, HOT_KEY_MODIFIERS, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
    KEYEVENTF_KEYUP, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey,
    SendInput, UnregisterHotKey, VIRTUAL_KEY, VK_CONTROL, VK_LBUTTON, VK_LWIN, VK_MENU, VK_RWIN,
    VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::BOOL;

use crate::config::{Action, Binding};
use crate::layout::{Direction, WindowId};

pub enum Event {
    Action(Action),
    DragStart {
        id: WindowId,
        cursor: (i32, i32),
        modifier: bool,
    },
    ResizeStart {
        id: WindowId,
        edges: [Option<Direction>; 2],
    },
    DragEnd {
        cursor: (i32, i32),
    },
    Quit,
}

#[derive(Default)]
struct DragInput {
    windows: HashSet<WindowId>,
    native_down: Option<(WindowId, Event)>,
    native_gesture: bool,
    native_release: Option<(i32, i32)>,
    modifier_drag: bool,
    events: Vec<Event>,
    fallback_keys: HashMap<(u32, u32), Action>,
    pressed_keys: HashSet<u32>,
}

thread_local! {
    static DRAG: RefCell<DragInput> = RefCell::new(DragInput::default());
}

static QUIT: AtomicBool = AtomicBool::new(false);

pub struct Input {
    hotkeys: HashMap<i32, Action>,
    move_hook: HWINEVENTHOOK,
    mouse_hook: Option<HHOOK>,
    keyboard_hook: Option<HHOOK>,
}

impl Input {
    pub fn new(bindings: &[Binding]) -> Result<Self, Box<dyn std::error::Error>> {
        QUIT.store(false, Ordering::Relaxed);
        unsafe { SetConsoleCtrlHandler(Some(console), true)? };
        let mut input = Self {
            hotkeys: HashMap::new(),
            move_hook: HWINEVENTHOOK::default(),
            mouse_hook: None,
            keyboard_hook: None,
        };
        unsafe {
            // Create this thread's queue before registering thread hotkeys and hooks.
            let mut message = MSG::default();
            let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
            let module = GetModuleHandleW(None)?;
            input.mouse_hook = Some(SetWindowsHookExW(
                WH_MOUSE_LL,
                Some(mouse),
                Some(module.into()),
                0,
            )?);
            input.move_hook = SetWinEventHook(
                EVENT_SYSTEM_MOVESIZESTART,
                EVENT_SYSTEM_MOVESIZEEND,
                None,
                Some(native_move),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            );
            if input.move_hook.is_invalid() {
                return Err(windows::core::Error::from_thread().into());
            }
            for (index, binding) in bindings.iter().enumerate() {
                let id = i32::try_from(index + 1)?;
                match RegisterHotKey(
                    None,
                    id,
                    HOT_KEY_MODIFIERS(binding.modifiers) | MOD_NOREPEAT,
                    binding.key,
                ) {
                    Ok(()) => {
                        input.hotkeys.insert(id, binding.action);
                    }
                    Err(error) if error.code() == ERROR_HOTKEY_ALREADY_REGISTERED.to_hresult() => {
                        DRAG.with_borrow_mut(|state| {
                            state
                                .fallback_keys
                                .insert((binding.modifiers, binding.key), binding.action);
                        });
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            if DRAG.with_borrow(|state| !state.fallback_keys.is_empty()) {
                input.keyboard_hook = Some(SetWindowsHookExW(
                    WH_KEYBOARD_LL,
                    Some(keyboard),
                    Some(module.into()),
                    0,
                )?);
            }
        }
        Ok(input)
    }

    pub fn set_draggable(&mut self, ids: impl IntoIterator<Item = WindowId>) {
        DRAG.with_borrow_mut(|drag| {
            drag.windows.clear();
            drag.windows.extend(ids);
            if drag.windows.is_empty() {
                drag.native_down = None;
                drag.native_gesture = false;
                drag.native_release = None;
            }
        });
    }

    pub fn poll(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        let mut message = MSG::default();
        while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() } {
            events.append(&mut DRAG.with_borrow_mut(|drag| std::mem::take(&mut drag.events)));
            match message.message {
                WM_HOTKEY => {
                    if let Some(action) = self.hotkeys.get(&(message.wParam.0 as i32)) {
                        events.push(Event::Action(*action));
                    }
                }
                WM_QUIT => events.push(Event::Quit),
                _ => unsafe {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                },
            }
        }
        events.append(&mut DRAG.with_borrow_mut(|drag| std::mem::take(&mut drag.events)));
        if QUIT.swap(false, Ordering::Relaxed) {
            events.push(Event::Quit);
        }
        events
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        unsafe {
            if let Some(hook) = self.mouse_hook {
                let _ = UnhookWindowsHookEx(hook);
            }
            if let Some(hook) = self.keyboard_hook {
                let _ = UnhookWindowsHookEx(hook);
            }
            if !self.move_hook.is_invalid() {
                let _ = UnhookWinEvent(self.move_hook);
            }
            for id in self.hotkeys.keys() {
                let _ = UnregisterHotKey(None, *id);
            }
            let _ = SetConsoleCtrlHandler(Some(console), false);
        }
        DRAG.with_borrow_mut(|drag| *drag = DragInput::default());
    }
}

unsafe extern "system" fn console(kind: u32) -> BOOL {
    let handled = matches!(kind, CTRL_C_EVENT | CTRL_BREAK_EVENT);
    if handled {
        QUIT.store(true, Ordering::Relaxed);
    }
    handled.into()
}

unsafe extern "system" fn mouse(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        match wparam.0 as u32 {
            WM_LBUTTONDOWN => {
                let point = unsafe { (*(lparam.0 as *const MSLLHOOKSTRUCT)).pt };
                let hwnd = unsafe { GetAncestor(WindowFromPoint(point), GA_ROOT) };
                let id = hwnd.0 as WindowId;
                DRAG.with_borrow_mut(|drag| drag.native_down = None);
                if DRAG.with_borrow(|drag| drag.windows.contains(&id)) {
                    let position = (point.x, point.y);
                    if key_down(VK_LWIN.0) || key_down(VK_RWIN.0) {
                        DRAG.with_borrow_mut(|drag| {
                            drag.modifier_drag = true;
                            drag.events.push(Event::DragStart {
                                id,
                                cursor: position,
                                modifier: true,
                            });
                        });
                        mask_modifier_menu();
                        return LRESULT(1);
                    }
                    let packed = (point.x as u16 as u32) | ((point.y as u16 as u32) << 16);
                    let mut hit = 0;
                    // Bound the wait for unresponsive apps.
                    let query = unsafe {
                        SendMessageTimeoutW(
                            hwnd,
                            WM_NCHITTEST,
                            WPARAM(0),
                            LPARAM(packed as i32 as isize),
                            SMTO_ABORTIFHUNG | SMTO_BLOCK,
                            12,
                            Some(&mut hit),
                        )
                    };
                    if query.0 != 0
                        && let Some(event) = native_gesture(id, position, hit as u32)
                    {
                        DRAG.with_borrow_mut(|drag| drag.native_down = Some((id, event)));
                    }
                }
            }
            WM_LBUTTONUP => {
                let point = unsafe { (*(lparam.0 as *const MSLLHOOKSTRUCT)).pt };
                let cursor = (point.x, point.y);
                let suppressed = DRAG.with_borrow_mut(|drag| {
                    if std::mem::take(&mut drag.modifier_drag) {
                        drag.events.push(Event::DragEnd { cursor });
                        true
                    } else {
                        if drag.native_gesture {
                            drag.native_release = Some(cursor);
                        }
                        false
                    }
                });
                if suppressed {
                    return LRESULT(1);
                }
            }
            _ => {}
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn keyboard(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let key = unsafe { (*(lparam.0 as *const KBDLLHOOKSTRUCT)).vkCode };
        let mut mask_menu = false;
        let suppress = match wparam.0 as u32 {
            WM_KEYDOWN | WM_SYSKEYDOWN => DRAG.with_borrow_mut(|state| {
                if state.pressed_keys.contains(&key) {
                    return true;
                }
                let modifiers = modifiers();
                if let Some(action) = state.fallback_keys.get(&(modifiers, key)).copied() {
                    state.pressed_keys.insert(key);
                    state.events.push(Event::Action(action));
                    mask_menu = modifiers & (MOD_WIN | MOD_ALT).0 != 0;
                    return true;
                }
                false
            }),
            WM_KEYUP | WM_SYSKEYUP => DRAG.with_borrow_mut(|state| state.pressed_keys.remove(&key)),
            _ => false,
        };
        if suppress {
            if mask_menu {
                mask_modifier_menu();
            }
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

fn mask_modifier_menu() {
    // An intercepted chord looks like a bare Win or Alt press to the shell.
    // Send an unassigned virtual key so releasing the modifier does not open a menu.
    let press = KEYBDINPUT {
        wVk: VIRTUAL_KEY(0xe8),
        ..Default::default()
    };
    let release = KEYBDINPUT {
        dwFlags: KEYEVENTF_KEYUP,
        ..press
    };
    let input = [press, release].map(|key| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: key },
    });
    unsafe { SendInput(&input, size_of::<INPUT>() as i32) };
}

fn modifiers() -> u32 {
    [
        (key_down(VK_MENU.0), MOD_ALT),
        (key_down(VK_CONTROL.0), MOD_CONTROL),
        (key_down(VK_SHIFT.0), MOD_SHIFT),
        (key_down(VK_LWIN.0) || key_down(VK_RWIN.0), MOD_WIN),
    ]
    .into_iter()
    .filter(|(down, _)| *down)
    .fold(0, |mask, (_, modifier)| mask | modifier.0)
}

unsafe extern "system" fn native_move(
    _: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    _: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    DRAG.with_borrow_mut(|drag| match event {
        EVENT_SYSTEM_MOVESIZESTART => {
            if let Some((id, event)) = drag.native_down.take()
                && id == hwnd.0 as WindowId
            {
                drag.native_gesture = true;
                drag.native_release = None;
                drag.events.push(event);
            }
        }
        EVENT_SYSTEM_MOVESIZEEND if std::mem::take(&mut drag.native_gesture) => {
            let cursor = drag.native_release.take().unwrap_or_else(cursor);
            drag.events.push(Event::DragEnd { cursor });
        }
        _ => {}
    });
}

fn native_gesture(id: WindowId, cursor: (i32, i32), hit: u32) -> Option<Event> {
    use Direction::{Down, Left, Right, Up};
    let edges = match hit {
        HTCAPTION => {
            return Some(Event::DragStart {
                id,
                cursor,
                modifier: false,
            });
        }
        HTLEFT => [Some(Left), None],
        HTRIGHT => [Some(Right), None],
        HTTOP => [None, Some(Up)],
        HTBOTTOM => [None, Some(Down)],
        HTTOPLEFT => [Some(Left), Some(Up)],
        HTTOPRIGHT => [Some(Right), Some(Up)],
        HTBOTTOMLEFT => [Some(Left), Some(Down)],
        HTBOTTOMRIGHT => [Some(Right), Some(Down)],
        _ => return None,
    };
    Some(Event::ResizeStart { id, edges })
}

pub fn cursor() -> (i32, i32) {
    let mut point = POINT::default();
    let _ = unsafe { GetCursorPos(&mut point) };
    (point.x, point.y)
}

pub fn left_down() -> bool {
    // Windows does not update the async button state for an intercepted press.
    DRAG.with_borrow(|drag| drag.modifier_drag) || key_down(VK_LBUTTON.0)
}

fn key_down(key: u16) -> bool {
    (unsafe { GetAsyncKeyState(i32::from(key)) }) < 0
}

pub struct Borderless {
    hwnd: HWND,
    process: u32,
    style: isize,
}

impl Borderless {
    pub fn enter(id: WindowId) -> Option<Self> {
        let hwnd = HWND(id as *mut _);
        let mut process = 0;
        unsafe {
            if GetWindowThreadProcessId(hwnd, Some(&mut process)) == 0 {
                return None;
            }
            let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
            let new_style = style & !((WS_CAPTION.0 | WS_THICKFRAME.0) as isize);
            if SetWindowLongPtrW(hwnd, GWL_STYLE, new_style) == 0 {
                return None;
            }
            refresh_frame(hwnd);
            Some(Self {
                hwnd,
                process,
                style,
            })
        }
    }
}

impl Drop for Borderless {
    fn drop(&mut self) {
        let mut process = 0;
        unsafe {
            if GetWindowThreadProcessId(self.hwnd, Some(&mut process)) != 0
                && process == self.process
            {
                let style = GetWindowLongPtrW(self.hwnd, GWL_STYLE);
                let frame = (WS_CAPTION.0 | WS_THICKFRAME.0) as isize;
                SetWindowLongPtrW(
                    self.hwnd,
                    GWL_STYLE,
                    (style & !frame) | (self.style & frame),
                );
                refresh_frame(self.hwnd);
            }
        }
    }
}

fn refresh_frame(hwnd: HWND) {
    let _ = unsafe {
        SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED
                | SWP_NOSIZE
                | SWP_NOMOVE
                | SWP_NOZORDER
                | SWP_NOACTIVATE
                | SWP_ASYNCWINDOWPOS,
        )
    };
}
