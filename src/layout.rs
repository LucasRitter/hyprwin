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

impl Axis {
    fn split(self, area: Rect, gap: i32) -> (Rect, Rect) {
        let length = match self {
            Self::Horizontal => area.width,
            Self::Vertical => area.height,
        }
        .max(0);
        let gap = gap.max(0).min(length);
        let first = (length - gap) / 2;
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
    Leaf(T),
    Split(Axis, Box<Node<T>>, Box<Node<T>>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout<T> {
    root: Option<Node<T>>,
}

impl<T> Default for Layout<T> {
    fn default() -> Self {
        Self { root: None }
    }
}

impl<T: Copy + Eq> Layout<T> {
    pub fn contains(&self, id: T) -> bool {
        self.ids().contains(&id)
    }

    pub fn ids(&self) -> Vec<T> {
        self.rects(Rect::default(), 0)
            .into_iter()
            .map(|(id, _)| id)
            .collect()
    }

    pub fn rects(&self, area: Rect, gap: i32) -> Vec<(T, Rect)> {
        fn visit<T: Copy>(node: &Node<T>, area: Rect, gap: i32, out: &mut Vec<(T, Rect)>) {
            match node {
                Node::Leaf(id) => out.push((*id, area)),
                Node::Split(axis, first, second) => {
                    let (a, b) = axis.split(area, gap);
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
                    let axis = match direction {
                        Direction::Left | Direction::Right => Axis::Horizontal,
                        Direction::Up | Direction::Down => Axis::Vertical,
                    };
                    let (first, second) = match direction {
                        Direction::Left | Direction::Up => (id, target),
                        Direction::Right | Direction::Down => (target, id),
                    };
                    *node = Node::Split(
                        axis,
                        Box::new(Node::Leaf(first)),
                        Box::new(Node::Leaf(second)),
                    );
                    true
                }
                Node::Leaf(_) => false,
                Node::Split(_, first, second) => {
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
                Node::Leaf(item) => (
                    if item == id {
                        None
                    } else {
                        Some(Node::Leaf(item))
                    },
                    item == id,
                ),
                Node::Split(axis, first, second) => {
                    let (first, a) = remove(*first, id);
                    let (second, b) = remove(*second, id);
                    let node = match (first, second) {
                        (Some(first), Some(second)) => {
                            Some(Node::Split(axis, Box::new(first), Box::new(second)))
                        }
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
                Node::Leaf(_) => {}
                Node::Split(_, first, second) => {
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
        if let Some((target, rect)) = target {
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

#[cfg(test)]
mod tests {
    use super::*;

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
