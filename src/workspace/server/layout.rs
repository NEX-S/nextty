//! Split geometry and the workspace view shared by attached clients.
use super::*;

pub(super) enum Node {
    Pane(PaneId),
    Split {
        axis: Axis,
        ratio: f64,
        first: Box<Node>,
        second: Box<Node>,
    },
}
impl Node {
    pub(super) fn layout(&self, rect: Rect, output: &mut Vec<(PaneId, Rect)>) {
        match self {
            Self::Pane(id) => output.push((*id, rect)),
            Self::Split {
                axis,
                ratio,
                first,
                second,
            } => {
                let (a, b) =
                    Self::partition(rect, *axis, *ratio, first.minimum(), second.minimum());
                first.layout(a, output);
                second.layout(b, output);
            }
        }
    }
    fn partition(
        rect: Rect,
        axis: Axis,
        ratio: f64,
        min_a: (u16, u16),
        min_b: (u16, u16),
    ) -> (Rect, Rect) {
        let mut a = rect;
        let mut b = rect;
        match axis {
            Axis::LeftRight => {
                let available = rect.cols - 1;
                a.cols =
                    ((f64::from(available) * ratio) as u16).clamp(min_a.0, available - min_b.0);
                b.cols = available - a.cols;
                b.x = rect.x + a.cols + 1;
            }
            Axis::TopBottom => {
                let available = rect.rows - 1;
                a.rows =
                    ((f64::from(available) * ratio) as u16).clamp(min_a.1, available - min_b.1);
                b.rows = available - a.rows;
                b.y = rect.y + a.rows + 1;
            }
        }
        (a, b)
    }
    pub(super) fn contains(&self, pane: PaneId) -> bool {
        match self {
            Self::Pane(id) => *id == pane,
            Self::Split { first, second, .. } => first.contains(pane) || second.contains(pane),
        }
    }
    pub(super) fn resize_split(
        &mut self,
        rect: Rect,
        left: PaneId,
        right: PaneId,
        position: u16,
    ) -> bool {
        let Self::Split {
            axis,
            ratio,
            first,
            second,
        } = self
        else {
            return false;
        };
        let min_a = first.minimum();
        let min_b = second.minimum();
        let (a, b) = Self::partition(rect, *axis, *ratio, min_a, min_b);
        let in_first = first.contains(left);
        if in_first && second.contains(right) {
            let (origin, available, low, high, current) = match axis {
                Axis::LeftRight => (rect.x, rect.cols - 1, min_a.0, min_b.0, a.cols),
                Axis::TopBottom => (rect.y, rect.rows - 1, min_a.1, min_b.1, a.rows),
            };
            let size = position.saturating_sub(origin).clamp(low, available - high);
            if size == current {
                return false;
            }
            // Bias inside the cell so floating point rounding keeps the requested boundary.
            *ratio = (f64::from(size) + 0.5) / f64::from(available);
            true
        } else if in_first {
            first.resize_split(a, left, right, position)
        } else {
            second.resize_split(b, left, right, position)
        }
    }
    pub(super) fn split(&mut self, target: PaneId, new: PaneId, axis: Axis) -> bool {
        match self {
            Self::Pane(id) if *id == target => {
                *self = Self::Split {
                    axis,
                    ratio: 0.5,
                    first: Box::new(Self::Pane(target)),
                    second: Box::new(Self::Pane(new)),
                };
                true
            }
            Self::Pane(_) => false,
            Self::Split { first, second, .. } => {
                first.split(target, new, axis) || second.split(target, new, axis)
            }
        }
    }
    pub(super) fn remove_child(&mut self, target: PaneId) -> bool {
        let Self::Split { first, second, .. } = self else {
            return false;
        };
        if matches!(**first, Self::Pane(id) if id == target) {
            // Move out the sibling without allocating a replacement box.
            *self = std::mem::replace(&mut **second, Self::Pane(0));
            true
        } else if matches!(**second, Self::Pane(id) if id == target) {
            *self = std::mem::replace(&mut **first, Self::Pane(0));
            true
        } else {
            first.remove_child(target) || second.remove_child(target)
        }
    }
    pub(super) fn first(&self) -> PaneId {
        match self {
            Self::Pane(id) => *id,
            Self::Split { first, .. } => first.first(),
        }
    }
    /// The smallest columns and rows the subtree can be laid out in.
    fn minimum(&self) -> (u16, u16) {
        match self {
            Self::Pane(_) => (2, 1),
            Self::Split {
                axis,
                first,
                second,
                ..
            } => {
                let (a, b) = (first.minimum(), second.minimum());
                match axis {
                    Axis::LeftRight => (a.0 + b.0 + 1, a.1.max(b.1)),
                    Axis::TopBottom => (a.0.max(b.0), a.1 + b.1 + 1),
                }
            }
        }
    }
}

impl Workspace {
    pub(super) fn area(&self) -> Rect {
        Rect {
            x: 0,
            y: 1,
            cols: self.size.num_cols,
            rows: self.size.num_lines.saturating_sub(1),
        }
    }
    pub(super) fn layout(&self) -> Vec<(PaneId, Rect)> {
        let mut result = Vec::new();
        self.tabs[self.active].root.layout(self.area(), &mut result);
        result
    }
    pub(super) fn resize(&mut self, size: WindowSize) -> io::Result<()> {
        self.layout_dirty = true;
        let minimum = self
            .tabs
            .iter()
            .map(|tab| tab.root.minimum())
            .fold((2, 1), |a, b| (a.0.max(b.0), a.1.max(b.1)));
        self.size = WindowSize {
            num_cols: size.num_cols.max(minimum.0),
            num_lines: size.num_lines.max(minimum.1 + 1),
            ..size
        };
        let mut layouts = Vec::new();
        for tab in &self.tabs {
            tab.root.layout(self.area(), &mut layouts);
        }
        for (id, rect) in layouts {
            let pane = self.panes.get_mut(&id).unwrap();
            let size = WindowSize {
                num_cols: rect.cols,
                num_lines: rect.rows,
                ..self.size
            };
            if pane.size == size {
                continue;
            }
            pane.dirty |=
                pane.size.num_cols != size.num_cols || pane.size.num_lines != size.num_lines;
            pane.size = size;
            pane.terminal.resize(size)?;
        }
        Ok(())
    }

    pub(super) fn navigate(&mut self, direction: Direction) {
        let layout = self.layout();
        let focused = self.focused();
        let current = layout.iter().find(|(id, _)| *id == focused).unwrap().1;
        let center = |r: Rect| {
            (
                i32::from(r.x) * 2 + i32::from(r.cols),
                i32::from(r.y) * 2 + i32::from(r.rows),
            )
        };
        let (cx, cy) = center(current);
        if let Some((id, _)) = layout
            .iter()
            .filter(|(_, rect)| match direction {
                Direction::Left => rect.x + rect.cols <= current.x,
                Direction::Right => rect.x >= current.x + current.cols,
                Direction::Up => rect.y + rect.rows <= current.y,
                Direction::Down => rect.y >= current.y + current.rows,
            })
            .min_by_key(|(_, rect)| {
                let (x, y) = center(*rect);
                match direction {
                    Direction::Left | Direction::Right => (y - cy).abs() * 4 + (x - cx).abs(),
                    _ => (x - cx).abs() * 4 + (y - cy).abs(),
                }
            })
        {
            self.tabs[self.active].focused = *id;
        }
    }
}

/// How a pane's command state shows on its tab.
fn pane_activity(core: &Core, process: &crate::terminal::ProcessMetadata) -> TabActivity {
    let foreground_running = process
        .foreground_pgid
        .is_some_and(|pgid| pgid != process.child_pid);
    let latest = core.latest_command_status();
    if foreground_running
        || latest.is_none() && process.has_children == Some(true)
        || latest == Some(None)
    {
        TabActivity::Running
    } else if matches!(latest, Some(Some(status)) if status != 0) {
        TabActivity::Failed
    } else if latest.is_some() {
        TabActivity::Finished
    } else if process.has_children.is_none()
        || core.shell_prompt().is_none() && !core.shell_editing()
    {
        TabActivity::Unknown
    } else {
        TabActivity::Idle
    }
}

impl Workspace {
    pub(super) fn snapshot(&self, client: &Connection) -> Snapshot {
        let mut panes = Vec::new();
        let mut tabs = Vec::with_capacity(self.tabs.len());
        let mut layout = Vec::new();
        for (index, tab) in self.tabs.iter().enumerate() {
            layout.clear();
            tab.root.layout(self.area(), &mut layout);
            let mut activity = TabActivity::Idle;
            for &(id, rect) in &layout {
                let pane = &self.panes[&id];
                activity = activity.max(pane.activity);
                if client.agent || index == self.active {
                    let terminal = &pane.terminal;
                    panes.push(PaneView {
                        id,
                        tab: tab.id,
                        rect,
                        title: terminal.core.title().into(),
                        cwd: terminal.current_directory().map(Path::to_owned),
                        process: terminal.process_metadata().clone(),
                    });
                }
            }
            let focused = &self.panes[&tab.focused].terminal;
            let title = match focused.current_directory() {
                Some(directory) => directory
                    .file_name()
                    .unwrap_or(directory.as_os_str())
                    .to_string_lossy()
                    .into_owned(),
                None => focused.core.title().into(),
            };
            tabs.push(TabView {
                id: tab.id,
                title,
                activity,
            });
        }
        Snapshot {
            name: self.name.clone(),
            controller: self.controller == Some(client.id),
            focused: self.focused(),
            active_tab: self.tabs[self.active].id,
            tabs,
            panes,
        }
    }

    pub(super) fn update_activity(&mut self) {
        for pane in self.panes.values_mut().filter(|pane| pane.dirty) {
            let activity = pane_activity(&pane.terminal.core, pane.terminal.process_metadata());
            self.layout_dirty |= pane.activity != activity;
            pane.activity = activity;
        }
    }
}
