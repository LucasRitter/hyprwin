use crate::animation::{self, FrameClock};
use crate::config::{Action, Config, ConfigWatch, Edge};
use crate::input::{self, Borderless, Event, Input};
use crate::ipc;
use crate::layout::{Direction, Layout, Rect, TileSlot, WindowId};
use crate::platform;
use crate::tray::{Tray, TrayAction};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write;
use std::time::{Duration, Instant};
use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::IsZoomed};

const HIDDEN_GRACE: Duration = Duration::from_millis(500);
const SNAP_EDGE_PIXELS: i32 = 16;

fn screen_edge(screen: Rect, (x, y): (i32, i32)) -> Option<Direction> {
    if !screen.contains(x, y) {
        return None;
    }
    [
        (x - screen.x, Direction::Left),
        (screen.width - 1 - (x - screen.x), Direction::Right),
        (y - screen.y, Direction::Up),
        (screen.height - 1 - (y - screen.y), Direction::Down),
    ]
    .into_iter()
    .filter(|(distance, _)| *distance < SNAP_EDGE_PIXELS)
    .min_by_key(|(distance, _)| *distance)
    .map(|(_, edge)| edge)
}

fn retire_window(
    state: Option<platform::WindowState>,
    hidden_by_us: bool,
    hidden_since: &mut Option<Instant>,
    now: Instant,
) -> bool {
    let Some(state) = state else {
        return true;
    };
    if hidden_by_us || (state.visible && !state.cloaked) {
        *hidden_since = None;
        return false;
    }
    now.duration_since(*hidden_since.get_or_insert(now)) >= HIDDEN_GRACE
}

#[derive(Default)]
struct Workspace {
    layout: Layout<WindowId>,
    focused: Option<WindowId>,
}

fn spans_edge(bar: Rect, work: Rect, edge: Edge) -> bool {
    match edge {
        Edge::Top | Edge::Bottom => {
            bar.x <= work.x + 1 && bar.x + bar.width >= work.x + work.width - 1
        }
        Edge::Left | Edge::Right => {
            bar.y <= work.y + 1 && bar.y + bar.height >= work.y + work.height - 1
        }
    }
}

fn reserved_work(system_work: Rect, bars: &[(Edge, Rect)]) -> Rect {
    let mut work = system_work;
    loop {
        let before = work;
        for &(edge, bar) in bars {
            if bar.width <= 0 || bar.height <= 0 || !spans_edge(bar, system_work, edge) {
                continue;
            }
            let bar_right = bar.x + bar.width;
            let bar_bottom = bar.y + bar.height;
            let right = work.x + work.width;
            let bottom = work.y + work.height;
            match edge {
                Edge::Top if bar.y <= work.y + 1 && bar_bottom > work.y && bar_bottom < bottom => {
                    work.y = bar_bottom;
                    work.height = bottom - bar_bottom;
                }
                Edge::Bottom if bar_bottom >= bottom - 1 && bar.y < bottom && bar.y > work.y => {
                    work.height = bar.y - work.y;
                }
                Edge::Left if bar.x <= work.x + 1 && bar_right > work.x && bar_right < right => {
                    work.x = bar_right;
                    work.width = right - bar_right;
                }
                Edge::Right if bar_right >= right - 1 && bar.x < right && bar.x > work.x => {
                    work.width = bar.x - work.x;
                }
                _ => {}
            }
        }
        if work == before {
            return work;
        }
    }
}

fn occupies_system_reservation(bar: Rect, screen: Rect, work: Rect) -> bool {
    if bar.width <= 0 || bar.height <= 0 {
        return false;
    }
    [
        (Edge::Top, screen.y, work.y, bar.y, bar.y + bar.height),
        (Edge::Left, screen.x, work.x, bar.x, bar.x + bar.width),
        (
            Edge::Bottom,
            -(screen.y + screen.height),
            -(work.y + work.height),
            -(bar.y + bar.height),
            -bar.y,
        ),
        (
            Edge::Right,
            -(screen.x + screen.width),
            -(work.x + work.width),
            -(bar.x + bar.width),
            -bar.x,
        ),
    ]
    .into_iter()
    .any(|(edge, screen_edge, work_edge, outer, inner)| {
        screen_edge < work_edge
            && outer >= screen_edge.saturating_sub(1)
            && screen_edge < inner
            && inner <= work_edge
            && spans_edge(bar, work, edge)
    })
}

struct Monitor {
    screen: Rect,
    work: Rect,
    frames: FrameClock,
    active: u8,
    workspaces: BTreeMap<u8, Workspace>,
}

impl Monitor {
    fn new(screen: Rect, work: Rect, refresh_hz: Option<u32>, now: Instant) -> Self {
        Self {
            screen,
            work,
            frames: FrameClock::new(refresh_hz, now),
            active: 1,
            workspaces: BTreeMap::from([(1, Workspace::default())]),
        }
    }

    fn workspace(&mut self, number: u8) -> &mut Workspace {
        self.workspaces.entry(number).or_default()
    }
}

struct Fullscreen {
    _borderless: Borderless,
    previous: Rect,
}

struct Managed {
    monitor: usize,
    workspace: u8,
    floating: bool,
    minimized: bool,
    restore_slot: Option<TileSlot<WindowId>>,
    hidden_by_us: bool,
    hidden_since: Option<Instant>,
    exe: String,
    process_id: u32,
    placement: platform::Placement,
    fullscreen: Option<Fullscreen>,
}

impl Managed {
    fn is_fullscreen(&self, id: WindowId) -> bool {
        self.fullscreen.is_some() || platform::is_app_fullscreen(id)
    }

    fn app_fullscreen(&self, id: WindowId) -> bool {
        self.fullscreen.is_none() && platform::is_app_fullscreen(id)
    }
}

struct Motion {
    from: Rect,
    to: Rect,
    started: Instant,
}

struct Drag {
    id: WindowId,
    source: (usize, u8),
    target: (usize, u8),
    candidate: Option<Layout<WindowId>>,
    modifier: bool,
    tiled: bool,
    start_cursor: (i32, i32),
    last_cursor: (i32, i32),
    start_rect: Rect,
}

impl Drag {
    fn move_with_cursor(&self, cursor: (i32, i32)) {
        platform::move_window(
            self.id,
            Rect {
                x: self.start_rect.x + cursor.0 - self.start_cursor.0,
                y: self.start_rect.y + cursor.1 - self.start_cursor.1,
                ..self.start_rect
            },
        );
    }
}

struct Resize {
    id: WindowId,
    edges: [Option<Direction>; 2],
    last: Rect,
}

struct Manager {
    config: Config,
    allowlist: Vec<u32>,
    monitors: BTreeMap<usize, Monitor>,
    windows: HashMap<WindowId, Managed>,
    motions: HashMap<WindowId, Motion>,
    drag: Option<Drag>,
    resize: Option<Resize>,
    tiling: bool,
    animations: bool,
}

impl Manager {
    fn new(config: Config, allowlist: Vec<u32>) -> Self {
        let animations = !config.animation_duration.is_zero();
        Self {
            config,
            allowlist,
            monitors: BTreeMap::new(),
            windows: HashMap::new(),
            motions: HashMap::new(),
            drag: None,
            resize: None,
            tiling: true,
            animations,
        }
    }

    fn area(&self, monitor: usize) -> Rect {
        self.monitors[&monitor].work.inset(self.config.outer_gap)
    }

    fn insert_tile(&mut self, id: WindowId) {
        let window = &self.windows[&id];
        if window.floating || window.minimized {
            return;
        }
        let area = self.area(window.monitor);
        let workspace = self
            .monitors
            .get_mut(&window.monitor)
            .unwrap()
            .workspace(window.workspace);
        workspace
            .layout
            .insert(id, workspace.focused, area, self.config.inner_gap);
    }

    fn remove_tile(&mut self, id: WindowId) {
        if let Some(window) = self.windows.get(&id)
            && let Some(monitor) = self.monitors.get_mut(&window.monitor)
        {
            let workspace = monitor.workspace(window.workspace);
            workspace.layout.remove(id);
            if workspace.focused == Some(id) {
                workspace.focused = workspace.layout.ids().first().copied();
            }
        }
        self.motions.remove(&id);
    }

    fn sync(&mut self) {
        let available = platform::monitors();
        let windows = platform::windows();
        let sticky = platform::sticky_windows(&self.config.sticky_rules);
        let mut sticky_ids: HashSet<_> = sticky.iter().map(|bar| bar.id).collect();
        // A shell-reserved strip can contain an AppBar with otherwise tileable styles.
        for window in &windows {
            if window.visible
                && !window.minimized
                && let Some(monitor) = available
                    .iter()
                    .find(|monitor| monitor.id == window.monitor && monitor.work != monitor.screen)
                && let Some(bounds) = platform::rect(window.id)
                && occupies_system_reservation(bounds, monitor.screen, monitor.work)
            {
                sticky_ids.insert(window.id);
            }
        }
        for id in sticky_ids.iter().copied() {
            if self.windows.contains_key(&id) {
                self.remove_tile(id);
                if let Some(window) = self.windows.remove(&id)
                    && window.hidden_by_us
                {
                    platform::show(id, true);
                }
            }
        }
        let ids: HashSet<_> = available.iter().map(|monitor| monitor.id).collect();
        let now = Instant::now();
        for monitor in &available {
            let bars: Vec<_> = sticky
                .iter()
                .filter(|bar| bar.monitor == monitor.id)
                .filter_map(|bar| bar.bounds.map(|bounds| (bar.edge, bounds)))
                .collect();
            let work = reserved_work(monitor.work, &bars);
            self.monitors
                .entry(monitor.id)
                .and_modify(|state| {
                    state.screen = monitor.screen;
                    state.work = work;
                    state.frames.set_refresh_rate(monitor.refresh_hz, now);
                })
                .or_insert_with(|| Monitor::new(monitor.screen, work, monitor.refresh_hz, now));
        }
        self.refresh_windows();
        if let Some(destination) = ids.iter().copied().min() {
            let displaced: Vec<_> = self
                .windows
                .iter()
                .filter(|(_, window)| !ids.contains(&window.monitor))
                .map(|(id, _)| *id)
                .collect();
            for id in displaced {
                self.remove_tile(id);
                let window = self.windows.get_mut(&id).unwrap();
                window.monitor = destination;
                window.workspace = self.monitors[&destination].active;
                window.restore_slot = None;
                if window.floating
                    && !window.is_fullscreen(id)
                    && let Some(rect) = platform::rect(id)
                {
                    let work = self.monitors[&destination].work;
                    let width = rect.width.min(work.width).max(1);
                    let height = rect.height.min(work.height).max(1);
                    platform::move_window(
                        id,
                        Rect {
                            x: rect.x.clamp(work.x, work.x + work.width - width),
                            y: rect.y.clamp(work.y, work.y + work.height - height),
                            width,
                            height,
                        },
                    );
                }
                self.insert_tile(id);
            }
            self.monitors.retain(|id, _| ids.contains(id));
        }
        for window in windows {
            if sticky_ids.contains(&window.id) {
                continue;
            }
            if let Some(managed) = self.windows.get(&window.id) {
                if window.maximized
                    && !managed.floating
                    && managed.fullscreen.is_none()
                    && self.present(window.id)
                {
                    platform::restore(window.id);
                }
                continue;
            }
            if !window.visible
                || window.minimized
                || (!self.allowlist.is_empty() && !self.allowlist.contains(&window.process_id))
            {
                continue;
            }
            let Some(monitor) = self
                .monitors
                .get(&window.monitor)
                .map(|_| window.monitor)
                .or_else(|| self.monitors.keys().next().copied())
            else {
                continue;
            };
            let Some(placement) = platform::capture(window.id) else {
                continue;
            };
            let workspace = self.monitors[&monitor].active;
            self.windows.insert(
                window.id,
                Managed {
                    monitor,
                    workspace,
                    floating: self.config.floats(&window.exe),
                    minimized: false,
                    restore_slot: None,
                    hidden_by_us: false,
                    hidden_since: None,
                    exe: window.exe.clone(),
                    process_id: window.process_id,
                    placement,
                    fullscreen: None,
                },
            );
            if window.maximized && !self.windows[&window.id].floating && self.present(window.id) {
                platform::restore(window.id);
            }
            self.insert_tile(window.id);
        }
        self.remember_focus();
        self.relayout();
    }

    fn refresh_windows(&mut self) {
        let now = Instant::now();
        let mut retired = Vec::new();
        let mut minimized = Vec::new();
        let mut changed = false;
        for (id, window) in &mut self.windows {
            let state = platform::window_state(*id);
            let previous_hide = window.hidden_since;
            if retire_window(state, window.hidden_by_us, &mut window.hidden_since, now) {
                retired.push(*id);
            } else if let Some(state) = state {
                if window.hidden_since.is_some()
                    || ((self.drag.as_ref().is_some_and(|drag| drag.id == *id)
                        || self.resize.as_ref().is_some_and(|resize| resize.id == *id))
                        && window.app_fullscreen(*id))
                {
                    self.motions.remove(id);
                    if self.drag.as_ref().is_some_and(|drag| drag.id == *id) {
                        self.drag = None;
                    }
                    if self.resize.as_ref().is_some_and(|resize| resize.id == *id) {
                        self.resize = None;
                    }
                }
                if window.minimized != state.minimized {
                    minimized.push((*id, state.minimized));
                }
            }
            changed |= previous_hide != window.hidden_since;
        }
        changed |= !retired.is_empty() || !minimized.is_empty();
        for id in retired {
            self.remove_tile(id);
            self.windows.remove(&id);
            if self.drag.as_ref().is_some_and(|drag| drag.id == id) {
                self.drag = None;
            }
            if self.resize.as_ref().is_some_and(|resize| resize.id == id) {
                self.resize = None;
            }
        }
        for (id, minimized) in minimized {
            if minimized {
                let window = &self.windows[&id];
                let monitor = window.monitor;
                let slot = self.monitors[&monitor]
                    .workspaces
                    .get(&window.workspace)
                    .and_then(|workspace| {
                        workspace
                            .layout
                            .slot(id, self.area(monitor), self.config.inner_gap)
                    });
                self.windows.get_mut(&id).unwrap().restore_slot = slot;
                self.remove_tile(id);
                if self.drag.as_ref().is_some_and(|drag| drag.id == id) {
                    self.drag = None;
                }
                if self.resize.as_ref().is_some_and(|resize| resize.id == id) {
                    self.resize = None;
                }
            }
            let window = self.windows.get_mut(&id).unwrap();
            window.minimized = minimized;
            if !minimized {
                if let Some(slot) = window.restore_slot.take().filter(|_| !window.floating) {
                    let monitor = window.monitor;
                    let workspace = window.workspace;
                    let area = self.area(monitor);
                    self.monitors
                        .get_mut(&monitor)
                        .unwrap()
                        .workspace(workspace)
                        .layout
                        .restore_slot(id, slot, area, self.config.inner_gap);
                } else {
                    self.insert_tile(id);
                }
            }
        }
        if changed {
            if self.drag.is_some() {
                self.update_drag(input::cursor(), true);
            } else {
                self.relayout();
            }
        }
    }

    fn remember_focus(&mut self) {
        if let Some(id) = platform::foreground()
            && let Some(window) = self.windows.get(&id)
            && let Some(monitor) = self.monitors.get_mut(&window.monitor)
            && monitor.active == window.workspace
        {
            monitor.workspace(window.workspace).focused = Some(id);
        }
    }

    fn focused(&self) -> Option<WindowId> {
        platform::foreground().filter(|id| self.present(*id))
    }

    fn present(&self, id: WindowId) -> bool {
        self.windows.get(&id).is_some_and(|window| {
            !window.hidden_by_us
                && window.hidden_since.is_none()
                && self
                    .monitors
                    .get(&window.monitor)
                    .is_some_and(|monitor| monitor.active == window.workspace)
                && platform::window_state(id)
                    .is_some_and(|state| state.visible && !state.cloaked && !state.minimized)
        })
    }

    fn current_monitor(&self, focused: Option<WindowId>) -> Option<usize> {
        focused
            .map(|id| self.windows[&id].monitor)
            .or_else(|| {
                let (x, y) = input::cursor();
                self.monitors
                    .iter()
                    .find(|(_, monitor)| monitor.screen.contains(x, y))
                    .map(|(id, _)| *id)
            })
            .or_else(|| self.monitors.keys().next().copied())
    }

    fn target(&mut self, id: WindowId, to: Rect) {
        if !self.present(id) || self.windows[&id].app_fullscreen(id) {
            self.motions.remove(&id);
            return;
        }
        if self.motions.get(&id).is_some_and(|motion| motion.to == to) {
            return;
        }
        let Some(from) = platform::rect(id) else {
            return;
        };
        if from == to {
            self.motions.remove(&id);
            return;
        }
        if !self.animations || self.config.animation_duration.is_zero() {
            self.motions.remove(&id);
            platform::move_window(id, to);
        } else {
            self.motions.insert(
                id,
                Motion {
                    from,
                    to,
                    started: Instant::now(),
                },
            );
        }
    }

    fn relayout(&mut self) {
        let mut targets = Vec::new();
        for (monitor_id, monitor) in &self.monitors {
            let area = monitor.work.inset(self.config.outer_gap);
            let Some(workspace) = monitor.workspaces.get(&monitor.active) else {
                continue;
            };
            let mut layout = workspace.layout.clone();
            if let Some(drag) = &self.drag {
                if drag.tiled && drag.source == (*monitor_id, monitor.active) {
                    layout.remove(drag.id);
                }
                if drag.target == (*monitor_id, monitor.active)
                    && let Some(candidate) = &drag.candidate
                {
                    layout = candidate.clone();
                }
            }
            targets.extend(layout.rects(area, self.config.inner_gap));
        }
        for (id, window) in &mut self.windows {
            let active = self
                .monitors
                .get(&window.monitor)
                .is_some_and(|monitor| monitor.active == window.workspace);
            if active && window.hidden_by_us {
                platform::show(*id, true);
                window.hidden_by_us = false;
            } else if !active
                && let Some(state) = platform::window_state(*id)
                && state.visible
                && !state.cloaked
                && (window.hidden_by_us || window.hidden_since.is_none())
            {
                window.hidden_by_us |= platform::show(*id, false);
            }
            if !active {
                self.motions.remove(id);
            }
            if active && !window.minimized && window.fullscreen.is_some() {
                targets.retain(|(target, _)| target != id);
                targets.push((*id, self.monitors[&window.monitor].work));
            }
        }
        for (id, rect) in targets {
            if self.drag.as_ref().is_none_or(|drag| drag.id != id) {
                self.target(id, rect);
            }
        }
    }

    fn animate(&mut self, now: Instant) {
        let duration = self.config.animation_duration.as_secs_f64();
        self.motions.retain(|id, motion| {
            let Some(window) = self.windows.get(id).filter(|window| !window.hidden_by_us) else {
                return false;
            };
            let Some(monitor) = self.monitors.get(&window.monitor) else {
                return false;
            };
            if now < monitor.frames.next {
                return true;
            }
            if window.app_fullscreen(*id)
                || !platform::window_state(*id)
                    .is_some_and(|state| state.visible && !state.cloaked && !state.minimized)
            {
                return false;
            }
            let progress = if duration == 0.0 {
                1.0
            } else {
                now.duration_since(motion.started).as_secs_f64() / duration
            };
            platform::move_window(
                *id,
                animation::interpolate(
                    motion.from,
                    motion.to,
                    progress.min(1.0),
                    self.config.easing,
                ),
            );
            progress < 1.0
        });
    }

    fn gesture_monitor(&self) -> Option<usize> {
        if let Some(resize) = &self.resize {
            return self.windows.get(&resize.id).map(|window| window.monitor);
        }
        let drag = self.drag.as_ref()?;
        Some(self.drag_monitor(input::cursor(), drag.source.0))
    }

    fn update_frames(&mut self, now: Instant) -> Option<Instant> {
        let gesture_monitor = self.gesture_monitor();
        if gesture_monitor
            .and_then(|id| self.monitors.get(&id))
            .is_some_and(|monitor| now >= monitor.frames.next)
        {
            if self.resize.is_some() {
                self.update_resize();
            } else {
                self.update_drag(input::cursor(), false);
            }
        }
        self.animate(now);
        for monitor in self.monitors.values_mut() {
            monitor.frames.advance(now);
        }

        self.motions
            .keys()
            .filter_map(|id| self.windows.get(id).map(|window| window.monitor))
            .chain(gesture_monitor)
            .filter_map(|id| self.monitors.get(&id).map(|monitor| monitor.frames.next))
            .min()
    }

    fn focus_workspace(&mut self, monitor: usize) {
        let active = self.monitors[&monitor].active;
        let preferred = self.monitors[&monitor]
            .workspaces
            .get(&active)
            .and_then(|workspace| workspace.focused);
        let id = preferred.filter(|id| self.present(*id)).or_else(|| {
            self.windows
                .iter()
                .find(|(id, window)| {
                    window.monitor == monitor && window.workspace == active && self.present(**id)
                })
                .map(|(id, _)| *id)
        });
        if let Some(id) = id {
            platform::focus(id);
        }
    }

    fn action(&mut self, action: Action) -> Result<(), &'static str> {
        if !self.tiling {
            return Err("tiling_paused");
        }
        if self.resize.is_some() {
            return Err("resize_in_progress");
        }
        if self.drag.take().is_some() {
            self.relayout();
        }
        self.remember_focus();
        let focused = self.focused();
        let monitor = self.current_monitor(focused).ok_or("no_monitor")?;
        let active = self.monitors[&monitor].active;
        match action {
            Action::Focus(direction) | Action::Swap(direction) => {
                let id = focused.ok_or("no_focused_window")?;
                let area = self.area(monitor);
                let workspace = self.monitors.get_mut(&monitor).unwrap().workspace(active);
                let next = workspace
                    .layout
                    .neighbor(id, direction, area, self.config.inner_gap)
                    .ok_or("no_neighbor")?;
                if matches!(action, Action::Swap(_)) {
                    workspace.layout.swap(id, next);
                } else {
                    workspace.focused = Some(next);
                    if !platform::focus(next) {
                        return Err("focus_failed");
                    }
                }
            }
            Action::Workspace(number) if number > 0 => {
                let state = self.monitors.get_mut(&monitor).unwrap();
                state.workspace(number);
                state.active = number;
                self.relayout();
                self.focus_workspace(monitor);
            }
            Action::MoveToWorkspace(number) if number > 0 => {
                let id = focused.ok_or("no_focused_window")?;
                self.remove_tile(id);
                self.windows.get_mut(&id).unwrap().workspace = number;
                self.insert_tile(id);
                self.relayout();
                self.focus_workspace(monitor);
            }
            Action::Float => {
                let id = focused.ok_or("no_focused_window")?;
                self.leave_fullscreen(id);
                self.remove_tile(id);
                let window = self.windows.get_mut(&id).unwrap();
                window.floating = !window.floating;
                if !window.floating && !window.app_fullscreen(id) {
                    platform::restore(id);
                }
                self.insert_tile(id);
            }
            Action::Fullscreen => {
                let id = focused.ok_or("no_focused_window")?;
                if self.windows[&id].fullscreen.is_some() {
                    self.leave_fullscreen(id);
                } else {
                    if self.windows[&id].app_fullscreen(id) {
                        return Err("fullscreen_failed");
                    }
                    let previous = platform::rect(id).ok_or("fullscreen_failed")?;
                    let borderless = Borderless::enter(id).ok_or("fullscreen_failed")?;
                    self.windows.get_mut(&id).unwrap().fullscreen = Some(Fullscreen {
                        _borderless: borderless,
                        previous,
                    });
                }
            }
            _ => {}
        }
        self.relayout();
        Ok(())
    }

    fn ipc_status(&self) -> String {
        fn handle(id: Option<usize>) -> String {
            id.map_or_else(|| "null".into(), |id| format!("\"{id:#x}\""))
        }

        let focused = self.focused();
        let window = focused.and_then(|id| self.windows.get(&id));
        let mut status = format!(
            concat!(
                r#"{{"tiling":{},"animations":{},"current_monitor":{},"focused_window":{},"#,
                r#""focused_floating":{},"focused_fullscreen":{},"monitors":["#
            ),
            self.tiling,
            self.animations,
            handle(self.current_monitor(focused)),
            handle(focused),
            window.map_or("null", |window| if window.floating {
                "true"
            } else {
                "false"
            }),
            window.map_or("null", |window| if window.fullscreen.is_some() {
                "true"
            } else {
                "false"
            }),
        );
        for (index, (id, monitor)) in self.monitors.iter().enumerate() {
            if index > 0 {
                status.push(',');
            }
            let _ = write!(
                status,
                r#"{{"id":"{id:#x}","workspace":{}}}"#,
                monitor.active
            );
        }
        status.push_str("]}");
        status
    }

    fn leave_fullscreen(&mut self, id: WindowId) {
        if let Some(fullscreen) = self
            .windows
            .get_mut(&id)
            .and_then(|window| window.fullscreen.take())
        {
            let previous = fullscreen.previous;
            drop(fullscreen);
            self.motions.remove(&id);
            platform::move_window(id, previous);
        }
    }

    fn start_drag(&mut self, id: WindowId, cursor: (i32, i32), modifier: bool) {
        if !self.tiling || !self.present(id) {
            return;
        }
        let Some(window) = self.windows.get(&id) else {
            return;
        };
        if window.minimized || window.is_fullscreen(id) {
            return;
        }
        let source = (window.monitor, window.workspace);
        if self.monitors[&source.0].active != source.1 {
            return;
        }
        let Some(start_rect) = platform::rect(id) else {
            return;
        };
        self.drag = Some(Drag {
            id,
            source,
            target: source,
            candidate: None,
            modifier,
            tiled: !window.floating,
            start_cursor: cursor,
            last_cursor: cursor,
            start_rect,
        });
        if modifier {
            platform::focus(id);
        }
        self.motions.remove(&id);
        self.update_drag(input::cursor(), true);
    }

    fn update_drag(&mut self, cursor: (i32, i32), force: bool) {
        let Some(mut drag) = self.drag.take() else {
            return;
        };
        if !platform::is_window(drag.id) {
            self.relayout();
            return;
        }
        if force || cursor != drag.last_cursor {
            drag.last_cursor = cursor;
            if drag.modifier {
                drag.move_with_cursor(cursor);
            }
            self.update_drop_target(&mut drag, cursor);
            self.drag = Some(drag);
            self.relayout();
        } else {
            self.drag = Some(drag);
        }
    }

    fn update_drop_target(&self, drag: &mut Drag, cursor: (i32, i32)) {
        let monitor = self.drag_monitor(cursor, drag.source.0);
        let destination = &self.monitors[&monitor];
        let workspace = destination.active;
        drag.target = (monitor, workspace);
        let layout = &destination.workspaces[&workspace].layout;
        let area = self.area(monitor);
        let gap = self.config.inner_gap;
        drag.candidate = if let Some(edge) = screen_edge(destination.screen, cursor) {
            Some(layout.edge_drop(drag.id, edge))
        } else {
            (drag.tiled
                || layout.rects(area, gap).iter().any(|(_, tile)| {
                    tile.contains(cursor.0, cursor.1)
                        && !tile
                            .inset((tile.width.min(tile.height) / 6).min(48))
                            .contains(cursor.0, cursor.1)
                }))
            .then(|| {
                layout
                    .preview_drop(drag.id, cursor.0, cursor.1, area, gap)
                    .0
            })
        };
    }

    fn drag_monitor(&self, cursor: (i32, i32), source: usize) -> usize {
        self.monitors
            .iter()
            .find(|(_, monitor)| monitor.screen.contains(cursor.0, cursor.1))
            .map_or(source, |(id, _)| *id)
    }

    fn finish_drag(&mut self, cursor: (i32, i32)) {
        let Some(mut drag) = self.drag.take() else {
            return;
        };
        if !self.present(drag.id) {
            self.relayout();
            return;
        }
        self.update_drop_target(&mut drag, cursor);
        if let Some(candidate) = drag.candidate {
            // Windows can maximize a native drag released at the top edge.
            if !drag.modifier && unsafe { IsZoomed(HWND(drag.id as *mut _)).as_bool() } {
                platform::restore(drag.id);
            }
            self.remove_tile(drag.id);
            self.monitors
                .get_mut(&drag.target.0)
                .unwrap()
                .workspace(drag.target.1)
                .layout = candidate;
            self.windows.get_mut(&drag.id).unwrap().floating = false;
        } else if drag.modifier {
            drag.move_with_cursor(cursor);
        }
        if let Some(window) = self.windows.get_mut(&drag.id) {
            window.monitor = drag.target.0;
            window.workspace = drag.target.1;
            self.monitors
                .get_mut(&drag.target.0)
                .unwrap()
                .workspace(drag.target.1)
                .focused = Some(drag.id);
        }
        self.relayout();
    }

    fn draggable(&self) -> Vec<WindowId> {
        if !self.tiling {
            return Vec::new();
        }
        self.windows
            .iter()
            .filter(|(id, window)| {
                self.present(**id)
                    && !window.is_fullscreen(**id)
                    && self
                        .monitors
                        .get(&window.monitor)
                        .is_some_and(|monitor| monitor.active == window.workspace)
            })
            .map(|(id, _)| *id)
            .collect()
    }

    fn start_resize(&mut self, id: WindowId, edges: [Option<Direction>; 2]) {
        if !self.tiling || !self.present(id) {
            return;
        }
        let Some(window) = self.windows.get(&id) else {
            return;
        };
        if window.floating || window.minimized || window.is_fullscreen(id) {
            return;
        }
        if let Some(last) = platform::rect(id) {
            self.motions.remove(&id);
            self.resize = Some(Resize { id, edges, last });
        }
    }

    fn update_resize(&mut self) {
        let Some(resize) = &mut self.resize else {
            return;
        };
        let Some(rect) = platform::rect(resize.id) else {
            self.resize = None;
            return;
        };
        if rect == resize.last {
            return;
        }
        resize.last = rect;

        let id = resize.id;
        let window = &self.windows[&id];
        let monitor = self.monitors.get_mut(&window.monitor).unwrap();
        let area = monitor.work.inset(self.config.outer_gap);
        let gap = self.config.inner_gap;
        let layout = &mut monitor.workspace(window.workspace).layout;
        for edge in resize.edges.into_iter().flatten() {
            let position = match edge {
                Direction::Left => rect.x,
                Direction::Right => rect.x + rect.width,
                Direction::Up => rect.y,
                Direction::Down => rect.y + rect.height,
            };
            layout.resize_edge(id, area, gap, edge, position);
        }
        for (neighbor, target) in layout.rects(area, gap) {
            if neighbor != id && !self.windows[&neighbor].is_fullscreen(neighbor) {
                self.motions.remove(&neighbor);
                if platform::rect(neighbor).is_some_and(|current| current != target) {
                    platform::move_window(neighbor, target);
                }
            }
        }
    }

    fn finish_resize(&mut self) {
        self.update_resize();
        self.resize = None;
        self.relayout();
    }

    fn toggle_tiling(&mut self) {
        self.tiling = !self.tiling;
        if self.tiling {
            self.sync();
        } else {
            self.release();
        }
    }

    fn toggle_animations(&mut self) {
        self.animations = !self.animations;
        if !self.animations {
            let motions = std::mem::take(&mut self.motions);
            for (id, motion) in motions {
                self.target(id, motion.to);
            }
        }
    }

    fn release(&mut self) {
        self.drag = None;
        self.resize = None;
        self.motions.clear();
        for (id, mut window) in self.windows.drain() {
            let state = platform::window_state(id);
            // Restoring an app-hidden placement would reopen a window closed to its tray.
            let restore =
                state.is_some_and(|state| window.hidden_by_us || (state.visible && !state.cloaked));
            let app_fullscreen = window.app_fullscreen(id);
            window.fullscreen.take();
            if app_fullscreen && window.hidden_by_us {
                platform::show(id, true);
            } else if restore && !app_fullscreen {
                platform::restore_placement(id, &window.placement);
            }
        }
        for monitor in self.monitors.values_mut() {
            for workspace in monitor.workspaces.values_mut() {
                *workspace = Workspace::default();
            }
        }
    }

    fn diagnostics(&self) -> String {
        let mut text = format!(
            "Tiling: {}\r\nAnimations: {} (configured: {} ms)\r\n",
            if self.tiling { "enabled" } else { "paused" },
            if self.animations {
                "enabled"
            } else {
                "disabled"
            },
            self.config.animation_duration.as_millis(),
        );
        let mut monitors = platform::monitors();
        monitors.sort_by_key(|monitor| monitor.id);
        for live in monitors {
            let work = self
                .monitors
                .get(&live.id)
                .filter(|_| self.tiling)
                .map_or(live.work, |monitor| monitor.work);
            let _ = writeln!(
                text,
                "\r\nMonitor {:#x}: {}x{} at {},{} ({} Hz)\r",
                live.id,
                work.width,
                work.height,
                work.x,
                work.y,
                live.refresh_hz.unwrap_or(60),
            );
            let Some(monitor) = self.monitors.get(&live.id) else {
                continue;
            };
            for number in monitor.workspaces.keys() {
                let _ = writeln!(
                    text,
                    "  Workspace {number}{}\r",
                    if *number == monitor.active {
                        " (active)"
                    } else {
                        ""
                    },
                );
                let mut windows: Vec<_> = self
                    .windows
                    .iter()
                    .filter(|(_, window)| window.monitor == live.id && window.workspace == *number)
                    .collect();
                windows.sort_by_key(|(id, _)| **id);
                for (id, window) in windows {
                    let Some(state) = platform::window_state(*id) else {
                        continue;
                    };
                    let _ = writeln!(
                        text,
                        "    {} PID {} HWND {id:#x}: {}{}{}{}{}\r",
                        window.exe,
                        window.process_id,
                        if state.visible { "visible" } else { "hidden" },
                        if state.cloaked { ", cloaked" } else { "" },
                        if state.minimized { ", minimized" } else { "" },
                        if window.hidden_by_us {
                            ", workspace-hidden"
                        } else {
                            ""
                        },
                        if window.hidden_since.is_some() {
                            ", hide grace"
                        } else {
                            ""
                        },
                    );
                    let _ = writeln!(
                        text,
                        "      {}{}\r",
                        if window.floating { "floating" } else { "tiled" },
                        if window.fullscreen.is_some() {
                            ", fullscreen"
                        } else {
                            ""
                        },
                    );
                }
            }
        }
        let _ = writeln!(text, "\r\nOther eligible windows (not managed):\r");
        let mut windows = platform::windows();
        windows.sort_by_key(|window| window.id);
        for window in windows {
            if self.windows.contains_key(&window.id) {
                continue;
            }
            let _ = writeln!(
                text,
                "  {} PID {} HWND {:#x} Monitor {:#x}: {}{}\r",
                window.exe,
                window.process_id,
                window.id,
                window.monitor,
                if window.visible { "visible" } else { "hidden" },
                if window.minimized { ", minimized" } else { "" },
            );
        }
        text
    }
}

impl Drop for Manager {
    fn drop(&mut self) {
        self.release();
    }
}

pub fn run(
    config: Config,
    allowlist: Vec<u32>,
    http_port: Option<u16>,
    config_path: Option<std::path::PathBuf>,
    mut config_watch: Option<ConfigWatch>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut input = Input::new(&config.bindings)?;
    let mut manager = Manager::new(config, allowlist);
    let mut tray = match Tray::new(config_path) {
        Ok(tray) => Some(tray),
        Err(error) => {
            eprintln!("Could not initialize system tray: {error}");
            None
        }
    };
    manager.sync();
    let ipc = ipc::Server::start(http_port, manager.ipc_status())?;
    if let Some(tray) = &tray {
        tray.set_toggles(manager.tiling, manager.animations);
    }
    let mut last_sync = Instant::now();
    let mut last_diagnostics = Instant::now();
    let mut diagnostics_due = true;
    let mut next_poll = Instant::now();
    let mut next_config_check = next_poll + Duration::from_millis(500);
    let mut config_error = None;
    loop {
        let now = Instant::now();
        if now >= next_poll {
            next_poll = now + Duration::from_millis(8);
            let events = input.poll();
            let mut transitioned = false;
            if let Some(tray) = &mut tray {
                for action in tray.take_actions() {
                    match action {
                        TrayAction::Exit => return Ok(()),
                        TrayAction::ToggleTiling => {
                            manager.toggle_tiling();
                            transitioned = true;
                            last_sync = Instant::now();
                            input.set_draggable(manager.draggable());
                        }
                        TrayAction::ToggleAnimations => manager.toggle_animations(),
                        TrayAction::ToggleDiagnostics => tray.toggle_diagnostics(),
                        TrayAction::ToggleStartup => tray.toggle_startup(),
                    }
                    tray.set_toggles(manager.tiling, manager.animations);
                    diagnostics_due = true;
                }
            }
            if manager.tiling {
                manager.refresh_windows();
            }
            for event in events {
                match event {
                    Event::Action(Action::Exit) => return Ok(()),
                    Event::Quit => return Ok(()),
                    _ if !manager.tiling || transitioned => {}
                    Event::Action(action) => {
                        let _ = manager.action(action);
                    }
                    Event::DragStart {
                        id,
                        cursor,
                        modifier,
                    } => manager.start_drag(id, cursor, modifier),
                    Event::ResizeStart { id, edges } => manager.start_resize(id, edges),
                    Event::DragEnd { id, .. }
                        if manager
                            .resize
                            .as_ref()
                            .is_some_and(|resize| resize.id == id) =>
                    {
                        manager.finish_resize();
                    }
                    Event::DragEnd { id, cursor }
                        if manager.drag.as_ref().is_some_and(|drag| drag.id == id) =>
                    {
                        manager.finish_drag(cursor);
                    }
                    Event::DragEnd { .. } => {}
                }
            }
            for request in ipc.requests.try_iter().take(8) {
                if Instant::now() < request.deadline {
                    let result = manager.action(request.action);
                    ipc.publish(manager.ipc_status());
                    let _ = request.reply.send(result.map(|()| None));
                }
            }
            if manager.tiling {
                if manager.drag.as_ref().is_some_and(|drag| drag.modifier) && !input::left_down() {
                    manager.finish_drag(input::cursor());
                }
                if manager.drag.is_none()
                    && manager.resize.is_none()
                    && last_sync.elapsed() >= Duration::from_millis(250)
                {
                    manager.sync();
                    last_sync = Instant::now();
                }
            }
            if now >= next_config_check && manager.drag.is_none() && manager.resize.is_none() {
                next_config_check = now + Duration::from_millis(500);
                if let Some(watch) = config_watch.as_mut().filter(|watch| watch.changed()) {
                    diagnostics_due = true;
                    match watch.load().and_then(|config| {
                        if config.bindings != manager.config.bindings {
                            input.set_bindings(&config.bindings)?;
                        }
                        Ok(config)
                    }) {
                        Ok(config) => {
                            if config.animation_duration.is_zero()
                                || manager.config.animation_duration.is_zero()
                            {
                                manager.animations = !config.animation_duration.is_zero();
                            }
                            manager.config = config;
                            manager.motions.clear();
                            if manager.tiling {
                                manager.sync();
                                last_sync = now;
                            }
                            if let Some(tray) = &tray {
                                tray.set_toggles(manager.tiling, manager.animations);
                            }
                            config_error = None;
                        }
                        Err(error) => {
                            eprintln!("Could not reload config: {error}");
                            config_error = Some(error.to_string());
                        }
                    }
                }
            }
            input.set_draggable(manager.draggable());
            ipc.publish(manager.ipc_status());
            if let Some(tray) = &tray
                && tray.diagnostics_visible()
                && (diagnostics_due || last_diagnostics.elapsed() >= Duration::from_millis(500))
            {
                let mut diagnostics = manager.diagnostics();
                if let Some(error) = &config_error {
                    diagnostics.insert_str(0, &format!("Could not reload config: {error}\r\n\r\n"));
                }
                tray.set_diagnostics(&diagnostics);
                last_diagnostics = Instant::now();
                diagnostics_due = false;
            }
        }
        let deadline = manager
            .update_frames(Instant::now())
            .map_or(next_poll, |frame| frame.min(next_poll));
        if let Some(delay) = deadline.checked_duration_since(Instant::now()) {
            std::thread::sleep(delay);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_pulled_offscreen_is_not_a_shell_reserved_bar() {
        let screen = Rect {
            x: 3840,
            y: 0,
            width: 3840,
            height: 2160,
        };
        let work = Rect {
            height: 2088,
            ..screen
        };
        let dropped = Rect {
            y: 2115,
            height: 1044,
            ..screen
        };
        let taskbar = Rect {
            y: 2088,
            height: 72,
            ..screen
        };
        assert!(!occupies_system_reservation(dropped, screen, work));
        assert!(occupies_system_reservation(taskbar, screen, work));
    }

    #[test]
    fn snap_zones_pick_the_nearest_edge_and_break_ties_sideways() {
        let screen = Rect {
            x: -1000,
            y: 20,
            width: 1000,
            height: 800,
        };
        assert_eq!(screen_edge(screen, (-998, 22)), Some(Direction::Left));
        assert_eq!(screen_edge(screen, (-990, 21)), Some(Direction::Up));
        assert_eq!(screen_edge(screen, (-1, 818)), Some(Direction::Right));
        assert_eq!(screen_edge(screen, (-500, 819)), Some(Direction::Down));
        assert_eq!(screen_edge(screen, (-984, 400)), None);
        assert_eq!(screen_edge(screen, (0, 20)), None);
    }

    fn window_state(visible: bool, cloaked: bool, minimized: bool) -> platform::WindowState {
        platform::WindowState {
            visible,
            cloaked,
            minimized,
        }
    }

    #[test]
    fn invalid_windows_retire_without_grace_even_when_workspace_hidden() {
        assert!(retire_window(None, true, &mut None, Instant::now()));
    }

    #[test]
    fn app_hide_and_cloak_use_the_first_observation_for_grace() {
        let start = Instant::now();
        for state in [
            window_state(false, false, false),
            window_state(true, true, false),
        ] {
            let mut since = None;
            assert!(!retire_window(Some(state), false, &mut since, start));
            assert!(!retire_window(
                Some(state),
                false,
                &mut since,
                start + Duration::from_millis(499),
            ));
            assert!(retire_window(
                Some(state),
                false,
                &mut since,
                start + HIDDEN_GRACE
            ));
        }
    }

    #[test]
    fn showing_again_resets_hide_grace() {
        let start = Instant::now();
        let mut since = None;
        let hidden = Some(window_state(false, false, false));
        assert!(!retire_window(hidden, false, &mut since, start));
        assert!(!retire_window(
            Some(window_state(true, false, false)),
            false,
            &mut since,
            start + Duration::from_millis(300),
        ));
        assert_eq!(since, None);
        assert!(!retire_window(
            hidden,
            false,
            &mut since,
            start + HIDDEN_GRACE
        ));
        assert_eq!(since, Some(start + HIDDEN_GRACE));
    }

    #[test]
    fn workspace_hidden_and_visible_minimized_windows_keep_their_membership() {
        let now = Instant::now();
        let mut since = Some(now - HIDDEN_GRACE);
        assert!(!retire_window(
            Some(window_state(false, true, true)),
            true,
            &mut since,
            now,
        ));
        assert_eq!(since, None);
        assert!(!retire_window(
            Some(window_state(true, false, true)),
            false,
            &mut since,
            now,
        ));
        assert_eq!(since, None);
    }

    #[test]
    fn animation_toggle_keeps_the_configured_duration() {
        let config = Config::default();
        let duration = config.animation_duration;
        let mut manager = Manager::new(config, Vec::new());
        assert!(manager.animations);
        manager.toggle_animations();
        assert!(!manager.animations);
        manager.toggle_animations();
        assert!(manager.animations);
        assert_eq!(manager.config.animation_duration, duration);
    }

    #[test]
    fn commands_report_paused_tiling_and_resize() {
        let mut manager = Manager::new(Config::default(), Vec::new());
        manager.tiling = false;
        assert_eq!(manager.action(Action::Workspace(2)), Err("tiling_paused"));

        manager.tiling = true;
        manager.resize = Some(Resize {
            id: 1,
            edges: [Some(Direction::Right), None],
            last: Rect::default(),
        });
        assert_eq!(
            manager.action(Action::Workspace(2)),
            Err("resize_in_progress")
        );
        assert!(manager.resize.is_some());
    }

    #[test]
    fn numbered_workspaces_keep_independent_trees() {
        let area = Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let mut monitor = Monitor::new(area, area, None, Instant::now());
        monitor.workspace(1).layout.insert(1, None, area, 8);
        monitor.workspace(2).layout.insert(2, None, area, 8);
        monitor.active = 2;
        assert_eq!(monitor.workspaces[&monitor.active].layout.ids(), vec![2]);
        assert_eq!(monitor.workspaces[&1].layout.ids(), vec![1]);
    }

    #[test]
    fn cross_monitor_drag_keeps_placeholder_out_of_source_tree() {
        let area = Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let mut source = Layout::default();
        source.insert(1, None, area, 8);
        source.insert(2, None, area, 8);
        let mut target = Layout::default();
        target.insert(3, None, area, 8);
        let (candidate, placeholder) = target.preview_drop(1, 1900, 500, area, 8);
        source.remove(1);
        assert_eq!(source.ids(), vec![2]);
        assert_eq!(candidate.ids(), vec![3, 1]);
        assert_eq!(candidate.rects(area, 8)[1].1, placeholder);
    }

    #[test]
    fn cross_monitor_drag_uses_destination_center_and_screen_edge() {
        let now = Instant::now();
        let mut manager = Manager::new(Config::default(), Vec::new());
        for (id, x) in [(1, -1920), (2, 0)] {
            let area = Rect {
                x,
                y: 0,
                width: 1920,
                height: 1080,
            };
            manager
                .monitors
                .insert(id, Monitor::new(area, area, None, now));
        }
        for (source, target) in [(1, 2), (2, 1)] {
            let screen = manager.monitors[&target].screen;
            let area = manager.area(target);
            let gap = manager.config.inner_gap;
            for modifier in [false, true] {
                let mut drag = Drag {
                    id: 7,
                    source: (source, 1),
                    target: (source, 1),
                    candidate: None,
                    modifier,
                    tiled: true,
                    start_cursor: (0, 0),
                    last_cursor: (0, 0),
                    start_rect: Rect::default(),
                };
                manager.update_drop_target(&mut drag, (screen.x + screen.width / 2, 540));
                assert_eq!(drag.target, (target, 1));
                assert_eq!(
                    drag.candidate.as_ref().unwrap().rects(area, gap),
                    vec![(7, area)]
                );

                manager.update_drop_target(&mut drag, (screen.x, 540));
                assert_eq!(drag.target, (target, 1));
                let rect = drag.candidate.unwrap().rects(area, gap)[0].1;
                assert_eq!(rect.x, area.x);
                assert!(rect.width < area.width);
            }
        }
    }
    #[test]
    fn sticky_bars_shrink_each_edge_from_the_system_work_area() {
        let rect = |x, y, width, height| Rect {
            x,
            y,
            width,
            height,
        };
        let screen = rect(-1000, -100, 1000, 800);
        let work = rect(-1000, -100, 1000, 760);
        let bars = [
            (Edge::Top, rect(-1000, -80, 1000, 30)),
            (Edge::Top, rect(-1000, -100, 1000, 20)),
            (Edge::Bottom, rect(-1000, 640, 1000, 20)),
            (Edge::Left, rect(-1000, -100, 30, 800)),
            (Edge::Right, rect(-40, -100, 40, 800)),
            (Edge::Bottom, rect(-1000, 660, 1000, 40)),
        ];
        assert_eq!(reserved_work(work, &bars), rect(-970, -50, 930, 690));
        assert!(occupies_system_reservation(bars[5].1, screen, work));
        assert!(!occupies_system_reservation(bars[2].1, screen, work));
        assert_eq!(reserved_work(work, &[]), work);
    }

    #[test]
    fn invalid_or_detached_bars_do_not_reserve_space() {
        let work = Rect {
            width: 1000,
            height: 800,
            ..Rect::default()
        };
        let bars = [
            (
                Edge::Top,
                Rect {
                    x: 50,
                    height: 20,
                    ..work
                },
            ),
            (
                Edge::Top,
                Rect {
                    y: 10,
                    height: 20,
                    ..work
                },
            ),
            (Edge::Top, work),
            (Edge::Left, Rect { width: 0, ..work }),
        ];
        assert_eq!(reserved_work(work, &bars), work);
    }
}
