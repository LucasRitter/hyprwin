#![cfg(windows)]

use std::{
    fs::{self, File},
    io::Write,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use windows::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, HWND, LPARAM, POINT, RECT, WPARAM},
        Graphics::{
            Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
            Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO},
        },
        System::{
            LibraryLoader::GetModuleHandleW, Pipes::WaitNamedPipeW, Threading::GetCurrentThreadId,
        },
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
            Input::KeyboardAndMouse::{
                GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
                KEYEVENTF_KEYUP, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
                MOUSEEVENTF_MOVE, MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT, SendInput, VK_LBUTTON,
                VK_LWIN,
            },
            WindowsAndMessaging::*,
        },
    },
    core::{BOOL, HSTRING, w},
};

const EXE: &str = env!("CARGO_BIN_EXE_hyprwin");
const TIMEOUT: Duration = Duration::from_secs(4);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const FIXTURE_CHANGE: u32 = WM_APP + 1;
const TILE_GAP: i32 = 32;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Clone, Copy)]
struct Display {
    bounds: RECT,
    work: RECT,
}

fn displays() -> Result<[Display; 2]> {
    unsafe extern "system" fn collect(
        monitor: HMONITOR,
        _: HDC,
        _: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetMonitorInfoW(monitor, &mut info).as_bool() } {
            unsafe { &mut *(data.0 as *mut Vec<Display>) }.push(Display {
                bounds: info.rcMonitor,
                work: info.rcWork,
            });
        }
        true.into()
    }
    let mut found = Vec::<Display>::new();
    unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(collect),
            LPARAM(&mut found as *mut _ as isize),
        )
        .ok()?;
    }
    if found.len() < 2 {
        return Err("the desktop test requires two active monitors".into());
    }
    Ok([found[0], found[1]])
}

#[derive(Clone, Copy)]
enum Change {
    Open(RECT),
    Close(usize),
    Show(usize, SHOW_WINDOW_CMD),
    Resize(usize, i32, i32),
    SetFrame(usize, WINDOW_STYLE, RECT),
}

struct Fixture {
    requests: mpsc::Sender<Change>,
    replies: mpsc::Receiver<windows::core::Result<usize>>,
    thread: thread::JoinHandle<()>,
    thread_id: u32,
}

impl Fixture {
    fn start() -> Result<Self> {
        let (requests, queue) = mpsc::channel();
        let (results, replies) = mpsc::channel();
        let (ready, registered) = mpsc::channel();
        let thread = thread::spawn(move || {
            let class = w!("HyprWinDesktopFuzzFixture");
            let instance = unsafe { GetModuleHandleW(None).expect("fixture module") };
            unsafe extern "system" fn window_proc(
                window: HWND,
                message: u32,
                w: windows::Win32::Foundation::WPARAM,
                l: LPARAM,
            ) -> windows::Win32::Foundation::LRESULT {
                if message == WM_NCCALCSIZE
                    && unsafe { GetWindowLongW(window, GWL_STYLE) as u32 } & WS_POPUP.0 != 0
                {
                    return windows::Win32::Foundation::LRESULT(0);
                }
                unsafe { DefWindowProcW(window, message, w, l) }
            }
            let description = WNDCLASSW {
                hInstance: instance.into(),
                lpszClassName: class,
                lpfnWndProc: Some(window_proc),
                ..Default::default()
            };
            if unsafe { RegisterClassW(&description) } == 0 {
                return;
            }
            let mut windows = Vec::new();
            let mut message = MSG::default();
            unsafe {
                let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
            }
            if ready.send(unsafe { GetCurrentThreadId() }).is_err() {
                return;
            }
            while unsafe { GetMessageW(&mut message, None, 0, 0).0 } > 0 {
                if message.message != FIXTURE_CHANGE {
                    unsafe { DispatchMessageW(&message) };
                    continue;
                }
                let Ok(action) = queue.try_recv() else {
                    break;
                };
                let result = match action {
                    Change::Open(area) => unsafe {
                        CreateWindowExW(
                            WINDOW_EX_STYLE::default(),
                            class,
                            w!("HyprWin desktop test"),
                            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                            area.left + 100,
                            area.top + 100,
                            520,
                            380,
                            None,
                            None,
                            Some(instance.into()),
                            None,
                        )
                        .map(|window| {
                            windows.push(window);
                            window.0 as usize
                        })
                    },
                    Change::Close(id) => {
                        let window = hwnd(id);
                        windows.retain(|&item| item != window);
                        unsafe { DestroyWindow(window).map(|()| id) }
                    }
                    Change::Show(id, command) => {
                        let _ = unsafe { ShowWindow(hwnd(id), command) };
                        Ok(id)
                    }
                    Change::Resize(id, width, height) => unsafe {
                        SetWindowPos(
                            hwnd(id),
                            None,
                            0,
                            0,
                            width,
                            height,
                            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                        )
                        .map(|()| id)
                    },
                    Change::SetFrame(id, style, bounds) => unsafe {
                        SetWindowLongW(hwnd(id), GWL_STYLE, (style | WS_VISIBLE).0 as i32);
                        SetWindowPos(
                            hwnd(id),
                            None,
                            bounds.left,
                            bounds.top,
                            bounds.right - bounds.left,
                            bounds.bottom - bounds.top,
                            SWP_FRAMECHANGED | SWP_NOZORDER | SWP_NOACTIVATE,
                        )
                        .map(|()| id)
                    },
                };
                if results.send(result).is_err() {
                    break;
                }
            }
            for window in windows {
                let _ = unsafe { DestroyWindow(window) };
            }
        });
        Ok(Self {
            requests,
            replies,
            thread,
            thread_id: registered.recv_timeout(TIMEOUT)?,
        })
    }

    fn change(&self, action: Change) -> Result<usize> {
        self.requests.send(action)?;
        unsafe { PostThreadMessageW(self.thread_id, FIXTURE_CHANGE, WPARAM(0), LPARAM(0))? };
        Ok(self.replies.recv_timeout(TIMEOUT)??)
    }

    fn finish(self) {
        let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        let cutoff = Instant::now() + TIMEOUT;
        while !self.thread.is_finished() && Instant::now() < cutoff {
            thread::sleep(Duration::from_millis(10));
        }
        if self.thread.is_finished() {
            let _ = self.thread.join();
        }
    }
}

fn hwnd(id: usize) -> HWND {
    HWND(id as *mut _)
}

fn rect(id: usize) -> Result<RECT> {
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd(id), &mut rect)? };
    Ok(rect)
}

fn visible_rect(id: usize) -> Result<RECT> {
    let mut visible = RECT::default();
    unsafe {
        DwmGetWindowAttribute(
            hwnd(id),
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut visible as *mut RECT).cast(),
            size_of::<RECT>() as u32,
        )?;
    }
    Ok(visible)
}

fn move_pointer(x: i32, y: i32) -> Result<()> {
    unsafe { SetCursorPos(x, y)? };
    Ok(())
}

fn mouse(flags: windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS) -> bool {
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dwFlags: flags,
                ..Default::default()
            },
        },
    };
    unsafe { SendInput(&[input], size_of::<INPUT>() as i32) == 1 }
}

fn drag_pointer(x: i32, y: i32) -> Result<()> {
    let normalize = |point: i32, origin: i32, length: i32| {
        ((i64::from(point - origin) * 65536 + 32768) / i64::from(length.max(1))) as i32
    };
    let data = unsafe {
        MOUSEINPUT {
            dx: normalize(
                x,
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
            ),
            dy: normalize(
                y,
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            ),
            dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
            ..Default::default()
        }
    };
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: data },
    };
    if unsafe { SendInput(&[input], size_of::<INPUT>() as i32) } != 1 {
        return Err("could not move the pointer during a drag".into());
    }
    Ok(())
}

fn modifier(release: bool) -> bool {
    let input = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VK_LWIN,
                dwFlags: if release {
                    KEYEVENTF_KEYUP
                } else {
                    Default::default()
                },
                ..Default::default()
            },
        },
    };
    unsafe { SendInput(&[input], size_of::<INPUT>() as i32) == 1 }
}

fn drag(id: usize, to: (i32, i32), modified: bool, resize: bool) -> Result<()> {
    let window = hwnd(id);
    struct RestoreStack(HWND);
    impl Drop for RestoreStack {
        fn drop(&mut self) {
            let _ = unsafe {
                SetWindowPos(
                    self.0,
                    Some(HWND_NOTOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                )
            };
        }
    }
    let _stack = RestoreStack(window);
    unsafe {
        SetWindowPos(
            window,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )?;
    }
    let _ = unsafe { SetForegroundWindow(window) };
    let cutoff = Instant::now() + Duration::from_millis(700);
    let from = loop {
        let area = rect(id)?;
        let candidates = (0..24).map(|offset| {
            if resize {
                ((area.left + area.right) / 2, area.top + offset)
            } else {
                ((area.left + area.right) / 2, area.top + 19 + offset)
            }
        });
        let expected = if resize { HTTOP } else { HTCAPTION };
        let point = candidates.clone().find(|&(x, y)| unsafe {
            if GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) != window {
                return false;
            }
            let packed = (x as u16 as u32) | ((y as u16 as u32) << 16);
            let mut hit = 0;
            let responded = SendMessageTimeoutW(
                window,
                WM_NCHITTEST,
                WPARAM(0),
                LPARAM(packed as i32 as isize),
                SMTO_ABORTIFHUNG | SMTO_BLOCK,
                30,
                Some(&mut hit),
            );
            responded.0 != 0 && hit == expected as usize
        });
        if let Some(point) = point {
            break point;
        }
        if Instant::now() >= cutoff {
            return Err(
                format!("no unobstructed gesture start on fixture {id:#x} in {area:?}").into(),
            );
        }
        thread::sleep(Duration::from_millis(25));
    };
    move_pointer(from.0, from.1)?;
    if unsafe { GetAsyncKeyState(i32::from(VK_LBUTTON.0)) } < 0 {
        return Err("the pointer button is already pressed".into());
    }
    if modified && !modifier(false) {
        return Err("could not press the drag modifier".into());
    }
    let moved = (|| -> Result<()> {
        thread::sleep(Duration::from_millis(30));
        if !mouse(MOUSEEVENTF_LEFTDOWN) {
            return Err("could not press the pointer button".into());
        }
        thread::sleep(Duration::from_millis(30));
        for step in 1..=12 {
            drag_pointer(
                from.0 + (to.0 - from.0) * step / 12,
                from.1 + (to.1 - from.1) * step / 12,
            )?;
            thread::sleep(Duration::from_millis(18));
        }
        let cutoff = Instant::now() + Duration::from_millis(750);
        loop {
            let mut point = POINT::default();
            unsafe { GetCursorPos(&mut point)? };
            if (point.x - to.0).abs() <= 1 && (point.y - to.1).abs() <= 1 {
                break;
            }
            if Instant::now() >= cutoff {
                return Err(
                    format!("pointer did not reach {to:?}; last point was {point:?}").into(),
                );
            }
            drag_pointer(to.0, to.1)?;
            thread::sleep(Duration::from_millis(15));
        }
        thread::sleep(Duration::from_millis(50));
        Ok(())
    })();
    let released = mouse(MOUSEEVENTF_LEFTUP);
    let modifier_released = !modified || modifier(true);
    moved?;
    if !released || !modifier_released {
        return Err("could not release the drag input".into());
    }
    Ok(())
}

struct Manager(Child);

impl Manager {
    fn start(folder: &Path, name: &str) -> Result<Self> {
        let child = Command::new(EXE)
            .args(["--config"])
            .arg(folder.join("config.lua"))
            .args(["--only-pid", &std::process::id().to_string()])
            .env("RUST_BACKTRACE", "full")
            .creation_flags(CREATE_NO_WINDOW)
            .stdout(File::create(folder.join(format!("{name}.stdout")))?)
            .stderr(File::create(folder.join(format!("{name}.stderr")))?)
            .spawn()?;
        Ok(Self(child))
    }

    fn running(&mut self) -> Result<()> {
        match self.0.try_wait()? {
            Some(status) => Err(format!("HyprWin exited with {status}").into()),
            None => Ok(()),
        }
    }

    fn command(&mut self, words: &[&str]) -> Result<String> {
        self.running()?;
        let mut command = Command::new(EXE)
            .arg("send")
            .args(words)
            .creation_flags(CREATE_NO_WINDOW)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let cutoff = Instant::now() + TIMEOUT;
        while command.try_wait()?.is_none() {
            if let Err(error) = self.running() {
                let _ = command.kill();
                let _ = command.wait();
                return Err(error);
            }
            if Instant::now() >= cutoff {
                let _ = command.kill();
                let _ = command.wait();
                return Err(format!("IPC timed out for {}", words.join(" ")).into());
            }
            thread::sleep(Duration::from_millis(8));
        }
        let output = command.wait_with_output()?;
        let response = String::from_utf8(output.stdout)?;
        self.running()?;
        if !response.starts_with("{\"ok\":") {
            return Err(format!(
                "invalid IPC reply for {}: {}",
                words.join(" "),
                String::from_utf8_lossy(&output.stderr)
            )
            .into());
        }
        Ok(response)
    }

    fn ready(&mut self) -> Result<()> {
        let cutoff = Instant::now() + TIMEOUT;
        loop {
            self.running()?;
            match self.command(&["status"]) {
                Ok(status) if status.starts_with("{\"ok\":true,") => return Ok(()),
                Err(error) if Instant::now() >= cutoff => return Err(error),
                _ if Instant::now() >= cutoff => return Err("HyprWin did not become ready".into()),
                _ => thread::sleep(Duration::from_millis(30)),
            }
        }
    }
}

impl Drop for Manager {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[derive(Clone, Copy, Debug)]
enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

impl Edge {
    fn pointer(self, area: RECT) -> (i32, i32) {
        let middle_x = (area.left + area.right) / 2;
        let middle_y = (area.top + area.bottom) / 2;
        match self {
            Self::Left => (area.left + 10, middle_y),
            Self::Right => (area.right - 11, middle_y),
            Self::Top => (middle_x, area.top + 10),
            Self::Bottom => (middle_x, area.bottom - 11),
        }
    }

    fn half(self, mut area: RECT) -> RECT {
        match self {
            Self::Left => area.right = area.left + (area.right - area.left - TILE_GAP) / 2,
            Self::Right => area.left += (area.right - area.left - TILE_GAP) / 2 + TILE_GAP,
            Self::Top => area.bottom = area.top + (area.bottom - area.top - TILE_GAP) / 2,
            Self::Bottom => area.top += (area.bottom - area.top - TILE_GAP) / 2 + TILE_GAP,
        }
        area
    }
}

fn expect_placement(
    manager: &mut Manager,
    id: usize,
    expected: RECT,
    matches: impl Fn(RECT, RECT) -> bool,
) -> Result<()> {
    let cutoff = Instant::now() + TIMEOUT;
    let mut stable_since = None;
    loop {
        manager.running()?;
        let actual = visible_rect(id)?;
        if matches(actual, expected) {
            if stable_since.get_or_insert_with(Instant::now).elapsed() >= Duration::from_millis(45)
            {
                return Ok(());
            }
        } else {
            stable_since = None;
        }
        if Instant::now() >= cutoff {
            return Err(format!("window {id:#x} expected {expected:?}, got {actual:?}").into());
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn expect_rect(manager: &mut Manager, id: usize, expected: RECT) -> Result<()> {
    expect_placement(manager, id, expected, |actual, expected| {
        [
            actual.left - expected.left,
            actual.top - expected.top,
            actual.right - expected.right,
            actual.bottom - expected.bottom,
        ]
        .into_iter()
        .all(|offset| offset.abs() <= 2)
    })
}

fn exercise(
    manager: &mut Manager,
    fixture: &Fixture,
    displays: [Display; 2],
    seed: u64,
    steps: usize,
    actions: &mut File,
) -> Result<()> {
    manager.ready()?;
    let moving = fixture.change(Change::Open(displays[0].work))?;
    expect_rect(manager, moving, displays[0].work)?;
    writeln!(actions, "enter and exit app fullscreen on display 0")?;
    let display = displays[0];
    let neighbor = fixture.change(Change::Open(display.work))?;
    let (first, second) =
        if display.work.right - display.work.left >= display.work.bottom - display.work.top {
            (Edge::Left, Edge::Right)
        } else {
            (Edge::Top, Edge::Bottom)
        };
    let tile = first.half(display.work);
    let neighbor_tile = second.half(display.work);
    expect_rect(manager, moving, tile)?;
    expect_rect(manager, neighbor, neighbor_tile)?;
    let mut oversized = display.bounds;
    oversized.right += 1;
    for (style, bounds) in [
        (WS_POPUP, display.bounds),
        (WS_POPUP | WS_OVERLAPPEDWINDOW, oversized),
    ] {
        fixture.change(Change::SetFrame(moving, style, bounds))?;
        // Wait through multiple layout passes before checking the fullscreen bounds.
        thread::sleep(Duration::from_millis(600));
        expect_rect(manager, moving, bounds)?;
        expect_rect(manager, neighbor, neighbor_tile)?;
        fixture.change(Change::SetFrame(moving, WS_OVERLAPPEDWINDOW, display.work))?;
        expect_rect(manager, moving, tile)?;
    }
    fixture.change(Change::Close(neighbor))?;
    expect_rect(manager, moving, display.work)?;
    writeln!(actions, "app fullscreen and tile restoration passed")?;
    for modified in [false, true] {
        for (index, display) in [(1, displays[1]), (0, displays[0])] {
            let work = display.work;
            let center = ((work.left + work.right) / 2, (work.top + work.bottom) / 2);
            writeln!(
                actions,
                "drag to center of display {index}, modifier = {modified}"
            )?;
            drag(moving, center, modified, false)?;
            expect_rect(manager, moving, work)?;
        }
    }
    let neighbor = fixture.change(Change::Open(displays[1].work))?;
    let target = displays[1];
    expect_rect(manager, neighbor, target.work)?;
    drag(neighbor, Edge::Left.pointer(target.bounds), true, false)?;
    expect_rect(manager, neighbor, Edge::Left.half(target.work))?;
    writeln!(actions, "drag above the left-snapped neighbor on display 1")?;
    let above = (
        target.work.left + (target.work.right - target.work.left) / 4,
        target.work.top + (target.work.bottom - target.work.top) / 8,
    );
    drag(moving, above, false, false)?;
    expect_rect(manager, moving, Edge::Top.half(target.work))?;
    expect_rect(manager, neighbor, Edge::Bottom.half(target.work))?;
    fixture.change(Change::Close(moving))?;
    fixture.change(Change::Close(neighbor))?;

    let anchor = fixture.change(Change::Open(displays[0].work))?;
    writeln!(actions, "open anchor on display 0")?;
    expect_rect(manager, anchor, displays[0].work)?;
    for reverse_modifier in [false, true] {
        for (step, edge) in [Edge::Left, Edge::Right, Edge::Top, Edge::Bottom]
            .into_iter()
            .enumerate()
        {
            let index = (step + 1) % 2;
            let display = displays[index];
            let modified = (step % 2 != 0) ^ reverse_modifier;
            writeln!(
                actions,
                "drag anchor to {edge:?} on display {index}, modifier = {modified}"
            )?;
            drag(anchor, edge.pointer(display.bounds), modified, false)?;
            expect_rect(manager, anchor, edge.half(display.work))?;
        }
    }
    let sibling = fixture.change(Change::Open(displays[0].work))?;
    writeln!(actions, "open sibling on display 0 and resize anchor")?;
    expect_rect(manager, sibling, Edge::Top.half(displays[0].work))?;
    let area = visible_rect(anchor)?;
    let mut resized = false;
    for attempt in 1..=2 {
        writeln!(actions, "native resize attempt {attempt}")?;
        let gesture = drag(
            anchor,
            ((area.left + area.right) / 2, area.top + 145),
            false,
            true,
        );
        if let Err(error) = gesture {
            writeln!(actions, "resize input: {error}")?;
            continue;
        }
        let cutoff = Instant::now() + Duration::from_secs(1);
        while Instant::now() < cutoff {
            manager.running()?;
            let anchored = visible_rect(anchor)?;
            let other = visible_rect(sibling)?;
            if anchored.top >= area.top + 80 && (anchored.top - other.bottom - TILE_GAP).abs() <= 3
            {
                resized = true;
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        if resized {
            break;
        }
    }
    if !resized {
        let width = area.right - area.left;
        let height = area.bottom - area.top;
        let message =
            "Native resize did not settle; exercising an application-driven resize instead.";
        println!("{message}");
        writeln!(actions, "{message}")?;
        fixture.change(Change::Resize(anchor, width - 140, height - 110))?;
        manager.command(&["status"])?;
    }
    let mut children = vec![sibling];
    let mut state = seed;
    for step in 0..steps {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        let choice = (state >> 32) as usize;
        let screen = choice % 2;
        let index = choice % children.len().max(1);
        let operation = (choice >> 4) % 10;
        if children.is_empty() || (operation == 0 && children.len() < 10) {
            writeln!(actions, "{step}: open on display {screen}")?;
            children.push(fixture.change(Change::Open(displays[screen].work))?);
        } else {
            let id = children[index];
            match operation {
                1 => {
                    writeln!(actions, "{step}: close window slot {index}")?;
                    fixture.change(Change::Close(children.swap_remove(index)))?;
                }
                2..=5 => {
                    let show = [SW_MINIMIZE, SW_RESTORE, SW_HIDE, SW_SHOW][operation - 2];
                    writeln!(
                        actions,
                        "{step}: visibility operation {operation} on window slot {index}"
                    )?;
                    fixture.change(Change::Show(id, show))?;
                }
                6 | 7 => {
                    let workspace = if operation == 6 { "1" } else { "2" };
                    writeln!(actions, "{step}: switch workspace {workspace}")?;
                    manager.command(&["workspace", workspace])?;
                }
                8 if unsafe { IsWindowVisible(hwnd(anchor)).as_bool() }
                    && unsafe { GetWindowLongW(hwnd(anchor), GWL_STYLE) as u32 } & WS_CAPTION.0
                        == WS_CAPTION.0 =>
                {
                    let edge =
                        [Edge::Left, Edge::Right, Edge::Top, Edge::Bottom][(choice >> 8) % 4];
                    let modified = choice & 8 != 0;
                    writeln!(
                        actions,
                        "{step}: drag anchor to {edge:?} on display {screen}, modifier = {modified}"
                    )?;
                    drag(
                        anchor,
                        edge.pointer(displays[screen].bounds),
                        modified,
                        false,
                    )?;
                    expect_placement(manager, anchor, displays[screen].work, |rect, work| {
                        rect.left >= work.left - 2
                            && rect.top >= work.top - 2
                            && rect.right <= work.right + 2
                            && rect.bottom <= work.bottom + 2
                    })?;
                }
                _ => {
                    writeln!(actions, "{step}: toggle fullscreen")?;
                    manager.command(&["toggle-fullscreen"])?;
                }
            }
        }
        manager.command(&["status"])?;
        thread::sleep(Duration::from_millis(24));
    }
    Ok(())
}

fn check_for_running_instance() -> Result<()> {
    let output = Command::new(EXE)
        .arg("pipe-name")
        .creation_flags(CREATE_NO_WINDOW)
        .output()?;
    if !output.status.success() {
        return Err("could not determine the HyprWin pipe name".into());
    }
    let name = String::from_utf8(output.stdout)?;
    match unsafe { WaitNamedPipeW(&HSTRING::from(name.trim()), 1).ok() } {
        Err(error) if error.code() == ERROR_FILE_NOT_FOUND.to_hresult() => Ok(()),
        _ => Err("start the desktop test with HyprWin closed".into()),
    }
}

fn run() -> Result<()> {
    check_for_running_instance()?;
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)? };
    let displays = displays()?;
    let mut cursor = POINT::default();
    unsafe { GetCursorPos(&mut cursor)? };
    let seed =
        std::env::var("HYPRWIN_FUZZ_SEED").map_or(Ok(63753), |value| value.parse::<u64>())?;
    let steps =
        std::env::var("HYPRWIN_FUZZ_STEPS").map_or(Ok(160), |value| value.parse::<usize>())?;
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let folder: PathBuf =
        std::env::temp_dir().join(format!("hyprwin-desktop-{}-{stamp}", std::process::id()));
    fs::create_dir(&folder)?;
    fs::write(
        folder.join("config.lua"),
        format!(
            r#"return {{
        inner_gap = {TILE_GAP}, outer_gap = 0, animation_duration_ms = 120,
        bindings = {{{{modifiers = {{"ctrl", "alt", "shift"}}, key = "f11", action = "exit"}}}}
    }}"#
        ),
    )?;
    let mut actions = File::create(folder.join("actions.log"))?;
    writeln!(actions, "seed={seed} steps={steps}")?;
    let fixture = Fixture::start()?;
    let result = (|| {
        let mut manager = Manager::start(&folder, "original")?;
        exercise(&mut manager, &fixture, displays, seed, steps, &mut actions)
    })();
    let _ = move_pointer(cursor.x, cursor.y);
    fixture.finish();
    if let Err(error) = result {
        let recovery = Manager::start(&folder, "restart").and_then(|mut manager| manager.ready());
        return Err(format!(
            "{error}; restart: {recovery:?}; replay with HYPRWIN_FUZZ_SEED={seed} and HYPRWIN_FUZZ_STEPS={steps}; logs: {}",
            folder.display()
        ).into());
    }
    drop(actions);
    fs::remove_dir_all(&folder)?;
    println!(
        "Desktop fuzz passed with seed {seed}, {steps} operations, and 13 cross-monitor drops"
    );
    Ok(())
}

#[test]
#[ignore = "requires an unlocked two-monitor Windows desktop; moves the pointer"]
fn desktop_fuzz() -> Result<()> {
    run()
}
