pub type WindowId = usize;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub fn contains(self, x: i32, y: i32) -> bool {
        x >= self.x
            && y >= self.y
            && x < self.x.saturating_add(self.width)
            && y < self.y.saturating_add(self.height)
    }

    pub fn inset(self, gap: i32) -> Self {
        let horizontal = gap.max(0).min(self.width.max(0) / 2);
        let vertical = gap.max(0).min(self.height.max(0) / 2);
        Self {
            x: self.x + horizontal,
            y: self.y + vertical,
            width: (self.width - horizontal * 2).max(0),
            height: (self.height - vertical * 2).max(0),
        }
    }

    fn center(self) -> (i64, i64) {
        (
            i64::from(self.x) * 2 + i64::from(self.width),
            i64::from(self.y) * 2 + i64::from(self.height),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Axis {
    Horizontal,
    Vertical,
}

const SPLIT_SCALE: u32 = 1_000_000;

impl Axis {
    fn length(self, area: Rect) -> i32 {
        match self {
            Self::Horizontal => area.width,
            Self::Vertical => area.height,
        }
        .max(0)
    }

    fn split(self, area: Rect, gap: i32, share: u32) -> (Rect, Rect) {
        let length = self.length(area);
        let gap = gap.max(0).min(length);
        let first = (i64::from(length - gap) * i64::from(share) / i64::from(SPLIT_SCALE)) as i32;
        let second = length - gap - first;
        match self {
            Self::Horizontal => (
                Rect {
                    width: first,
                    ..area
                },
                Rect {
                    x: area.x + first + gap,
                    width: second,
                    ..area
                },
            ),
            Self::Vertical => (
                Rect {
                    height: first,
                    ..area
                },
                Rect {
                    y: area.y + first + gap,
                    height: second,
                    ..area
                },
            ),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Node<T> {
    Empty,
    Leaf(T),
    Split(Axis, u32, Box<Node<T>>, Box<Node<T>>, bool),
}

impl<T: Copy + Eq> Node<T> {
    fn leaves(&self, out: &mut Vec<T>) {
        match self {
            Self::Empty => {}
            Self::Leaf(id) => out.push(*id),
            Self::Split(_, _, first, second, _) => {
                first.leaves(out);
                second.leaves(out);
            }
        }
    }

    fn contains(&self, id: &T) -> bool {
        match self {
            Self::Empty => false,
            Self::Leaf(item) => item == id,
            Self::Split(_, _, first, second, _) => first.contains(id) || second.contains(id),
        }
    }

    fn half_split(direction: Direction, id: T, remainder: Self, keep_empty: bool) -> Self {
        let axis = match direction {
            Direction::Left | Direction::Right => Axis::Horizontal,
            Direction::Up | Direction::Down => Axis::Vertical,
        };
        let leaf = Self::Leaf(id);
        let (first, second) = match direction {
            Direction::Left | Direction::Up => (leaf, remainder),
            Direction::Right | Direction::Down => (remainder, leaf),
        };
        Self::Split(
            axis,
            SPLIT_SCALE / 2,
            Box::new(first),
            Box::new(second),
            keep_empty,
        )
    }

    fn fill_vacancy(&mut self, id: T, area: Rect, gap: i32, cursor: Option<(i32, i32)>) -> bool {
        match self {
            Self::Empty if cursor.is_none_or(|(x, y)| area.contains(x, y)) => {
                *self = Self::Leaf(id);
                true
            }
            Self::Split(axis, share, first, second, _) => {
                let (a, b) = axis.split(area, gap, *share);
                first.fill_vacancy(id, a, gap, cursor) || second.fill_vacancy(id, b, gap, cursor)
            }
            _ => false,
        }
    }

    fn compact(self, preserve_reservations: bool) -> Option<Self> {
        match self {
            Self::Empty => None,
            Self::Leaf(_) => Some(self),
            Self::Split(axis, share, first, second, keep_empty) => match (
                first.compact(preserve_reservations),
                second.compact(preserve_reservations),
            ) {
                (Some(first), Some(second)) => Some(Self::Split(
                    axis,
                    share,
                    Box::new(first),
                    Box::new(second),
                    keep_empty && preserve_reservations,
                )),
                (Some(child), None) | (None, Some(child)) => Some(child),
                (None, None) => None,
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout<T> {
    root: Option<Node<T>>,
}

pub struct TileSlot<T> {
    rect: Rect,
    split: Option<(Axis, u32, bool, Vec<T>)>,
}

impl<T> Default for Layout<T> {
    fn default() -> Self {
        Self { root: None }
    }
}

impl<T: Copy + Eq> Layout<T> {
    pub fn contains(&self, id: T) -> bool {
        self.root.as_ref().is_some_and(|root| root.contains(&id))
    }

    pub fn ids(&self) -> Vec<T> {
        let mut ids = Vec::new();
        if let Some(root) = &self.root {
            root.leaves(&mut ids);
        }
        ids
    }

    pub fn slot(&self, id: T, area: Rect, gap: i32) -> Option<TileSlot<T>> {
        let rect = self
            .rects(area, gap)
            .into_iter()
            .find(|(tile, _)| *tile == id)?
            .1;
        let mut node = self.root.as_ref()?;
        let mut split = None;
        while let Node::Split(axis, share, first, second, _) = node {
            let in_first = first.contains(&id);
            let (child, sibling) = if in_first {
                (first, second)
            } else {
                (second, first)
            };
            let mut siblings = Vec::new();
            sibling.leaves(&mut siblings);
            split = Some((*axis, *share, in_first, siblings));
            node = child;
        }
        Some(TileSlot { rect, split })
    }

    pub fn restore_slot(&mut self, id: T, slot: TileSlot<T>, area: Rect, gap: i32) {
        if self.contains(id) {
            return;
        }
        let (x, y) = slot.rect.center();
        let point = ((x / 2) as i32, (y / 2) as i32);
        if let Some(root) = &mut self.root {
            if root.fill_vacancy(id, area, gap, Some(point)) {
                return;
            }
            if let Some((axis, share, in_first, mut siblings)) = slot.split {
                siblings.retain(|sibling| root.contains(sibling));
                if !siblings.is_empty() {
                    let branch = containing_branch(root, &siblings);
                    let mut leaves = Vec::new();
                    branch.leaves(&mut leaves);
                    if leaves.len() == siblings.len() {
                        let sibling = Box::new(std::mem::replace(branch, Node::Empty));
                        let restored = Box::new(Node::Leaf(id));
                        let (first, second) = if in_first {
                            (restored, sibling)
                        } else {
                            (sibling, restored)
                        };
                        *branch = Node::Split(axis, share, first, second, false);
                        return;
                    }
                }
            }
        }
        *self = self.preview_drop(id, point.0, point.1, area, gap).0;
    }

    pub fn rects(&self, area: Rect, gap: i32) -> Vec<(T, Rect)> {
        fn visit<T: Copy>(node: &Node<T>, area: Rect, gap: i32, out: &mut Vec<(T, Rect)>) {
            match node {
                Node::Empty => {}
                Node::Leaf(id) => out.push((*id, area)),
                Node::Split(axis, share, first, second, _) => {
                    let (a, b) = axis.split(area, gap, *share);
                    visit(first, a, gap, out);
                    visit(second, b, gap, out);
                }
            }
        }
        let mut out = Vec::new();
        if let Some(root) = &self.root {
            visit(root, area, gap, &mut out);
        }
        out
    }

    pub fn insert(&mut self, id: T, near: Option<T>, area: Rect, gap: i32) {
        if self.contains(id) {
            return;
        }
        if self
            .root
            .as_mut()
            .is_some_and(|root| root.fill_vacancy(id, area, gap, None))
        {
            return;
        }
        let target = near
            .filter(|near| self.contains(*near))
            .or_else(|| self.ids().last().copied());
        let Some(target) = target else {
            self.root = Some(Node::Leaf(id));
            return;
        };
        let rect = self
            .rects(area, gap)
            .into_iter()
            .find(|(item, _)| *item == target)
            .unwrap()
            .1;
        let direction = if rect.width >= rect.height {
            Direction::Right
        } else {
            Direction::Down
        };
        self.insert_at(id, target, direction);
    }

    pub fn insert_at(&mut self, id: T, target: T, direction: Direction) -> bool {
        if self.contains(id) {
            return false;
        }
        fn visit<T: Copy + Eq>(node: &mut Node<T>, id: T, target: T, direction: Direction) -> bool {
            match node {
                Node::Leaf(item) if *item == target => {
                    *node = Node::half_split(direction, id, Node::Leaf(target), false);
                    true
                }
                Node::Empty | Node::Leaf(_) => false,
                Node::Split(_, _, first, second, _) => {
                    visit(first, id, target, direction) || visit(second, id, target, direction)
                }
            }
        }
        self.root
            .as_mut()
            .is_some_and(|root| visit(root, id, target, direction))
    }

    pub fn remove(&mut self, id: T) -> bool {
        fn remove<T: Copy + Eq>(node: Node<T>, id: T) -> (Option<Node<T>>, bool) {
            match node {
                Node::Empty => (None, false),
                Node::Leaf(item) => (
                    if item == id {
                        None
                    } else {
                        Some(Node::Leaf(item))
                    },
                    item == id,
                ),
                Node::Split(axis, share, first, second, keep_empty) => {
                    let (first, a) = remove(*first, id);
                    let (second, b) = remove(*second, id);
                    let node = match (first, second) {
                        (Some(first), Some(second)) => Some(Node::Split(
                            axis,
                            share,
                            Box::new(first),
                            Box::new(second),
                            keep_empty,
                        )),
                        (Some(first), None) if keep_empty => Some(Node::Split(
                            axis,
                            share,
                            Box::new(first),
                            Box::new(Node::Empty),
                            true,
                        )),
                        (None, Some(second)) if keep_empty => Some(Node::Split(
                            axis,
                            share,
                            Box::new(Node::Empty),
                            Box::new(second),
                            true,
                        )),
                        (one, None) | (None, one) => one,
                    };
                    (node, a || b)
                }
            }
        }
        let Some(root) = self.root.take() else {
            return false;
        };
        let (root, removed) = remove(root, id);
        self.root = root;
        removed
    }

    pub fn swap(&mut self, a: T, b: T) -> bool {
        if !self.contains(a) || !self.contains(b) {
            return false;
        }
        fn visit<T: Copy + Eq>(node: &mut Node<T>, a: T, b: T) {
            match node {
                Node::Leaf(id) if *id == a => *id = b,
                Node::Leaf(id) if *id == b => *id = a,
                Node::Empty | Node::Leaf(_) => {}
                Node::Split(_, _, first, second, _) => {
                    visit(first, a, b);
                    visit(second, a, b);
                }
            }
        }
        if let Some(root) = self.root.as_mut() {
            visit(root, a, b);
        }
        true
    }

    pub fn neighbor(&self, id: T, direction: Direction, area: Rect, gap: i32) -> Option<T> {
        let rects = self.rects(area, gap);
        let from = rects.iter().find(|(item, _)| *item == id)?.1;
        let (fx, fy) = from.center();
        rects
            .into_iter()
            .filter(|(item, _)| *item != id)
            .filter_map(|(item, rect)| {
                let (x, y) = rect.center();
                let (forward, side, overlap) = match direction {
                    Direction::Left => (
                        fx - x,
                        (fy - y).abs(),
                        rect.y < from.y + from.height && rect.y + rect.height > from.y,
                    ),
                    Direction::Right => (
                        x - fx,
                        (fy - y).abs(),
                        rect.y < from.y + from.height && rect.y + rect.height > from.y,
                    ),
                    Direction::Up => (
                        fy - y,
                        (fx - x).abs(),
                        rect.x < from.x + from.width && rect.x + rect.width > from.x,
                    ),
                    Direction::Down => (
                        y - fy,
                        (fx - x).abs(),
                        rect.x < from.x + from.width && rect.x + rect.width > from.x,
                    ),
                };
                (forward > 0).then_some(((!overlap, forward * forward + side * side, side), item))
            })
            .min_by_key(|(score, _)| *score)
            .map(|(_, item)| item)
    }

    pub fn resize_edge(&mut self, id: T, area: Rect, gap: i32, edge: Direction, position: i32) {
        let (axis, first_side) = match edge {
            Direction::Left => (Axis::Horizontal, false),
            Direction::Right => (Axis::Horizontal, true),
            Direction::Up => (Axis::Vertical, false),
            Direction::Down => (Axis::Vertical, true),
        };
        if let Some(root) = self.root.as_mut()
            && root.contains(&id)
        {
            resize_split(root, id, area, gap, axis, first_side, position);
        }
    }

    pub fn edge_drop(&self, id: T, direction: Direction) -> Self {
        let mut layout = self.clone();
        layout.remove(id);
        let remainder = layout
            .root
            .and_then(|root| root.compact(false))
            .unwrap_or(Node::Empty);
        Self {
            root: Some(Node::half_split(direction, id, remainder, true)),
        }
    }

    /// Return the complete candidate tree so the preview and committed drop use identical geometry.
    pub fn preview_drop(&self, id: T, x: i32, y: i32, area: Rect, gap: i32) -> (Self, Rect) {
        let mut candidate = self.clone();
        candidate.remove(id);
        let rects = candidate.rects(area, gap);
        let target = rects
            .iter()
            .find(|(_, rect)| rect.contains(x, y))
            .or_else(|| {
                rects.iter().min_by_key(|(_, rect)| {
                    let (cx, cy) = rect.center();
                    let dx = cx - i64::from(x) * 2;
                    let dy = cy - i64::from(y) * 2;
                    dx * dx + dy * dy
                })
            });
        if candidate
            .root
            .as_mut()
            .is_some_and(|root| root.fill_vacancy(id, area, gap, Some((x, y))))
        {
            // Keep the existing split when the pointer is in its open half.
        } else if let Some((target, rect)) = target {
            let width = f64::from(rect.width.max(1));
            let height = f64::from(rect.height.max(1));
            let dx = (f64::from(x - rect.x) / width - 0.5) * 2.0;
            let dy = (f64::from(y - rect.y) / height - 0.5) * 2.0;
            let direction = if dx.abs() >= dy.abs() {
                if dx < 0.0 {
                    Direction::Left
                } else {
                    Direction::Right
                }
            } else if dy < 0.0 {
                Direction::Up
            } else {
                Direction::Down
            };
            candidate.root = candidate.root.and_then(|root| root.compact(true));
            candidate.insert_at(id, *target, direction);
        } else {
            candidate.root = Some(Node::Leaf(id));
        }
        let placeholder = candidate
            .rects(area, gap)
            .into_iter()
            .find(|(item, _)| *item == id)
            .unwrap()
            .1;
        (candidate, placeholder)
    }
}

fn containing_branch<'a, T: Copy + Eq>(node: &'a mut Node<T>, ids: &[T]) -> &'a mut Node<T> {
    let side = match &*node {
        Node::Split(_, _, first, second, _) => {
            if ids.iter().all(|id| first.contains(id)) {
                Some(true)
            } else if ids.iter().all(|id| second.contains(id)) {
                Some(false)
            } else {
                None
            }
        }
        _ => None,
    };
    match (side, node) {
        (Some(true), Node::Split(_, _, first, _, _)) => containing_branch(first, ids),
        (Some(false), Node::Split(_, _, _, second, _)) => containing_branch(second, ids),
        (_, node) => node,
    }
}

fn resize_split<T: Copy + Eq>(
    node: &mut Node<T>,
    id: T,
    area: Rect,
    gap: i32,
    target_axis: Axis,
    first_side: bool,
    position: i32,
) -> bool {
    let Node::Split(axis, share, first, second, _) = node else {
        return false;
    };
    let (first_area, second_area) = axis.split(area, gap, *share);
    let in_first = first.contains(&id);
    let (child, child_area) = if in_first {
        (first, first_area)
    } else {
        (second, second_area)
    };
    if resize_split(
        child,
        id,
        child_area,
        gap,
        target_axis,
        first_side,
        position,
    ) {
        return true;
    }
    if *axis != target_axis || in_first != first_side {
        return false;
    }

    let length = axis.length(area);
    let gap = gap.clamp(0, length);
    let available = length - gap;
    if available > 0 {
        let origin = match axis {
            Axis::Horizontal => area.x,
            Axis::Vertical => area.y,
        };
        let minimum = 64.min(available / 2);
        let offset = position.saturating_sub(origin);
        let offset = if in_first {
            offset
        } else {
            offset.saturating_sub(gap)
        };
        let first_length = offset.clamp(minimum, available - minimum);
        let scaled = u64::from(first_length as u32) * u64::from(SPLIT_SCALE);
        *share = scaled.div_ceil(available as u64) as u32;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restoring_a_tile_recovers_its_split_and_share() {
        let mut layout = Layout::default();
        layout.insert(1, None, AREA, 10);
        assert!(layout.insert_at(2, 1, Direction::Left));
        assert!(layout.insert_at(3, 1, Direction::Down));
        layout.resize_edge(2, AREA, 10, Direction::Right, AREA.x + 360);
        let original = layout.clone();
        let slot = layout.slot(2, AREA, 10).unwrap();
        assert!(layout.remove(2));
        assert_eq!(layout.rects(AREA, 10)[0].1.width, AREA.width);
        layout.restore_slot(2, slot, AREA, 10);
        assert_eq!(layout, original);
    }

    #[test]
    fn restoring_without_the_old_sibling_uses_the_previous_side() {
        let mut layout = Layout::default();
        layout.insert(1, None, AREA, 10);
        assert!(layout.insert_at(2, 1, Direction::Left));
        let slot = layout.slot(2, AREA, 10).unwrap();
        assert!(layout.remove(2));
        assert!(layout.remove(1));
        layout.insert(3, None, AREA, 10);
        layout.restore_slot(2, slot, AREA, 10);
        assert_eq!(layout.ids(), vec![2, 3]);
    }

    #[test]
    fn edge_drop_keeps_an_open_half_and_reuses_it() {
        let area = Rect {
            x: -400,
            y: 30,
            width: 800,
            height: 600,
        };
        for (edge, expected) in [
            (Direction::Left, Rect { width: 395, ..area }),
            (
                Direction::Right,
                Rect {
                    x: 5,
                    width: 395,
                    ..area
                },
            ),
            (
                Direction::Up,
                Rect {
                    height: 295,
                    ..area
                },
            ),
            (
                Direction::Down,
                Rect {
                    y: 335,
                    height: 295,
                    ..area
                },
            ),
        ] {
            let mut layout = Layout::default().edge_drop(1, edge);
            assert_eq!(layout.rects(area, 10), vec![(1, expected)]);
            layout.insert(2, Some(1), area, 10);
            assert_eq!(
                layout.rects(area, 10).iter().find(|(id, _)| *id == 1),
                Some(&(1, expected))
            );
            assert!(layout.remove(2));
            assert_eq!(layout.rects(area, 10), vec![(1, expected)]);
        }
    }

    #[test]
    fn edge_drop_rehomes_existing_tiles_in_the_opposite_half() {
        let mut layout = Layout::default();
        layout.insert(1, None, AREA, 10);
        layout.insert(2, None, AREA, 10);
        layout.insert(3, None, AREA, 10);
        let snapped = layout.edge_drop(2, Direction::Left);
        let rects = snapped.rects(AREA, 10);
        assert_eq!(rects[0], (2, Rect { width: 495, ..AREA }));
        assert_eq!(rects.len(), 3);
        assert!(rects[1..].iter().all(|(_, rect)| rect.x >= AREA.x + 505));
    }

    #[test]
    fn ordinary_drop_above_a_snapped_tile_uses_the_full_width() {
        let layout = Layout::default().edge_drop(1, Direction::Left);
        let (candidate, preview) = layout.preview_drop(2, 147, 175, AREA, 10);
        let top = Rect {
            height: 295,
            ..AREA
        };
        let bottom = Rect { y: 325, ..top };

        assert_eq!(preview, top);
        assert_eq!(candidate.rects(AREA, 10), vec![(2, top), (1, bottom)]);
    }

    #[test]
    fn ordinary_drop_into_a_vacant_half_keeps_the_existing_split() {
        let layout = Layout::default().edge_drop(1, Direction::Left);
        let (candidate, preview) = layout.preview_drop(2, 650, 175, AREA, 10);
        let left = Rect { width: 495, ..AREA };
        let right = Rect {
            x: 405,
            width: 496,
            ..AREA
        };

        assert_eq!(preview, right);
        assert_eq!(candidate.rects(AREA, 10), vec![(1, left), (2, right)]);
    }

    const AREA: Rect = Rect {
        x: -100,
        y: 20,
        width: 1001,
        height: 600,
    };

    #[test]
    fn splits_longer_axis_and_collapses_removed_leaves() {
        let mut tree = Layout::default();
        tree.insert(1, None, AREA, 10);
        tree.insert(2, Some(1), AREA, 10);
        tree.insert(3, Some(1), AREA, 10);
        let rects = tree.rects(AREA, 10);
        assert_eq!(
            rects[0].1,
            Rect {
                x: -100,
                y: 20,
                width: 495,
                height: 295
            }
        );
        assert_eq!(rects[1].1.y, 325);
        assert_eq!(rects[2].1.x, 405);
        assert!(tree.remove(3));
        assert_eq!(tree.rects(AREA, 10)[0].1.height, 600);
        tree.remove(2);
        assert_eq!(tree.rects(AREA, 10), vec![(1, AREA)]);
    }

    #[test]
    fn navigation_and_swap_preserve_geometry() {
        let mut tree = Layout::default();
        tree.insert(1, None, AREA, 10);
        tree.insert(2, Some(1), AREA, 10);
        assert_eq!(tree.neighbor(1, Direction::Right, AREA, 10), Some(2));
        assert_eq!(tree.neighbor(1, Direction::Left, AREA, 10), None);
        let before = tree.rects(AREA, 10);
        assert!(tree.swap(1, 2));
        assert_eq!(
            tree.rects(AREA, 10),
            vec![(2, before[0].1), (1, before[1].1)]
        );
    }

    #[test]
    fn resize_moves_shared_splits_and_keeps_the_outer_edges_fixed() {
        let mut tree = Layout::default();
        tree.insert(1, None, AREA, 10);
        tree.insert(2, Some(1), AREA, 10);
        tree.insert(3, Some(1), AREA, 10);

        tree.resize_edge(1, AREA, 10, Direction::Right, 460);
        tree.resize_edge(1, AREA, 10, Direction::Down, 360);
        tree.resize_edge(1, AREA, 10, Direction::Left, 30);
        let rects = tree.rects(AREA, 10);
        assert_eq!(
            rects[0].1,
            Rect {
                width: 560,
                height: 340,
                ..AREA
            }
        );
        assert_eq!(rects[1].1.y, 370);
        assert_eq!(rects[2].1.x, 470);

        tree.resize_edge(2, AREA, 10, Direction::Left, 510);
        assert_eq!(tree.rects(AREA, 10)[2].1.x, 510);
        assert!(tree.remove(3));
        assert_eq!(tree.rects(AREA, 10)[1].1.x, 510);
    }

    #[test]
    fn drag_rectangle_exactly_matches_committed_insertion() {
        let mut tree = Layout::default();
        for id in 1..=4 {
            tree.insert(id, None, AREA, 7);
        }
        for point in [(-95, 25), (890, 600), (400, 100), (-500, -500)] {
            let (candidate, preview) = tree.preview_drop(2, point.0, point.1, AREA, 7);
            assert_eq!(
                candidate
                    .rects(AREA, 7)
                    .into_iter()
                    .find(|(id, _)| *id == 2)
                    .unwrap()
                    .1,
                preview
            );
            let mut ids = candidate.ids();
            ids.sort_unstable();
            assert_eq!(ids, vec![1, 2, 3, 4]);
        }
        assert_eq!(tree.ids().len(), 4);
    }

    #[test]
    fn oversized_gaps_never_create_negative_tiles() {
        let mut tree = Layout::default();
        tree.insert(1, None, AREA, 0);
        tree.insert(2, None, AREA, 0);
        assert!(
            tree.rects(
                Rect {
                    width: 2,
                    height: 1,
                    ..Rect::default()
                },
                100
            )
            .iter()
            .all(|(_, rect)| rect.width >= 0 && rect.height >= 0)
        );
    }
}
