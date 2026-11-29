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
        id: WindowId,
        cursor: (i32, i32),
    },
    Quit,
}

#[derive(Default)]
struct DragInput {
    windows: HashSet<WindowId>,
    native_down: Option<(NativeGesture, Event)>,
    native_gesture: Option<NativeGesture>,
    modifier_drag: Option<WindowId>,
    events: Vec<Event>,
    fallback_keys: HashMap<(u32, u32), Action>,
    pressed_keys: HashSet<u32>,
}

struct NativeGesture {
    id: WindowId,
    release: Option<(i32, i32)>,
}

impl DragInput {
    fn native_move(&mut self, event: u32, id: WindowId) {
        match event {
            EVENT_SYSTEM_MOVESIZESTART
                if self
                    .native_down
                    .as_ref()
                    .is_some_and(|(gesture, _)| gesture.id == id) =>
            {
                let (gesture, start) = self.native_down.take().unwrap();
                self.native_gesture = Some(gesture);
                self.events.push(start);
            }
            EVENT_SYSTEM_MOVESIZEEND
                if self
                    .native_gesture
                    .as_ref()
                    .is_some_and(|gesture| gesture.id == id) =>
            {
                let gesture = self.native_gesture.take().unwrap();
                self.events.push(Event::DragEnd {
                    id,
                    cursor: gesture.release.unwrap_or_else(cursor),
                });
            }
            _ => {}
        }
    }

    fn release(&mut self, cursor: (i32, i32)) -> bool {
        if let Some(id) = self.modifier_drag.take() {
            self.events.push(Event::DragEnd { id, cursor });
            return true;
        }
        // The low-level mouse hook can observe release before the queued move-start event.
        if let Some(gesture) = self
            .native_down
            .as_mut()
            .map(|(gesture, _)| gesture)
            .or(self.native_gesture.as_mut())
        {
            gesture.release = Some(cursor);
        }
        false
    }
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
                drag.native_gesture = None;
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
                            drag.modifier_drag = Some(id);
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
                        DRAG.with_borrow_mut(|drag| {
                            drag.native_down = Some((NativeGesture { id, release: None }, event));
                        });
                    }
                }
            }
            WM_LBUTTONUP => {
                let point = unsafe { (*(lparam.0 as *const MSLLHOOKSTRUCT)).pt };
                let cursor = (point.x, point.y);
                let suppressed = DRAG.with_borrow_mut(|drag| drag.release(cursor));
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
    DRAG.with_borrow_mut(|drag| drag.native_move(event, hwnd.0 as WindowId));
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
    DRAG.with_borrow(|drag| drag.modifier_drag.is_some()) || key_down(VK_LBUTTON.0)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_drag_keeps_release_when_move_notifications_arrive_late() {
        let mut drag = DragInput {
            native_down: Some((
                NativeGesture {
                    id: 1,
                    release: None,
                },
                native_gesture(1, (500, 0), HTCAPTION).unwrap(),
            )),
            ..DragInput::default()
        };
        drag.native_move(EVENT_SYSTEM_MOVESIZESTART, 2);
        assert!(!drag.release((-500, 40)));
        drag.native_move(EVENT_SYSTEM_MOVESIZESTART, 1);
        drag.native_move(EVENT_SYSTEM_MOVESIZEEND, 2);
        assert_eq!(drag.events.len(), 1);
        drag.native_move(EVENT_SYSTEM_MOVESIZEEND, 1);
        assert!(matches!(
            drag.events.as_slice(),
            [
                Event::DragStart {
                    id: 1,
                    modifier: false,
                    ..
                },
                Event::DragEnd {
                    id: 1,
                    cursor: (-500, 40)
                }
            ]
        ));
    }
}
