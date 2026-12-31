//! A workspace owns its terminals once. Leaves only refer to stable tab IDs.
use super::{App, Highlight, OutputDamage, PAD, TOP, Tab, Target, TextPos, Workspace};
use serde::{Deserialize, Serialize};
use std::ops::Range;

#[cfg(test)]
pub(crate) mod tests;

const GAP: i32 = 5;
const GRAB: i32 = 2;
const MIN_ROWS: i32 = 2;

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub(crate) struct Area {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

impl Area {
    pub(crate) fn close_button(self, line_height: i32) -> Area {
        Area {
            left: self.left + self.width - PAD,
            top: self.top,
            width: PAD - GRAB,
            height: line_height,
        }
    }

    // The first row's command menu shares the left gutter with the command guide.
    pub(crate) fn command_margin(self, split: bool, row: usize) -> Range<i32> {
        if split && row == 0 {
            self.left + 3..self.left + PAD
        } else {
            let right = self.left + self.width;
            right - PAD + 1..right
        }
    }

    pub fn contains(self, x: i32, y: i32) -> bool {
        (self.left..self.left + self.width).contains(&x)
            && (self.top..self.top + self.height).contains(&y)
    }
    pub(super) fn size(self, cw: i32, lh: i32) -> (usize, usize) {
        (
            ((self.width - 2 * PAD) / cw).clamp(8, 1000) as usize,
            (self.height / lh).clamp(2, 500) as usize,
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) enum Axis {
    Right,
    Down,
}

// Keep the session's original thousandths. On wide desktops a thousandth can
// span several columns, so retain the rounding error in millionths as well.
#[derive(Clone, Copy, Serialize, Deserialize)]
struct SplitRatio {
    #[serde(rename = "ratio")]
    per_mille: u16,
    #[serde(default)]
    remainder: i16,
}

impl SplitRatio {
    const HALF: Self = Self::from_per_mille(500);

    fn from_parts(first: f64, span: i32) -> Self {
        let parts = (first * 1000.0 / f64::from(span)).clamp(1.0, 999.0);
        Self {
            per_mille: parts.round() as u16,
            remainder: ((parts - parts.round()) * 1000.0).round() as i16,
        }
    }

    const fn from_per_mille(per_mille: u16) -> Self {
        Self {
            per_mille,
            remainder: 0,
        }
    }

    fn portion(self, length: i32) -> i32 {
        let parts = i64::from(self.per_mille) * 1000 + i64::from(self.remainder);
        ((i64::from(length) * parts + 500_000) / 1_000_000) as i32
    }
}

#[derive(Clone, Serialize, Deserialize)]
enum Node {
    Leaf {
        tabs: Vec<usize>,
        selected: usize,
    },
    Split {
        axis: Axis,
        #[serde(flatten)]
        ratio: SplitRatio,
        children: Box<[Node; 2]>,
    },
}

#[derive(Clone, Copy)]
struct Divider {
    parent: Area,
    area: Area,
    axis: Axis,
}

impl Divider {
    fn contains(self, x: i32, y: i32) -> bool {
        let mut area = self.area;
        if self.axis == Axis::Right {
            area.left -= GRAB;
            area.width += 2 * GRAB;
        }
        area.contains(x, y)
    }
}

#[derive(Clone, Copy)]
struct Drag {
    index: usize,
    offset: i32,
}

#[derive(Clone, PartialEq)]
struct Painted {
    scroll: u64,
    origin: Option<u16>,
    palette: u64,
    reverse_video: bool,
    images: u64,
    alternate: bool,
    running: bool,
    has_marks: bool,
    history: Option<(TextPos, usize)>,
    cursor: Option<(usize, usize, hayatty_vt::CursorShape, bool)>,
    overlay: bool,
    close_hover: bool,
}

#[derive(Clone)]
struct Pane {
    id: usize,
    area: Area,
    painted: Option<Painted>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Splits {
    root: Node,
    zoom: bool,
    #[serde(skip)]
    panes: Vec<Pane>,
    #[serde(skip)]
    dividers: Vec<Divider>,
    #[serde(skip)]
    dragging: Option<Drag>,
    #[serde(skip)]
    painted_preedit: String,
    #[serde(skip)]
    painted_mouse_status: Option<&'static str>,
    #[serde(skip)]
    painted_highlight: Option<Highlight>,
    #[serde(skip)]
    painted_pinned: Option<String>,
    #[serde(skip)]
    painted_actions: Option<bool>,
}

impl Axis {
    pub(crate) fn command(self) -> super::menubar::Command {
        use super::menubar::Command;
        match self {
            Self::Right => Command::SplitRight,
            Self::Down => Command::SplitDown,
        }
    }

    fn minimum(self, line: i32, [(w1, h1), (w2, h2)]: [(i32, i32); 2]) -> (i32, i32) {
        match self {
            Self::Right => (w1 + GAP + w2, h1.max(h2)),
            Self::Down => (w1.max(w2), h1 + line + h2),
        }
    }

    fn partition(
        self,
        area: Area,
        cell: (i32, i32),
        ratio: SplitRatio,
        children: &[Node; 2],
    ) -> (Area, Area, Area) {
        self.divide(
            area,
            cell.1,
            ratio,
            children.each_ref().map(|c| c.minimum(cell)),
        )
    }

    fn divide(
        self,
        area: Area,
        line: i32,
        ratio: SplitRatio,
        [(w1, h1), (w2, h2)]: [(i32, i32); 2],
    ) -> (Area, Area, Area) {
        match self {
            Axis::Right => {
                let span = area.width - GAP;
                let width = ratio.portion(span).clamp(w1, span - w2);
                (
                    Area { width, ..area },
                    Area {
                        left: area.left + width,
                        width: GAP,
                        ..area
                    },
                    Area {
                        left: area.left + width + GAP,
                        width: span - width,
                        ..area
                    },
                )
            }
            Axis::Down => {
                let span = area.height - line;
                let height = (ratio.portion(span / line) * line).clamp(h1, span - h2);
                (
                    Area { height, ..area },
                    Area {
                        top: area.top + height,
                        height: line,
                        ..area
                    },
                    Area {
                        top: area.top + height + line,
                        height: span - height,
                        ..area
                    },
                )
            }
        }
    }
}

impl Node {
    // The sibling subtree fills the gap. Follow the edge facing the removed leaf,
    // preferring the top or left pane when both touch that edge.
    fn expanding_neighbor(&self, id: usize) -> Option<usize> {
        let Self::Split { children, axis, .. } = self else {
            return None;
        };
        for (side, child) in children.iter().enumerate() {
            if matches!(child, Self::Leaf { selected, .. } if *selected == id) {
                let mut neighbor = &children[1 - side];
                loop {
                    match neighbor {
                        Self::Leaf { selected, .. } => return Some(*selected),
                        Self::Split {
                            axis: split,
                            children,
                            ..
                        } => {
                            neighbor = &children[if split == axis { side } else { 0 }];
                        }
                    }
                }
            }
        }
        children
            .iter()
            .find_map(|child| child.expanding_neighbor(id))
    }

    fn leaf(&self, id: usize) -> Option<(&[usize], usize)> {
        match self {
            Self::Leaf { tabs, selected } => tabs.contains(&id).then_some((tabs, *selected)),
            Self::Split { children, .. } => children.iter().find_map(|c| c.leaf(id)),
        }
    }

    fn leaf_mut(&mut self, id: usize) -> Option<&mut Self> {
        match self {
            Self::Leaf { tabs, .. } if !tabs.contains(&id) => None,
            Self::Leaf { .. } => Some(self),
            Self::Split { children, .. } => children.iter_mut().find_map(|c| c.leaf_mut(id)),
        }
    }

    // Prune a closed tab or a whole set of tabs from a context-menu action.
    fn retain(&mut self, tabs: &[Tab], preferred: usize) -> bool {
        match self {
            Self::Leaf {
                tabs: ids,
                selected,
            } => {
                ids.retain(|id| tabs.iter().any(|t| t.id == *id));
                let Some(&first) = ids.first() else {
                    return false;
                };
                if !ids.contains(selected) {
                    *selected = if ids.contains(&preferred) {
                        preferred
                    } else {
                        first
                    };
                }
            }
            Self::Split { children, .. } => {
                let keep = children
                    .each_mut()
                    .map(|child| child.retain(tabs, preferred));
                if !keep[0] && !keep[1] {
                    return false;
                }
                if keep[0] != keep[1] {
                    *self = std::mem::take(&mut children[usize::from(keep[1])]);
                }
            }
        }
        true
    }

    fn map_ids(&mut self, f: &mut impl FnMut(usize) -> usize) {
        match self {
            Self::Leaf { tabs, selected } => {
                *selected = f(*selected);
                for id in tabs {
                    *id = f(*id);
                }
            }
            Self::Split { children, .. } => {
                for child in children.iter_mut() {
                    child.map_ids(f);
                }
            }
        }
    }

    fn validate(&self, seen: &mut [bool]) -> bool {
        match self {
            Self::Leaf { tabs, selected } => {
                tabs.contains(selected)
                    && tabs.iter().all(|&id| {
                        id > 0 && id <= seen.len() && !std::mem::replace(&mut seen[id - 1], true)
                    })
            }
            Self::Split {
                children, ratio, ..
            } => {
                (1..1000).contains(&ratio.per_mille)
                    && (-500..=500).contains(&ratio.remainder)
                    && children.iter().all(|child| child.validate(seen))
            }
        }
    }

    fn leaf_minimum(cell: (i32, i32)) -> (i32, i32) {
        (2 * PAD + 8 * cell.0, MIN_ROWS * cell.1)
    }

    fn minimum(&self, cell: (i32, i32)) -> (i32, i32) {
        match self {
            Self::Leaf { .. } => Self::leaf_minimum(cell),
            Self::Split { axis, children, .. } => {
                axis.minimum(cell.1, children.each_ref().map(|c| c.minimum(cell)))
            }
        }
    }

    // Preview a resize without changing the live panes, dividers or paint state.
    fn area_for(&self, id: usize, area: Area, cell: (i32, i32)) -> Option<Area> {
        match self {
            Self::Leaf { selected, .. } => (*selected == id).then_some(area),
            Self::Split {
                axis,
                ratio,
                children,
            } => {
                let (first, _, last) = axis.partition(area, cell, *ratio, children);
                children[0]
                    .area_for(id, first, cell)
                    .or_else(|| children[1].area_for(id, last, cell))
            }
        }
    }

    // Vertical boundaries use whole rows so a shared RowGrid works at fractional DPI.
    fn arrange(
        &self,
        area: Area,
        cell: (i32, i32),
        panes: &mut Vec<Pane>,
        dividers: &mut Vec<Divider>,
    ) {
        match self {
            Self::Leaf { selected, .. } => panes.push(Pane {
                id: *selected,
                area,
                painted: None,
            }),
            Self::Split {
                axis,
                ratio,
                children,
            } => {
                let (first, bar, last) = axis.partition(area, cell, *ratio, children);
                dividers.push(Divider {
                    parent: area,
                    area: bar,
                    axis: *axis,
                });
                children[0].arrange(first, cell, panes, dividers);
                children[1].arrange(last, cell, panes, dividers);
            }
        }
    }

    // A perpendicular split shares one interval on this axis, as do all tabs in a leaf.
    fn intervals(&self, along: Axis) -> i32 {
        match self {
            Self::Split { axis, children, .. } if *axis == along => {
                children[0].intervals(along) + children[1].intervals(along)
            }
            _ => 1,
        }
    }

    fn equalize(&mut self, area: Area, cell: (i32, i32)) {
        let Self::Split {
            axis,
            ratio,
            children,
        } = self
        else {
            return;
        };
        let [a, b] = children.each_ref().map(|c| c.intervals(*axis));
        let (length, gap) = match axis {
            Axis::Right => (area.width, GAP),
            Axis::Down => (area.height / cell.1, 1),
        };
        // Share only the usable space. The first child also needs its internal dividers.
        let unit = f64::from(length - (a + b - 1) * gap) / f64::from(a + b);
        let first = unit * f64::from(a) + f64::from((a - 1) * gap);
        *ratio = SplitRatio::from_parts(first, length - gap);

        // Use the same rounding and minimum dimensions that the final layout will see.
        let (first, _, last) = axis.partition(area, cell, *ratio, children);
        children[0].equalize(first, cell);
        children[1].equalize(last, cell);
    }

    // Same pre-order as arrange, without storing a path for every divider.
    fn split_at(&mut self, index: &mut usize) -> Option<&mut Self> {
        if *index == 0 && matches!(self, Self::Split { .. }) {
            return Some(self);
        }
        let Self::Split { children, .. } = self else {
            return None;
        };
        *index -= 1;
        children.iter_mut().find_map(|child| child.split_at(index))
    }
}

impl Default for Node {
    fn default() -> Self {
        Self::Leaf {
            tabs: vec![],
            selected: 0,
        }
    }
}

impl Splits {
    fn divider_at(&self, x: i32, y: i32) -> Option<(usize, &Divider)> {
        // Children follow their parent in arrange. At a T-junction, prefer
        // the child's visible end over the parent's expanded grab area.
        self.dividers
            .iter()
            .enumerate()
            .rev()
            .find(|(_, d)| d.contains(x, y))
    }

    pub(super) fn pane_tabs(&self, id: usize) -> Option<&[usize]> {
        let (tabs, selected) = self.root.leaf(id)?;
        (selected == id).then_some(tabs)
    }

    pub(crate) fn saved(&self, tabs: &[Tab]) -> Self {
        let mut root = self.root.clone();
        root.map_ids(&mut |id| tabs.iter().position(|t| t.id == id).unwrap() + 1);
        Self::new(root, self.zoom)
    }

    pub(crate) fn valid(&self, count: usize, active: usize) -> bool {
        let mut seen = vec![false; count];
        matches!(self.root, Node::Split { .. })
            && self.root.validate(&mut seen)
            && seen.iter().all(|&v| v)
            && self
                .root
                .leaf(active + 1)
                .is_some_and(|(_, id)| id == active + 1)
    }

    fn new(root: Node, zoom: bool) -> Self {
        Self {
            root,
            zoom,
            panes: vec![],
            dividers: vec![],
            dragging: None,
            painted_preedit: String::new(),
            painted_mouse_status: None,
            painted_highlight: None,
            painted_pinned: None,
            painted_actions: None,
        }
    }

    pub(super) fn add(&mut self, from: usize, id: usize) {
        if let Some(Node::Leaf { tabs, selected }) = self.root.leaf_mut(from) {
            tabs.push(id);
            *selected = id;
        }
    }

    pub(super) fn replacement(&self, tabs: &[Tab], active: usize, closing: usize) -> Option<usize> {
        if closing != active {
            return Some(tabs[active].id);
        }
        let (ids, _) = self.root.leaf(tabs[active].id)?;
        tabs.iter()
            .skip(closing + 1)
            .chain(tabs[..closing].iter().rev())
            .find(|t| ids.contains(&t.id))
            .map(|t| t.id)
    }

    pub(super) fn selected(&self, id: usize) -> bool {
        self.visible_area(id).is_some()
    }

    pub(super) fn visible_area(&self, id: usize) -> Option<Area> {
        self.panes.iter().find(|p| p.id == id).map(|p| p.area)
    }

    pub(super) fn area(&self, id: usize) -> Option<Area> {
        let (_, selected) = self.root.leaf(id)?;
        self.visible_area(selected)
    }

    fn fits(&self, area: Area, cell: (i32, i32)) -> bool {
        let (w, h) = self.root.minimum(cell);
        !self.zoom && area.width >= w && area.height >= h
    }

    fn layout(&mut self, active: usize, area: Area, cell: (i32, i32)) {
        self.panes.clear();
        self.dividers.clear();
        if !self.fits(area, cell) {
            self.panes.push(Pane {
                id: active,
                area,
                painted: None,
            });
            self.dragging = None;
        } else {
            self.root
                .arrange(area, cell, &mut self.panes, &mut self.dividers);
        }
    }
}

impl Workspace {
    pub(super) fn remove_pane_tabs(&mut self, id: usize) -> Option<usize> {
        let active = self.tab().id;
        let splits = self.splits.as_ref()?;
        let ids = splits.pane_tabs(id)?;
        // A tab can be anywhere in the strip, even between tabs of another pane.
        let next = if ids.contains(&active) {
            splits.root.expanding_neighbor(id)
        } else {
            Some(active)
        };
        self.tabs.retain(|t| !ids.contains(&t.id));
        Some(
            self.tabs
                .iter()
                .position(|t| Some(t.id) == next)
                .unwrap_or(0),
        )
    }

    pub(super) fn prune_panes(&mut self, preferred: usize) -> usize {
        let Some(s) = &mut self.splits else {
            return preferred;
        };
        s.root.retain(&self.tabs, self.tabs[preferred].id);
        s.panes.clear();
        s.dragging = None;
        let chosen = s.root.leaf(self.tabs[preferred].id).unwrap().1;
        if matches!(s.root, Node::Leaf { .. }) {
            self.splits = None;
        }
        self.tabs.iter().position(|t| t.id == chosen).unwrap()
    }

    pub(super) fn cycle_in_pane(&self, reverse: bool) -> usize {
        let n = self.tabs.len();
        let ids = self
            .splits
            .as_ref()
            .and_then(|s| s.root.leaf(self.tab().id))
            .map(|(ids, _)| ids);
        (1..=n)
            .map(|offset| (self.active + if reverse { n - offset } else { offset }) % n)
            .find(|&i| ids.is_none_or(|ids| ids.contains(&self.tabs[i].id)))
            .unwrap()
    }
}

pub(crate) struct Updates {
    pub bands: Vec<Band>,
    pub title: bool,
    pub status: bool,
}

pub(crate) struct Band {
    pub index: usize,
    pub area: Area,
    pub rows: Range<usize>,
    // The first band of a scrolling pane carries its signed displacement in rows.
    shift: i32,
}

impl Band {
    // Only plain text scrolls by pixel transfer. Leave the fixed close button
    // in the right gutter untouched, including when scrolling backwards.
    pub(crate) fn scroll_area(&self) -> Area {
        Area {
            width: self.area.width - PAD,
            ..self.area
        }
    }
}

impl Painted {
    fn shift_from(&self, before: &Self, rows: usize) -> Option<i32> {
        let distance = self.scroll.checked_sub(before.scroll)?;
        // The generation counts every row moved, including partial and reverse
        // scrolls. Only a whole screen moves the ring origin. Below half a turn,
        // equality proves that every move was full-height and in one direction.
        if distance == 0 || distance > ((rows - 1) / 2) as u64 {
            return None;
        }
        let rows = rows as i32;
        let up = (i32::from(self.origin?) - i32::from(before.origin?)).rem_euclid(rows);
        let distance = distance as i32;
        if up == distance {
            Some(-distance)
        } else if rows - up == distance {
            Some(distance)
        } else {
            None
        }
    }
}

impl App {
    pub(crate) fn split_view(&self) -> bool {
        self.spaces
            .get(self.current)
            .is_some_and(|w| w.splits.is_some())
    }

    pub(super) fn whole_area(&self) -> Area {
        self.whole_area_for(self.width, self.height)
    }

    fn whole_area_for(&self, width: i32, height: i32) -> Area {
        let left = self.left_for(width);
        Area {
            left,
            top: TOP,
            width: width - left,
            height: self.grid_for(width, height).1 as i32 * self.font.line_height(),
        }
    }

    pub(super) fn split_grid_for(&self, width: i32, height: i32) -> Option<(usize, usize)> {
        let ws = self.workspace();
        let splits = ws.splits.as_ref()?;
        let area = self.whole_area_for(width, height);
        let cell = (self.font.cell_width(), self.font.line_height());
        if !splits.fits(area, cell) {
            return None;
        }
        let pane = splits.root.area_for(ws.tab().id, area, cell)?;
        Some(pane.size(cell.0, cell.1))
    }

    pub(crate) fn pane_area(&self) -> Area {
        if self.split_view() {
            let ws = self.workspace();
            if let Some(area) = ws.splits.as_ref().and_then(|s| s.area(ws.tab().id)) {
                return area;
            }
        }
        Area {
            left: self.left(),
            top: TOP,
            width: self.width - self.left(),
            height: self.height - TOP - super::BOTTOM,
        }
    }

    pub(super) fn arrange_panes(&mut self) {
        let area = self.whole_area();
        let cell = (self.font.cell_width(), self.font.line_height());
        for ws in &mut self.spaces {
            if let Some(s) = &mut ws.splits {
                s.layout(ws.tabs[ws.active].id, area, cell);
            }
        }
    }

    pub(super) fn select_pane_tab(&mut self, index: usize) {
        let ws = &mut self.spaces[self.current];
        let Some(s) = &mut ws.splits else { return };
        let id = ws.tabs[index].id;
        if let Some(Node::Leaf { selected, .. }) = s.root.leaf_mut(id) {
            *selected = id;
        }
        ws.active = index;
        self.chrome_dirty = true;
        // Switching a pane's tab keeps the grid. Do not walk or resize other terminals.
        if let Some((ids, _)) = s.root.leaf(id)
            && let Some(pane) = s.panes.iter_mut().find(|p| ids.contains(&p.id))
        {
            pane.id = id;
            self.start_visible_panes();
        } else {
            self.resize(self.width, self.height);
        }
    }

    pub(super) fn start_visible_panes(&mut self) {
        if !self.split_view() {
            return;
        }
        let show_others = !self.filtering();
        let window = self.resizing().then(|| self.window_layout());
        let mut resized = false;
        for i in 0..self.workspace().tabs.len() {
            let ws = self.workspace();
            let area = ws.splits.as_ref().unwrap().visible_area(ws.tabs[i].id);
            let shown = !self.presentation.hidden && (i == ws.active || show_others);
            if shown && let Some(area) = area {
                self.start_restored_shell(self.current, i);
                let tab = &mut self.spaces[self.current].tabs[i];
                // The header is painted before the next output event. Keep alerts until selection.
                tab.unread = false;
                // 切り替え先では入力先以外のペインも、表示通知より先に反映する。
                if let Some(window) = &window {
                    resized |= window.for_area(area).apply(tab, true);
                }
                tab.restore_history();
            }
            self.spaces[self.current].tabs[i].set_visible(shown && area.is_some());
        }
        if resized {
            self.enforce_scrollback();
        }
    }

    // 初回も、下の余白を除いた実際の行数で判定する。
    pub(crate) fn split_destination(&self, axis: Axis) -> Result<Area, &'static str> {
        if !self.marked.is_empty() {
            return Err(tr!("変換を確定してください", "Finish composing text"));
        }
        if self.filtering() {
            return Err(tr!("フィルタを閉じてください", "Close the filter"));
        }
        if !self.terminal_input_active() {
            return Err(tr!("端末に戻ってください", "Return to the terminal"));
        }
        let area = if let Some(s) = &self.workspace().splits {
            if s.zoom {
                return Err(tr!(
                    "「表示」でペインを復元してください",
                    "Restore the pane in View"
                ));
            }
            if s.dividers.is_empty() {
                return Err(tr!("ウィンドウを広げてください", "Enlarge the window"));
            }
            self.pane_area()
        } else {
            self.whole_area()
        };
        let line = self.font.line_height();
        let children = [Node::leaf_minimum((self.font.cell_width(), line)); 2];
        let (width, height) = axis.minimum(line, children);
        if area.width < width {
            return Err(tr!("幅を広げてください", "Widen the pane"));
        }
        if area.height < height {
            return Err(tr!("高さを増やしてください", "Make the pane taller"));
        }
        Ok(axis.divide(area, line, SplitRatio::HALF, children).2)
    }

    fn split(&mut self, axis: Axis) {
        if self.split_destination(axis).is_err() {
            return;
        }
        let launch = self.tab().shell_launch();
        let ws = &mut self.spaces[self.current];
        let old = ws.tab().id;
        let next = ws.next_tab;
        let mut splits = ws.splits.take().unwrap_or_else(|| {
            Box::new(Splits::new(
                Node::Leaf {
                    tabs: ws.tabs.iter().map(|t| t.id).collect(),
                    selected: old,
                },
                false,
            ))
        });
        splits.dragging = None;
        let node = splits.root.leaf_mut(old).unwrap();
        *node = Node::Split {
            axis,
            ratio: SplitRatio::HALF,
            children: Box::new([
                std::mem::take(node),
                Node::Leaf {
                    tabs: vec![next],
                    selected: next,
                },
            ]),
        };
        splits.zoom = false;
        // Start the new PTY only after the new grid has been calculated.
        self.append_tab(launch, true);
        let ws = &mut self.spaces[self.current];
        ws.splits = Some(splits);
        let i = ws.active;
        self.select_tab(i);
    }

    pub(crate) fn pane_key(&mut self, key: char, shift: bool) -> bool {
        if !self.terminal_input_active() || !self.marked.is_empty() {
            return false;
        }
        match key {
            'd' => self.split(if shift { Axis::Down } else { Axis::Right }),
            'z' if self.split_view() => {
                let s = self.spaces[self.current].splits.as_mut().unwrap();
                s.zoom = !s.zoom;
                self.resize(self.width, self.height);
            }
            'e' if self.split_view() => {
                let mut area = self.whole_area();
                let cell = (self.font.cell_width(), self.font.line_height());
                let s = self.spaces[self.current].splits.as_mut().unwrap();
                // A narrow window shows only the active tab until the full tree fits again.
                let (w, h) = s.root.minimum(cell);
                area.width = area.width.max(w);
                area.height = area.height.max(h);
                s.root.equalize(area, cell);
                s.zoom = false;
                self.resize(self.width, self.height);
            }
            '←' | '→' | '↑' | '↓' if self.split_view() => {
                let from = self.pane_area();
                let s = self.workspace().splits.as_ref().unwrap();
                let from_x = from.left..from.left + from.width;
                let from_y = from.top..from.top + from.height;
                let distance = |a: Area| {
                    let x = a.left..a.left + a.width;
                    let y = a.top..a.top + a.height;
                    let (gap, base, other) = match key {
                        '←' => (from_x.start - x.end, &from_y, y),
                        '→' => (x.start - from_x.end, &from_y, y),
                        '↑' => (from_y.start - y.end, &from_x, x),
                        '↓' => (y.start - from_y.end, &from_x, x),
                        _ => return None,
                    };
                    if gap < 0 || base.start >= other.end || other.start >= base.end {
                        return None;
                    }
                    // Break ties along the nearest edge by twice the perpendicular center offset.
                    let offset = (base.start - other.start) + (base.end - other.end);
                    Some((gap, offset.abs()))
                };
                if let Some((_, id)) = s
                    .panes
                    .iter()
                    .filter_map(|p| Some((distance(p.area)?, p.id)))
                    .min()
                {
                    let i = self
                        .workspace()
                        .tabs
                        .iter()
                        .position(|t| t.id == id)
                        .unwrap();
                    self.select_tab(i);
                }
            }
            _ => return false,
        }
        true
    }

    // Only a click can grab the sidebar edge. A file drop still targets the whole pane.
    pub(crate) fn focus_pane_on_click(&mut self, x: i32, y: i32) -> bool {
        !self.on_sidebar_edge(x, y) && self.pane_control(x, y).is_none() && self.focus_pane(x, y)
    }

    pub(crate) fn focus_pane(&mut self, x: i32, y: i32) -> bool {
        if !self.split_view()
            || !self.terminal_input_active()
            || !self.marked.is_empty()
            || self.reporting_drag()
        {
            return false;
        }
        let hit = self.panes().find(|(_, a)| a.contains(x, y));
        if let Some((i, _)) = hit
            && i != self.workspace().active
        {
            self.select_tab(i);
            return true;
        }
        false
    }

    pub(super) fn pane_control(&self, x: i32, y: i32) -> Option<Target> {
        let splits = self.workspace().splits.as_ref()?;
        if !self.terminal_input_active() || !self.marked.is_empty() {
            return None;
        }
        if let Some((_, d)) = splits.divider_at(x, y) {
            return Some(Target::PaneResize(d.axis));
        }
        let lh = self.font.line_height();
        splits
            .panes
            .iter()
            .find(|p| p.area.close_button(lh).contains(x, y))
            .map(|p| Target::ClosePane(p.id))
    }

    pub(super) fn begin_divider(&mut self, x: i32, y: i32) -> bool {
        if !self.terminal_input_active() || !self.marked.is_empty() {
            return false;
        }
        let Some(s) = &mut self.spaces[self.current].splits else {
            return false;
        };
        let Some((index, d)) = s.divider_at(x, y) else {
            return false;
        };
        let offset = match d.axis {
            Axis::Right => x - d.area.left,
            Axis::Down => y - d.area.top,
        };
        s.dragging = Some(Drag { index, offset });
        true
    }

    pub(super) fn drag_divider(&mut self, x: i32, y: i32) -> bool {
        let area = self.whole_area();
        let ws = &mut self.spaces[self.current];
        let Some(s) = &mut ws.splits else {
            return false;
        };
        let Some(Drag { mut index, offset }) = s.dragging else {
            return false;
        };
        let d = s.dividers[index];
        let Some(Node::Split {
            children, ratio, ..
        }) = s.root.split_at(&mut index)
        else {
            return false;
        };
        let cell = (self.font.cell_width(), self.font.line_height());
        let [(w1, h1), (w2, h2)] = children.each_ref().map(|c| c.minimum(cell));
        let (position, current, span, min, other) = match d.axis {
            Axis::Right => (
                x - offset - d.parent.left,
                d.area.left - d.parent.left,
                d.parent.width - GAP,
                w1,
                w2,
            ),
            Axis::Down => {
                let lh = cell.1;
                (
                    (y - offset - d.parent.top + lh / 2) / lh,
                    (d.area.top - d.parent.top) / lh,
                    d.parent.height / lh - 1,
                    h1 / lh,
                    h2 / lh,
                )
            }
        };
        let position = position.clamp(min, span - other);
        if position == current {
            return false;
        }
        *ratio = SplitRatio::from_parts(f64::from(position), span);
        // Only the current workspace changed. The window and tab strip still fit as before.
        s.layout(ws.tabs[ws.active].id, area, cell);
        self.apply_layout();
        true
    }

    pub(super) fn dragging_divider(&self) -> bool {
        self.spaces
            .get(self.current)
            .and_then(|ws| ws.splits.as_ref())
            .is_some_and(|s| s.dragging.is_some())
    }

    pub(super) fn stop_divider(&mut self) {
        if self.dragging_divider() {
            self.spaces[self.current].splits.as_mut().unwrap().dragging = None;
            // The last move already placed the panes. Catch up deferred sizes
            // without invalidating a paint that finished before release.
            if !self.live_resize {
                self.resize_all_tabs();
            }
        }
    }

    pub(crate) fn panes(&self) -> impl Iterator<Item = (usize, Area)> + '_ {
        let ws = self.workspace();
        ws.splits
            .iter()
            .flat_map(|s| &s.panes)
            .filter_map(|p| Some((ws.tabs.iter().position(|t| t.id == p.id)?, p.area)))
    }

    // Validate every pane before moving pixels. Failed transfers replace that
    // pane's disjoint bands with a single full-height repaint.
    pub(crate) fn pane_updates(
        &self,
        damage: &OutputDamage,
        scale: f32,
        mut transfer: impl FnMut(&Band, i32) -> bool,
    ) -> Option<Updates> {
        // Changing the scale also rebuilds the layout and drops all Painted records.
        if scale != self.display_scale() {
            return None;
        }
        let mut updates = self.pane_damage(damage)?;
        let mut failed = None;
        updates.bands.retain_mut(|part| {
            if failed == Some(part.index) {
                return false;
            }
            if part.shift != 0 && !transfer(part, part.shift) {
                failed = Some(part.index);
                part.rows = 0..self.workspace().tabs[part.index].term.rows();
            }
            true
        });
        Some(updates)
    }

    #[cfg(test)]
    pub(crate) fn pane_changes(&self, damage: &OutputDamage) -> Option<Vec<Band>> {
        self.pane_damage(damage).map(|updates| updates.bands)
    }

    fn pane_damage(&self, damage: &OutputDamage) -> Option<Updates> {
        let ws = self.workspace();
        let splits = ws.splits.as_ref()?;
        let pointer = self.pointer_damage();
        if self.chrome_dirty
            || !self.terminal_input_active()
            || self.insertion_line().is_some()
            || self.marked != splits.painted_preedit
            || pointer.window
        {
            return None;
        }
        let highlight = Highlight::new(self);
        let mut bands = Vec::new();
        for (slot, pane) in splits.panes.iter().enumerate() {
            let index = ws.tabs.iter().position(|t| t.id == pane.id)?;
            let tab = &ws.tabs[index];
            let before = pane.painted.as_ref()?;
            let now = self.painted_pane(index);
            let active = index == ws.active;
            if before.overlay
                || now.overlay
                || (active && (before.running != now.running || before.alternate != now.alternate))
                // Entering or leaving history toggles the Latest button.
                || (active && before.history.is_some() != now.history.is_some())
                || (!self.marked.is_empty() && before.cursor != now.cursor)
            {
                return None;
            }
            // Several reads can clear live row marks before a mixed page is painted.
            let full = (active && self.reading_dirty)
                || before.history != now.history
                || before.images != now.images
                || before.alternate != now.alternate
                || before.reverse_video != now.reverse_video
                || before.palette != now.palette;
            let rows = 0..tab.term.rows();
            let start = bands.len();
            let painted = damage.panes.get(slot);
            let text_changed = |row| {
                self.pane_dirty(index, row)
                    && painted.is_none_or(|pane| !pane.text.matches(self, index, row))
            };
            let mut paint = |rows| {
                bands.push(Band {
                    index,
                    area: pane.area,
                    rows,
                    shift: 0,
                })
            };
            let scrolled = before.scroll != now.scroll;
            let close_changed = before.close_hover != now.close_hover;
            if scrolled
                && !full
                && now.history.is_none()
                && !before.has_marks
                && !now.has_marks
                && self.pane_images(index).is_none()
                && (!active || self.marked.is_empty())
                && let Some(shift) = now.shift_from(before, rows.end)
            {
                let target = shift.max(0) as usize..rows.end - (-shift).max(0) as usize;
                // 右分割のプレビューはどの行も同じ位置に色と境界線が付く。
                let preview = if active && self.hover == Target::Split(Axis::Down) {
                    crate::paint::PreviewRows::new(self)
                } else {
                    None
                };
                super::runs(
                    rows.clone(),
                    |row: usize| {
                        let source = row.saturating_add_signed(-shift as isize);
                        !target.contains(&row)
                            || (row == 0 && close_changed)
                            || (active && pointer.row_changed(source, row))
                            || preview.as_ref().is_some_and(|p| p.moved(source, row))
                            || text_changed(row)
                            || now.cursor.is_some_and(|c| c.0 == row)
                            || before
                                .cursor
                                .is_some_and(|c| c.0 as i32 + shift == row as i32)
                            || (active
                                && Highlight::changed(
                                    splits.painted_highlight,
                                    highlight,
                                    row,
                                    Some((&target, shift as isize)),
                                ))
                    },
                    paint,
                );
                // A nonzero shift always exposes at least one row. If the entire
                // pane was overwritten, including a reset, no copy is necessary.
                if bands[start].rows != rows {
                    bands[start].shift = shift;
                }
                continue;
            }
            let full = full || scrolled;
            let selection = active && highlight != splits.painted_highlight;
            // A wrap above a prompt can move its dots without changing the text on either row.
            // Compare against plain rows when the first command arrives. If we
            // released the old marks while idle, their rows are unknown.
            let mut marks = ((now.has_marks || before.has_marks) && !full)
                .then(|| super::repaint::pane_marks(self, index));
            let changed = |row: usize| {
                marks.as_mut().is_some_and(|m| {
                    let old = if before.has_marks {
                        painted.and_then(|p| p.marks.get(row).copied())
                    } else {
                        Some(0)
                    };
                    m.next() != old
                })
                    || (row == 0 && close_changed)
                    || (active && pointer.row_changed(row, row))
                    || (now.cursor != before.cursor
                    && [now.cursor, before.cursor]
                        .into_iter()
                        .flatten()
                        .any(|c| c.0 == row))
                    || (selection && Highlight::changed(splits.painted_highlight, highlight, row, None))
                    // The first live row follows the immutable history rows.
                    || row.checked_sub(tab.history.rows.len()).is_some_and(text_changed)
            };
            // Preedit can wrap onto a changed row below the cursor. Repaint it
            // from the cursor's pane, leaving unrelated panes untouched.
            if full || (now.cursor.is_some() && !self.marked.is_empty()) {
                if full || rows.clone().any(changed) {
                    paint(rows);
                }
            } else {
                super::runs(rows, changed, paint);
            }
        }
        Some(Updates {
            bands,
            title: pointer.title || self.pinned_name() != splits.painted_pinned.as_deref(),
            status: pointer.status
                || self.mouse_status() != splits.painted_mouse_status
                || self.command_actions() != splits.painted_actions,
        })
    }

    fn painted_pane(&self, index: usize) -> Painted {
        let tab = &self.workspace().tabs[index];
        let active = self.workspace().active == index;
        let cursor = if active && tab.shell.is_some() && tab.history.rows.is_empty() {
            let ((row, col), shape) = self.display_cursor();
            // draw_rows hides the preedit along with the cursor. A visible
            // preedit always uses a thin caret, regardless of the shell's shape.
            shape.map(|s| {
                let caret = if self.marked.is_empty() {
                    s
                } else {
                    hayatty_vt::CursorShape::Bar
                };
                (row, col, caret, self.focused)
            })
        } else {
            None
        };
        let scroll = self.pane_scroll(index);
        let alternate = self.pane_alternate(index);
        Painted {
            scroll,
            // A synchronized frame can still be displaying the old row order.
            origin: (scroll == tab.term.scroll_generation()).then_some(tab.term.row_ring_origin()),
            palette: self.pane_palette(index).generation(),
            reverse_video: self.pane_reverse_video(index),
            images: self.pane_images(index).map_or(0, |i| i.version()),
            alternate,
            running: tab.shell.is_some(),
            has_marks: !alternate && self.pane_commands(index).0.is_some(),
            history: tab.history.rows.first().map(|row| {
                (
                    TextPos {
                        line: row.line,
                        cell: row.cell_start,
                    },
                    tab.history.rows.len(),
                )
            }),
            cursor,
            close_hover: self.hover == Target::ClosePane(tab.id),
            overlay: active && (!self.terminal_input_active() || self.insertion_line().is_some()),
        }
    }

    pub(super) fn record_panes(&mut self, damage: &mut OutputDamage) {
        let mouse_status = self.mouse_status();
        let highlight = Highlight::new(self);
        let actions = self.command_actions();
        let pinned = self.pinned.as_ref().and_then(|p| p.name.as_deref());
        let splits = self.spaces[self.current].splits.as_mut().unwrap();
        splits.painted_mouse_status = mouse_status;
        splits.painted_highlight = highlight;
        splits.painted_actions = actions;
        if splits.painted_pinned.as_deref() != pinned {
            splits.painted_pinned = pinned.map(String::from);
        }
        // 変換中も隣のペインの出力で未確定文字列を描き直さずに済むようにする。
        if splits.painted_preedit != self.marked {
            splits.painted_preedit = self.marked.clone();
        }
        let n = splits.panes.len();
        // タブの入れ替えや再配置で同じ位置に別の端末が来る。履歴と絞り込みも比較しない。
        // 次の移動で捨てる行の写しは作らない。境界が止まった後の出力は、
        // アイドル時に写しを解放した場合と同じく、変更の印から描き直せる。
        if self.presentation.hidden
            || self.filtering()
            || (self.chrome_dirty && self.dragging_divider())
        {
            damage.panes = Vec::new();
        } else if self.chrome_dirty || damage.panes.len() != n {
            damage.panes = (0..n).map(|_| Default::default()).collect();
        }
        for i in 0..n {
            let ws = self.workspace();
            let id = ws.splits.as_ref().unwrap().panes[i].id;
            let index = ws.tabs.iter().position(|t| t.id == id).unwrap();
            let painted = self.painted_pane(index);
            if let Some(pane) = damage.panes.get_mut(i) {
                if painted.history.is_some() {
                    pane.text = Default::default();
                } else {
                    pane.text.record_pane(self, index, n);
                }
                if painted.has_marks {
                    pane.marks.clear();
                    pane.marks.extend(super::repaint::pane_marks(self, index));
                } else {
                    pane.marks = Vec::new();
                }
            }
            let ws = &mut self.spaces[self.current];
            ws.splits.as_mut().unwrap().panes[i].painted = Some(painted);
            if index != ws.active {
                self.clear_displayed_marks(index);
            }
        }
    }

    pub(crate) fn dividers(&self) -> impl Iterator<Item = Area> + '_ {
        self.workspace()
            .splits
            .iter()
            .flat_map(|s| s.dividers.iter().map(|d| d.area))
    }
}
