//! Binary layout tree for tiled panes.
//!
//! A tab is a tree of splits. Each split divides its rectangle either
//! side-by-side (Dir::Vertical, a vertical divider) or stacked
//! (Dir::Horizontal, a horizontal divider).

use serde::{Deserialize, Serialize};

pub type PaneId = u32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Dir {
    /// Side by side.
    Vertical,
    /// Stacked.
    Horizontal,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Node {
    Leaf {
        pane: PaneId,
    },
    Split {
        dir: Dir,
        ratio: f32,
        first: Box<Node>,
        second: Box<Node>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}

impl Node {
    pub fn leaf(pane: PaneId) -> Self {
        Node::Leaf { pane }
    }

    pub fn panes(&self) -> Vec<PaneId> {
        let mut out = Vec::new();
        self.collect(&mut out);
        out
    }

    fn collect(&self, out: &mut Vec<PaneId>) {
        match self {
            Node::Leaf { pane } => out.push(*pane),
            Node::Split { first, second, .. } => {
                first.collect(out);
                second.collect(out);
            }
        }
    }

    pub fn contains(&self, pane: PaneId) -> bool {
        self.panes().contains(&pane)
    }

    /// Split target and place new_pane in the second half.
    pub fn split(&mut self, target: PaneId, new_pane: PaneId, dir: Dir) -> bool {
        match self {
            Node::Leaf { pane } if *pane == target => {
                let old = *pane;
                *self = Node::Split {
                    dir,
                    ratio: 0.5,
                    first: Box::new(Node::Leaf { pane: old }),
                    second: Box::new(Node::Leaf { pane: new_pane }),
                };
                true
            }
            Node::Leaf { .. } => false,
            Node::Split { first, second, .. } => {
                first.split(target, new_pane, dir) || second.split(target, new_pane, dir)
            }
        }
    }

    /// Remove target. Returns the surviving tree, or None if the tree is now empty.
    pub fn remove(self, target: PaneId) -> Option<Node> {
        match self {
            Node::Leaf { pane } if pane == target => None,
            leaf @ Node::Leaf { .. } => Some(leaf),
            Node::Split {
                dir,
                ratio,
                first,
                second,
            } => {
                let first = first.remove(target);
                let second = second.remove(target);
                match (first, second) {
                    (Some(a), Some(b)) => Some(Node::Split {
                        dir,
                        ratio,
                        first: Box::new(a),
                        second: Box::new(b),
                    }),
                    (Some(a), None) => Some(a),
                    (None, Some(b)) => Some(b),
                    (None, None) => None,
                }
            }
        }
    }

    /// Move the divider of the split that directly contains target.
    pub fn resize(&mut self, target: PaneId, delta: f32) -> bool {
        match self {
            Node::Leaf { .. } => false,
            Node::Split {
                ratio,
                first,
                second,
                ..
            } => {
                let direct = matches!(first.as_ref(), Node::Leaf { pane } if *pane == target)
                    || matches!(second.as_ref(), Node::Leaf { pane } if *pane == target);
                if direct {
                    *ratio = (*ratio + delta).clamp(0.1, 0.9);
                    true
                } else if first.contains(target) {
                    first.resize(target, delta)
                } else if second.contains(target) {
                    second.resize(target, delta)
                } else {
                    false
                }
            }
        }
    }

    pub fn geometry(&self, area: Rect) -> Vec<(PaneId, Rect)> {
        let mut out = Vec::new();
        self.place(area, &mut out);
        out
    }

    fn place(&self, area: Rect, out: &mut Vec<(PaneId, Rect)>) {
        match self {
            Node::Leaf { pane } => out.push((*pane, area)),
            Node::Split {
                dir,
                ratio,
                first,
                second,
            } => {
                let ratio = ratio.clamp(0.1, 0.9);
                match dir {
                    Dir::Vertical => {
                        let mut left = ((area.w as f32) * ratio).round() as u16;
                        if area.w >= 2 {
                            left = left.clamp(1, area.w - 1);
                        } else {
                            left = area.w;
                        }
                        let right = area.w.saturating_sub(left);
                        first.place(Rect { w: left, ..area }, out);
                        second.place(
                            Rect {
                                x: area.x.saturating_add(left),
                                w: right,
                                ..area
                            },
                            out,
                        );
                    }
                    Dir::Horizontal => {
                        let mut top = ((area.h as f32) * ratio).round() as u16;
                        if area.h >= 2 {
                            top = top.clamp(1, area.h - 1);
                        } else {
                            top = area.h;
                        }
                        let bottom = area.h.saturating_sub(top);
                        first.place(Rect { h: top, ..area }, out);
                        second.place(
                            Rect {
                                y: area.y.saturating_add(top),
                                h: bottom,
                                ..area
                            },
                            out,
                        );
                    }
                }
            }
        }
    }

    pub fn swap(&mut self, a: PaneId, b: PaneId) {
        match self {
            Node::Leaf { pane } => {
                if *pane == a {
                    *pane = b;
                } else if *pane == b {
                    *pane = a;
                }
            }
            Node::Split { first, second, .. } => {
                first.swap(a, b);
                second.swap(a, b);
            }
        }
    }
}

/// Next pane in visual order, wrapping.
pub fn cycle(panes: &[PaneId], current: PaneId, step: isize) -> PaneId {
    if panes.is_empty() {
        return current;
    }
    let idx = panes.iter().position(|p| *p == current).unwrap_or(0) as isize;
    let len = panes.len() as isize;
    let next = (idx + step).rem_euclid(len) as usize;
    panes[next]
}

/// Scrolling layout: equal columns laid out left to right.
pub fn scroll_geometry(panes: &[PaneId], area: Rect, focus: PaneId) -> Vec<(PaneId, Rect)> {
    if panes.is_empty() {
        return Vec::new();
    }
    let col_w = (area.w / 2).max(1);
    let focus_idx = panes.iter().position(|p| *p == focus).unwrap_or(0);
    let offset = (focus_idx as u16).saturating_mul(col_w);
    panes
        .iter()
        .enumerate()
        .map(|(i, pane)| {
            let x = area.x + (i as u16).saturating_mul(col_w);
            let x = x.saturating_sub(offset);
            (
                *pane,
                Rect {
                    x,
                    y: area.y,
                    w: col_w.min(area.w),
                    h: area.h,
                },
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area() -> Rect {
        Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 40,
        }
    }

    #[test]
    fn split_places_new_pane_beside_target() {
        let mut tree = Node::leaf(1);
        assert!(tree.split(1, 2, Dir::Vertical));
        assert_eq!(tree.panes(), vec![1, 2]);
        let geo = tree.geometry(area());
        assert_eq!(geo.len(), 2);
        assert_eq!(geo[0].1.w + geo[1].1.w, 100);
        assert_eq!(geo[1].1.x, geo[0].1.w);
    }

    #[test]
    fn nested_horizontal_split_stacks() {
        let mut tree = Node::leaf(1);
        tree.split(1, 2, Dir::Vertical);
        tree.split(2, 3, Dir::Horizontal);
        assert_eq!(tree.panes(), vec![1, 2, 3]);
        let geo = tree.geometry(area());
        let p2 = geo.iter().find(|(id, _)| *id == 2).unwrap().1;
        let p3 = geo.iter().find(|(id, _)| *id == 3).unwrap().1;
        assert_eq!(p2.x, p3.x);
        assert_eq!(p2.h + p3.h, 40);
        assert_eq!(p3.y, p2.h);
    }

    #[test]
    fn remove_promotes_sibling() {
        let mut tree = Node::leaf(1);
        tree.split(1, 2, Dir::Vertical);
        tree.split(2, 3, Dir::Horizontal);
        let tree = tree.remove(2).unwrap();
        assert_eq!(tree.panes(), vec![1, 3]);
        assert!(tree.remove(1).unwrap().remove(3).is_none());
    }

    #[test]
    fn resize_changes_ratio_and_clamps() {
        let mut tree = Node::leaf(1);
        tree.split(1, 2, Dir::Vertical);
        assert!(tree.resize(1, 0.2));
        let geo = tree.geometry(area());
        assert_eq!(geo[0].1.w, 70);
        assert!(tree.resize(2, 5.0));
        let geo = tree.geometry(area());
        assert_eq!(geo[0].1.w, 90);
    }

    #[test]
    fn cycle_wraps_both_ways() {
        let panes = [1, 2, 3];
        assert_eq!(cycle(&panes, 3, 1), 1);
        assert_eq!(cycle(&panes, 1, -1), 3);
    }

    #[test]
    fn scroll_layout_keeps_focus_visible() {
        let panes = [1, 2, 3, 4];
        let geo = scroll_geometry(&panes, area(), 3);
        let focused = geo.iter().find(|(id, _)| *id == 3).unwrap().1;
        assert_eq!(focused.x, 0);
        assert_eq!(focused.w, 50);
    }

    #[test]
    fn swap_exchanges_panes() {
        let mut tree = Node::leaf(1);
        tree.split(1, 2, Dir::Vertical);
        tree.swap(1, 2);
        assert_eq!(tree.panes(), vec![2, 1]);
    }
}
