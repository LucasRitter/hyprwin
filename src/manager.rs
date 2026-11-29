use crate::animation;
use crate::config::{Action, Config};
use crate::input::{self, Borderless, Event, Input};
use crate::layout::{Direction, Layout, Rect, WindowId};
use crate::platform;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

#[derive(Default)]
struct Workspace {
    layout: Layout<WindowId>,
    focused: Option<WindowId>,
}

struct Monitor {
    work: Rect,
    active: u8,
    workspaces: BTreeMap<u8, Workspace>,
}

impl Monitor {
    fn new(work: Rect) -> Self {
        Self {
            work,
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
    shown: bool,
    placement: platform::Placement,
    fullscreen: Option<Fullscreen>,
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
}

impl Manager {
    fn new(config: Config, allowlist: Vec<u32>) -> Self {
        Self {
            config,
            allowlist,
            monitors: BTreeMap::new(),
            windows: HashMap::new(),
            motions: HashMap::new(),
            drag: None,
            resize: None,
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
        let ids: HashSet<_> = available.iter().map(|monitor| monitor.id).collect();
        for monitor in available {
            self.monitors
                .entry(monitor.id)
                .and_modify(|state| state.work = monitor.work)
                .or_insert_with(|| Monitor::new(monitor.work));
        }
        let closed: Vec<_> = self
            .windows
            .keys()
            .copied()
            .filter(|id| !platform::is_window(*id))
            .collect();
        for id in closed {
            self.remove_tile(id);
            self.windows.remove(&id);
        }
        let minimized: Vec<_> = self
            .windows
            .iter()
            .filter_map(|(id, window)| {
                let minimized = platform::is_minimized(*id);
                (window.minimized != minimized).then_some((*id, minimized))
            })
            .collect();
        for (id, minimized) in minimized {
            if minimized {
                self.remove_tile(id);
            }
            self.windows.get_mut(&id).unwrap().minimized = minimized;
            if !minimized {
                self.insert_tile(id);
            }
        }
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
                if window.floating
                    && window.fullscreen.is_none()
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
        for window in platform::windows() {
            if let Some(managed) = self.windows.get(&window.id) {
                if window.maximized && !managed.floating && managed.fullscreen.is_none() {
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
                    shown: true,
                    placement,
                    fullscreen: None,
                },
            );
            if window.maximized && !self.windows[&window.id].floating {
                platform::restore(window.id);
            }
            self.insert_tile(window.id);
        }
        self.remember_focus();
        self.relayout();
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
        platform::foreground().filter(|id| self.windows.contains_key(id))
    }

    fn current_monitor(&self) -> Option<usize> {
        self.focused()
            .map(|id| self.windows[&id].monitor)
            .or_else(|| {
                let (x, y) = input::cursor();
                self.monitors
                    .iter()
                    .find(|(_, monitor)| monitor.work.contains(x, y))
                    .map(|(id, _)| *id)
            })
            .or_else(|| self.monitors.keys().next().copied())
    }

    fn target(&mut self, id: WindowId, to: Rect) {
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
        if self.config.animation_duration.is_zero() {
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
            if window.shown != active {
                platform::show(*id, active);
                window.shown = active;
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

    fn animate(&mut self) {
        let now = Instant::now();
        let duration = self.config.animation_duration.as_secs_f64();
        self.motions.retain(|id, motion| {
            if !platform::is_window(*id) {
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

    fn focus_workspace(&mut self, monitor: usize) {
        let active = self.monitors[&monitor].active;
        let preferred = self.monitors[&monitor]
            .workspaces
            .get(&active)
            .and_then(|workspace| workspace.focused);
        let id = preferred
            .filter(|id| self.windows.get(id).is_some_and(|window| !window.minimized))
            .or_else(|| {
                self.windows
                    .iter()
                    .find(|(_, window)| {
                        window.monitor == monitor && window.workspace == active && !window.minimized
                    })
                    .map(|(id, _)| *id)
            });
        if let Some(id) = id {
            platform::focus(id);
        }
    }

    fn action(&mut self, action: Action) -> bool {
        if action == Action::Exit {
            return false;
        }
        if self.drag.take().is_some() {
            self.relayout();
        }
        self.remember_focus();
        let Some(monitor) = self.current_monitor() else {
            return true;
        };
        let active = self.monitors[&monitor].active;
        let focused = self.focused();
        match action {
            Action::Focus(direction) | Action::Swap(direction) => {
                if let Some(id) = focused {
                    let area = self.area(monitor);
                    let workspace = self.monitors.get_mut(&monitor).unwrap().workspace(active);
                    if let Some(next) =
                        workspace
                            .layout
                            .neighbor(id, direction, area, self.config.inner_gap)
                    {
                        if matches!(action, Action::Swap(_)) {
                            workspace.layout.swap(id, next);
                        } else {
                            workspace.focused = Some(next);
                            platform::focus(next);
                        }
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
                if let Some(id) = focused {
                    self.remove_tile(id);
                    self.windows.get_mut(&id).unwrap().workspace = number;
                    self.insert_tile(id);
                    self.relayout();
                    self.focus_workspace(monitor);
                }
            }
            Action::Float => {
                if let Some(id) = focused {
                    self.leave_fullscreen(id);
                    self.remove_tile(id);
                    let window = self.windows.get_mut(&id).unwrap();
                    window.floating = !window.floating;
                    if !window.floating {
                        platform::restore(id);
                    }
                    self.insert_tile(id);
                }
            }
            Action::Fullscreen => {
                if let Some(id) = focused {
                    if self.windows[&id].fullscreen.is_some() {
                        self.leave_fullscreen(id);
                    } else if let Some(previous) = platform::rect(id)
                        && let Some(borderless) = Borderless::enter(id)
                    {
                        self.windows.get_mut(&id).unwrap().fullscreen = Some(Fullscreen {
                            _borderless: borderless,
                            previous,
                        });
                    }
                }
            }
            _ => {}
        }
        self.relayout();
        true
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
        let Some(window) = self.windows.get(&id) else {
            return;
        };
        if window.fullscreen.is_some() || window.minimized {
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
        platform::focus(id);
        self.motions.remove(&id);
        self.update_drag(true);
    }

    fn update_drag(&mut self, force: bool) {
        let Some(mut drag) = self.drag.take() else {
            return;
        };
        if !platform::is_window(drag.id) {
            self.relayout();
            return;
        }
        let cursor = input::cursor();
        if force || cursor != drag.last_cursor {
            drag.last_cursor = cursor;
            if drag.modifier {
                platform::move_window(
                    drag.id,
                    Rect {
                        x: drag.start_rect.x + cursor.0 - drag.start_cursor.0,
                        y: drag.start_rect.y + cursor.1 - drag.start_cursor.1,
                        ..drag.start_rect
                    },
                );
            }
            let monitor = self
                .monitors
                .iter()
                .find(|(_, monitor)| monitor.work.contains(cursor.0, cursor.1))
                .map(|(id, _)| *id)
                .unwrap_or(drag.source.0);
            let workspace = self.monitors[&monitor].active;
            drag.target = (monitor, workspace);
            let layout = &self.monitors[&monitor].workspaces[&workspace].layout;
            let area = self.area(monitor);
            let gap = self.config.inner_gap;
            drag.candidate = (drag.tiled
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
            });
            self.drag = Some(drag);
            self.relayout();
        } else {
            self.drag = Some(drag);
        }
    }

    fn finish_drag(&mut self) {
        self.update_drag(true);
        let Some(drag) = self.drag.take() else {
            return;
        };
        if let Some(candidate) = drag.candidate
            && self.windows.contains_key(&drag.id)
        {
            self.remove_tile(drag.id);
            self.monitors
                .get_mut(&drag.target.0)
                .unwrap()
                .workspace(drag.target.1)
                .layout = candidate;
            self.windows.get_mut(&drag.id).unwrap().floating = false;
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
        self.windows
            .iter()
            .filter(|(_, window)| {
                !window.minimized
                    && window.fullscreen.is_none()
                    && self
                        .monitors
                        .get(&window.monitor)
                        .is_some_and(|monitor| monitor.active == window.workspace)
            })
            .map(|(id, _)| *id)
            .collect()
    }

    fn start_resize(&mut self, id: WindowId, edges: [Option<Direction>; 2]) {
        let Some(window) = self.windows.get(&id) else {
            return;
        };
        if window.floating || window.minimized || window.fullscreen.is_some() {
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
            if neighbor != id && self.windows[&neighbor].fullscreen.is_none() {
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
}

impl Drop for Manager {
    fn drop(&mut self) {
        for (id, window) in &mut self.windows {
            if platform::is_window(*id) {
                window.fullscreen.take();
                platform::restore_placement(*id, &window.placement);
            }
        }
    }
}

pub fn run(config: Config, allowlist: Vec<u32>) -> Result<(), Box<dyn std::error::Error>> {
    let mut input = Input::new(&config.bindings)?;
    let mut manager = Manager::new(config, allowlist);
    manager.sync();
    let mut last_sync = Instant::now();
    loop {
        for event in input.poll() {
            match event {
                Event::Action(Action::Exit) => return Ok(()),
                Event::Action(action) if manager.resize.is_none() => {
                    if !manager.action(action) {
                        return Ok(());
                    }
                }
                Event::Action(_) => {}
                Event::DragStart {
                    id,
                    cursor,
                    modifier,
                } => manager.start_drag(id, cursor, modifier),
                Event::ResizeStart { id, edges } => manager.start_resize(id, edges),
                Event::DragEnd if manager.resize.is_some() => manager.finish_resize(),
                Event::DragEnd => manager.finish_drag(),
                Event::Quit => return Ok(()),
            }
        }
        if manager.resize.is_some() {
            manager.update_resize();
        } else if manager.drag.is_some() {
            manager.update_drag(false);
            if !input::left_down() {
                manager.finish_drag();
            }
        } else if last_sync.elapsed() >= Duration::from_millis(250) {
            manager.sync();
            last_sync = Instant::now();
        }
        input.set_draggable(manager.draggable());
        manager.animate();
        std::thread::sleep(Duration::from_millis(8));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbered_workspaces_keep_independent_trees() {
        let area = Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let mut monitor = Monitor::new(area);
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
}
