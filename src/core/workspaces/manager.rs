// xfwl4 -- Wayland compositor for the Xfce Desktop Environment
//
// Copyright (C) 2026 Brian Tarricone <brian@tarricone.org>
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU General Public License for more details.
//
// You should have received a copy of the GNU General Public License
// along with this program.  If not, see <https://www.gnu.org/licenses/>.

use std::{cell::Cell, collections::HashSet, rc::Rc};

use anyhow::anyhow;
use calloop::channel::{Event, Sender, channel};
use smithay::{
    desktop::space::{RenderZindex, SpaceElement},
    output::{Output, Scale as OutputScale},
    reexports::{
        calloop::LoopHandle,
        wayland_server::{Client, DisplayHandle, protocol::wl_output::WlOutput},
    },
    utils::{Logical, Point, Rectangle, Size},
};
use tr::tr;
use xfconf::ChannelExtManual;

use crate::{
    backend::Backend,
    core::{
        config::{XFWL4_CHANNEL_NAME, XFWM4_CHANNEL_NAME},
        handlers::ToplevelChangedInput,
        shell::{WindowElement, WorkspaceLocation},
        state::Xfwl4State,
        util::{CalloopXfconfSource, Direction, ScrollAccumulator, zip_all_first},
        workspaces::Workspace,
    },
    protocols::ext_workspace::{ExtWorkspaceHandler, ExtWorkspaceState, WorkspaceChangedInput, WorkspaceCreatedInput},
};

const PROP_WORKSPACE_COUNT: &str = "/general/workspace_count";
const PROP_WORKSPACE_NAMES: &str = "/general/workspace_names";
const PROP_WORKSPACE_NROWS: &str = "/general/workspace_nrows";
const PROP_WORKSPACE_IDS: &str = "/workspaces/ids";

const WIN_LAYER_BACKGROUND: u8 = RenderZindex::Background as u8;
const WIN_LAYER_BOTTOM: u8 = RenderZindex::Bottom as u8;
const WIN_LAYER_NORMAL: u8 = RenderZindex::Shell as u8;
const WIN_LAYER_TOP: u8 = RenderZindex::Top as u8;
const WIN_LAYER_SYSTEM_DIALOG: u8 = 50;
const WIN_LAYER_OVERLAY: u8 = RenderZindex::Overlay as u8;
const WIN_LAYER_SYSTEM: u8 = 255;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum WindowStackingLayer {
    Background = WIN_LAYER_BACKGROUND,
    AlwaysOnBottom = WIN_LAYER_BOTTOM,
    Normal = WIN_LAYER_NORMAL,
    AlwaysOnTop = WIN_LAYER_TOP,
    SystemDialog = WIN_LAYER_SYSTEM_DIALOG,
    Overlay = WIN_LAYER_OVERLAY,
    System = WIN_LAYER_SYSTEM,
}

impl TryFrom<u8> for WindowStackingLayer {
    type Error = anyhow::Error;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            WIN_LAYER_BACKGROUND => Ok(WindowStackingLayer::Background),
            WIN_LAYER_BOTTOM => Ok(WindowStackingLayer::AlwaysOnBottom),
            WIN_LAYER_NORMAL => Ok(WindowStackingLayer::Normal),
            WIN_LAYER_TOP => Ok(WindowStackingLayer::AlwaysOnTop),
            WIN_LAYER_SYSTEM_DIALOG => Ok(WindowStackingLayer::SystemDialog),
            WIN_LAYER_OVERLAY => Ok(WindowStackingLayer::Overlay),
            WIN_LAYER_SYSTEM => Ok(WindowStackingLayer::System),
            unknown => Err(anyhow!("Unknown stacking layer {unknown}")),
        }
    }
}

#[derive(Debug, Clone)]
pub enum WindowOutputChangeEvent {
    Added { window: WindowElement, outputs: Vec<Output> },
    Removed { window: WindowElement, outputs: Vec<Output> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WorkspaceMove {
    Index(u32),
    Next { wrap: bool },
    Previous { wrap: bool },
    Direction { direction: Direction, wrap: bool },
}

pub struct WorkspaceManager<BackendData: Backend + 'static> {
    xfwm4_channel: xfconf::Channel,
    xfwl4_channel: xfconf::Channel,

    workspaces: Vec<Workspace>,
    active_space: u32,
    previous_active_space: u32,
    geometry: Size<u32, Logical>,

    scroll_accum: ScrollAccumulator,

    ext_workspace_state: ExtWorkspaceState<Xfwl4State<BackendData>>,

    showing_desktop: bool,
    output_change_sender: Sender<WindowOutputChangeEvent>,

    render_dirty: Rc<Cell<bool>>,
}

impl<BackendData: Backend + 'static> WorkspaceManager<BackendData> {
    pub fn new(dh: &DisplayHandle, loop_handle: &LoopHandle<'static, Xfwl4State<BackendData>>, render_dirty: Rc<Cell<bool>>) -> Self {
        let (output_change_sender, output_change_notifier) = channel::<WindowOutputChangeEvent>();
        let mut manager = Self {
            xfwm4_channel: xfconf::Channel::new(XFWM4_CHANNEL_NAME),
            xfwl4_channel: xfconf::Channel::new(XFWL4_CHANNEL_NAME),
            workspaces: Default::default(),
            active_space: 0,
            previous_active_space: 0,
            geometry: (1, 1).into(),
            scroll_accum: ScrollAccumulator::default(),
            ext_workspace_state: ExtWorkspaceState::new(dh),
            showing_desktop: false,
            output_change_sender,
            render_dirty,
        };

        loop_handle
            .insert_source(output_change_notifier, |event, _, state| {
                let (window, added, removed) = match event {
                    Event::Msg(WindowOutputChangeEvent::Added { window, outputs }) => (Some(window), outputs, Vec::new()),
                    Event::Msg(WindowOutputChangeEvent::Removed { window, outputs }) if !window.minimized() => {
                        (Some(window), Vec::new(), outputs)
                    }
                    Event::Msg(WindowOutputChangeEvent::Removed { .. }) | Event::Closed => (None, Vec::new(), Vec::new()),
                };

                if let Some(window) = window
                    && (!added.is_empty() || !removed.is_empty())
                {
                    state.core.toplevel_changed(
                        &window,
                        ToplevelChangedInput {
                            outputs_added: added,
                            outputs_removed: removed,
                            ..Default::default()
                        },
                    );
                }
            })
            .unwrap();

        let source = CalloopXfconfSource::new(
            manager.xfwm4_channel.clone(),
            [PROP_WORKSPACE_COUNT, PROP_WORKSPACE_NAMES, PROP_WORKSPACE_NROWS],
        );
        loop_handle
            .insert_source(source, |(property_name, value), _, state| match property_name.as_str() {
                PROP_WORKSPACE_COUNT => {
                    if let Some(new_count) = value.and_then(|value| value.get::<i32>().ok())
                        && new_count > 0
                        && let Some(new_ws_num) = state.core.workspace_manager.on_workspace_count_changed(new_count as u32)
                    {
                        // Adding or removing workspaces migrates windows between them, so their
                        // stacking and workspace state needs a sync.
                        let windows = state
                            .core
                            .workspace_manager
                            .workspaces()
                            .iter()
                            .flat_map(|workspace| workspace.visible_windows().chain(workspace.minimized_windows()).cloned())
                            .collect::<Vec<_>>();
                        for window in windows {
                            state.core.update_window_stacking_serial(&window);
                            state.core.queue_window_session_sync(&window);
                        }

                        #[cfg(feature = "xwayland")]
                        {
                            state.core.xwayland_state.update_workspace_count(new_ws_num);
                            state
                                .core
                                .xwayland_state
                                .update_workspace_layout(state.core.workspace_manager.geometry);
                            state.x11_update_workarea();
                        }
                        state.set_active_workspace(new_ws_num);
                    }
                }

                PROP_WORKSPACE_NAMES => {
                    if let Some(value) = value {
                        if let Some(new_names) = value.get::<xfconf::Array<String>>().ok().map(|v| v.into_inner()) {
                            state.core.workspace_manager.on_workspace_names_changed(new_names.clone());
                            #[cfg(feature = "xwayland")]
                            state.core.xwayland_state.update_workspace_names(new_names);
                        }
                    } else {
                        let default_names = (0..state.core.workspace_manager.workspaces.len())
                            .map(|index| tr!("Workspace {}", index + 1))
                            .collect();
                        state.core.workspace_manager.set_xfconf_workspace_names(default_names);
                    }
                }

                PROP_WORKSPACE_NROWS => {
                    if let Some(new_num_rows) = value.and_then(|value| value.get::<i32>().ok())
                        && new_num_rows > 0
                    {
                        state.core.workspace_manager.on_workspace_num_rows_changed(new_num_rows as u32);
                        #[cfg(feature = "xwayland")]
                        state
                            .core
                            .xwayland_state
                            .update_workspace_layout(state.core.workspace_manager.geometry);
                    }
                }
                _ => (),
            })
            .unwrap();

        manager.init_workspaces();
        manager.active_workspace_mut().set_active(true);

        manager
    }

    fn init_workspaces(&mut self) {
        let count = self
            .xfwm4_channel
            .get_property::<i32>(PROP_WORKSPACE_COUNT)
            .filter(|count| *count > 0)
            .unwrap_or(1) as u32;
        let names = self.get_workspace_names_uncached();
        let mut ids = self.get_workspace_ids_uncached();
        let nrows = self
            .xfwm4_channel
            .get_property::<i32>(PROP_WORKSPACE_NROWS)
            .filter(|nrows| *nrows > 0)
            .unwrap_or(1) as u32;

        self.update_geometry(nrows, count);

        if ids.len() < count as usize {
            ids.extend(std::iter::repeat_with(rand::random::<u64>).take(count as usize - ids.len()));
            self.set_xfconf_workspace_ids(&ids);
        } else if ids.len() > count as usize {
            ids.truncate(count as usize);
            self.set_xfconf_workspace_ids(&ids);
        }

        self.workspaces = zip_all_first((0..count).zip(ids), names)
            .map(|((i, id), name)| {
                let name = name.unwrap_or_else(|| tr!("Workspace {}", i + 1));
                let position = position_for_workspace_index(i, self.geometry, count);
                Workspace::new(id, name, position, Rc::clone(&self.render_dirty))
            })
            .collect::<Vec<_>>();

        for (i, workspace) in self.workspaces.iter().enumerate() {
            self.ext_workspace_state.workspace_created(WorkspaceCreatedInput {
                id: &workspace.id().to_string(),
                name: workspace.name(),
                coordinates: workspace.position(),
                is_active: self.active_space as usize == i,
            });
        }
    }

    pub fn map_output<P: Into<Point<i32, Logical>>>(&mut self, output: &Output, position: P) {
        let position = position.into();
        for workspace in self.workspaces.iter_mut() {
            workspace.map_output(output, position);
        }

        self.ext_workspace_state.output_enter(output);
    }

    pub fn unmap_output(&mut self, output: &Output) {
        for workspace in self.workspaces.iter_mut() {
            workspace.unmap_output(output);
        }

        self.ext_workspace_state.output_leave(output);
    }

    pub fn output_bound(&self, output: &Output, wl_output: &WlOutput) {
        self.ext_workspace_state.output_bound(output, wl_output);
    }

    pub fn outputs(&self) -> impl Iterator<Item = &Output> {
        self.active_workspace().outputs()
    }

    pub fn geometry(&self) -> Size<u32, Logical> {
        self.geometry
    }

    pub fn output_geometry(&self, output: &Output) -> Option<Rectangle<i32, Logical>> {
        self.active_workspace().output_geometry(output)
    }

    pub fn output_under<P: Into<Point<f64, Logical>>>(&self, point: P) -> impl Iterator<Item = &Output> {
        self.active_workspace().output_under(point)
    }

    pub fn workspace_names(&self) -> Vec<String> {
        self.workspaces.iter().map(|workspace| workspace.name().to_owned()).collect()
    }

    pub fn workspaces(&self) -> &[Workspace] {
        &self.workspaces
    }

    pub fn workspaces_mut(&mut self) -> &mut [Workspace] {
        &mut self.workspaces
    }

    pub fn workspace_index_for_id(&self, workspace_id: u64) -> Option<u32> {
        self.workspaces
            .iter()
            .enumerate()
            .find_map(|(i, workspace)| (workspace.id() == workspace_id).then_some(i as u32))
    }

    pub(super) fn set_active_workspace(&mut self, num: u32) -> Option<(Option<&Workspace>, &Workspace)> {
        if (num as usize) < self.workspaces.len() && self.active_space != num {
            tracing::debug!("Switching active workspace from {} to {num}", self.active_space);

            let prev_ws_num = if let Some(old_active_space) = self.workspaces.get_mut(self.active_space as usize) {
                old_active_space.set_active(false);
                self.ext_workspace_state.workspace_changed(
                    &old_active_space.id().to_string(),
                    WorkspaceChangedInput {
                        name: None,
                        coordinates: None,
                        is_active: Some(false),
                    },
                );
                Some(self.active_space)
            } else {
                None
            };

            self.previous_active_space = self.active_space;
            self.active_space = num;

            let new_ws_num = if let Some(new_active_space) = self.workspaces.get_mut(self.active_space as usize) {
                new_active_space.set_active(true);
                self.ext_workspace_state.workspace_changed(
                    &new_active_space.id().to_string(),
                    WorkspaceChangedInput {
                        name: None,
                        coordinates: None,
                        is_active: Some(true),
                    },
                );
                Some(self.active_space)
            } else {
                None
            };

            match (prev_ws_num, new_ws_num) {
                (Some(prev_ws_num), Some(new_ws_num)) => {
                    if prev_ws_num < new_ws_num {
                        let (left, right) = self.workspaces.split_at(new_ws_num as usize);
                        Some((left.get(prev_ws_num as usize), right.first().unwrap()))
                    } else {
                        let (left, right) = self.workspaces.split_at(prev_ws_num as usize);
                        Some((right.first(), left.get(new_ws_num as usize).unwrap()))
                    }
                }
                (Some(_), None) => None,
                (None, Some(new_ws_num)) => Some((None, self.workspaces.get(new_ws_num as usize).unwrap())),
                (None, None) => None,
            }
        } else {
            None
        }
    }

    pub fn scrolled_for_switch(&mut self, amount: f64) -> i32 {
        self.scroll_accum.accumulate(amount)
    }

    pub fn reset_scroll_amount(&mut self) {
        self.scroll_accum.reset();
    }

    /// Returns the grid position of the workspace in the specified
    /// direction, or None if there is no neighbor (either because we're
    /// at the grid edge with wrap=false, or because wrapping would
    /// return to the same workspace).
    fn position_for_direction(&self, from_workspace: &Workspace, direction: Direction, wrap: bool) -> Option<Point<u32, Logical>> {
        let cur_pos = from_workspace.position();
        let cols = self.geometry.w;
        let rows = self.geometry.h;
        let n = self.workspaces.len() as u32;

        if n <= 1 {
            None
        } else {
            let new_pos: Option<Point<u32, Logical>> = match direction {
                Direction::Left => {
                    if cur_pos.x > 0 {
                        let col = cur_pos.x - 1;
                        Some((col, cur_pos.y).into())
                    } else if wrap {
                        let col = cols - 1;
                        if workspace_index_for_position(col, cur_pos.y, self.geometry, n).is_some() {
                            Some((col, cur_pos.y).into())
                        } else {
                            let last_col = (n - 1) % cols;
                            Some((last_col, cur_pos.y).into())
                        }
                    } else {
                        None
                    }
                }
                Direction::Right => {
                    let col = cur_pos.x + 1;
                    if workspace_index_for_position(col, cur_pos.y, self.geometry, n).is_some() {
                        Some((col, cur_pos.y).into())
                    } else if wrap {
                        Some((0, cur_pos.y).into())
                    } else {
                        None
                    }
                }
                Direction::Up => {
                    if cur_pos.y > 0 {
                        let mut row = cur_pos.y - 1;
                        loop {
                            if workspace_index_for_position(cur_pos.x, row, self.geometry, n).is_some() {
                                break Some((cur_pos.x, row).into());
                            } else if row > 0 {
                                row -= 1;
                            } else {
                                break None;
                            }
                        }
                    } else if wrap {
                        let mut row = rows - 1;
                        loop {
                            if workspace_index_for_position(cur_pos.x, row, self.geometry, n).is_some() {
                                break Some((cur_pos.x, row).into());
                            } else if row > 0 {
                                row -= 1;
                            } else {
                                break None;
                            }
                        }
                    } else {
                        None
                    }
                }
                Direction::Down => {
                    let mut row = cur_pos.y + 1;
                    if workspace_index_for_position(cur_pos.x, row, self.geometry, n).is_some() {
                        Some((cur_pos.x, row).into())
                    } else if wrap {
                        row = 0;
                        loop {
                            if workspace_index_for_position(cur_pos.x, row, self.geometry, n).is_some() {
                                break Some((cur_pos.x, row).into());
                            } else {
                                row += 1;
                                if row >= rows {
                                    break None;
                                }
                            }
                        }
                    } else {
                        None
                    }
                }
            };

            new_pos.filter(|new_pos| cur_pos != *new_pos)
        }
    }

    pub fn workspace_index_for_direction(&self, direction: Direction, wrap: bool) -> Option<u32> {
        self.position_for_direction(self.active_workspace(), direction, wrap)
            .and_then(|position| workspace_index_for_position(position.x, position.y, self.geometry, self.workspaces.len() as u32))
    }

    pub fn sequential_workspace_index(&self, steps: i32, wrap: bool) -> Option<u32> {
        let n = self.workspaces.len() as i32;
        let new_index = self.active_space as i32 + steps;
        if wrap {
            Some(new_index.rem_euclid(n) as u32)
        } else if new_index >= 0 && new_index < n {
            Some(new_index as u32)
        } else {
            None
        }
    }

    pub fn next_workspace_index(&self, wrap: bool) -> Option<u32> {
        self.sequential_workspace_index(1, wrap)
    }

    pub fn prev_workspace_index(&self, wrap: bool) -> Option<u32> {
        self.sequential_workspace_index(-1, wrap)
    }

    pub fn active_workspace_index(&self) -> u32 {
        self.active_space
    }

    pub fn previous_active_workspace_index(&self) -> u32 {
        self.previous_active_space
    }

    pub fn active_workspace(&self) -> &Workspace {
        self.workspaces
            .get(self.active_space as usize)
            .expect("active_space should not be out of range")
    }

    pub fn active_workspace_mut(&mut self) -> &mut Workspace {
        self.workspaces
            .get_mut(self.active_space as usize)
            .expect("active_space should not be out of range")
    }

    fn update_geometry(&mut self, nrows: u32, nworkspaces: u32) {
        self.geometry = (nworkspaces.div_ceil(nrows), nrows).into();
    }

    pub(super) fn add_workspace(&mut self, name: Option<String>) {
        let count = self.workspaces.len();
        self.insert_workspace(count as u32, name);
    }

    pub(super) fn insert_workspace(&mut self, index: u32, name: Option<String>) {
        let count = self.workspaces.len() as u32;
        let new_name = name.unwrap_or_else(|| tr!("Workspace {}", index + 1));

        if index == count {
            // Let the xfconf callbacks handle everything.
            let new_names = self
                .workspaces
                .iter()
                .map(|workspace| workspace.name().to_owned())
                .chain(std::iter::once(new_name))
                .collect::<Vec<_>>();
            self.set_xfconf_workspace_names(new_names);
            self.set_xfconf_workspace_count(count + 1);
        } else {
            // If we're inserting at or below the current workspace, increment active_space so we
            // don't switch workspaces because of this.  Also update previous_active space if it's
            // in the same situation, so toggling will send the user to the right place.
            if index <= self.active_space {
                // This is one of the *only* times it's ok to set this directly and not go through
                // the setter.
                self.active_space += 1;
            }
            if index <= self.previous_active_space {
                // Ditto.
                self.previous_active_space += 1;
            }
            self.update_geometry(self.geometry.h, count + 1);

            // Insert the new workspace ourselves, because the xfconf handler will just append to
            // the end.
            let new_position = position_for_workspace_index(index, self.geometry, count + 1);
            let mut new_workspace = Workspace::new(rand::random(), &new_name, new_position, Rc::clone(&self.render_dirty));
            for output in self.outputs() {
                if let Some(output_geom) = self.output_geometry(output) {
                    new_workspace.map_output(output, output_geom.loc);
                }
            }

            self.workspaces.insert(index as usize, new_workspace);
            self.set_xfconf_workspace_ids(&self.workspaces.iter().map(|workspace| workspace.id()).collect::<Vec<u64>>());
            self.set_xfconf_workspace_count(count + 1);

            // Add a new workspace name so the other workspaces don't change names.
            let mut names = self
                .workspaces
                .iter()
                .map(|workspace| workspace.name().to_owned())
                .collect::<Vec<_>>();
            names.insert(index as usize, new_name);
            self.set_xfconf_workspace_names(names);

            let workspace = self.workspaces.get(index as usize).unwrap();
            self.ext_workspace_state.workspace_created(WorkspaceCreatedInput {
                id: &workspace.id().to_string(),
                name: workspace.name(),
                coordinates: workspace.position(),
                is_active: false,
            });

            // Now update all the other workspace coordinates.
            for (i, workspace) in self.workspaces.iter_mut().enumerate().map(|(i, workspace)| (i as u32, workspace)) {
                update_workspace_position(workspace, i, count + 1, self.geometry, &mut self.ext_workspace_state);
            }

            // Map any pinned windows into the new workspace.
            let (visible_pinned_windows, minimized_pinned_windows) = {
                let active_workspace = self.workspaces.get(self.active_space as usize).unwrap();
                let visible = active_workspace
                    .visible_windows()
                    .filter(|window| window.pinned())
                    .map(|window| (window.clone(), active_workspace.window_location(window).unwrap_or_default()))
                    .collect::<Vec<_>>();
                let minimized = active_workspace
                    .minimized_windows()
                    .filter(|window| window.pinned())
                    .map(|window| {
                        (
                            window.clone(),
                            active_workspace.minimized_window_location(window).unwrap_or_default(),
                            active_workspace.minimized_window_bbox(window).unwrap_or_default(),
                        )
                    })
                    .collect::<Vec<_>>();
                (visible, minimized)
            };

            let workspace = self.workspaces.get_mut(index as usize).unwrap();
            for (window, location) in visible_pinned_windows {
                // TODO: need to make sure parents are mapped before children
                let parent = window.parent();
                workspace.map_window(window, location, false, parent.as_ref());
            }
            for (window, location, bbox) in minimized_pinned_windows {
                workspace.add_minimized_window(window, location, bbox);
            }
        }
    }

    pub(super) fn remove_workspace(&mut self, index: u32) -> Option<u32> {
        let count = self.workspaces.len() as u32;

        if count == 1 {
            // Never remove the last workspace.
            None
        } else if index == count - 1 {
            // Let the xfconf callbacks handle everything.
            self.set_xfconf_workspace_count(count - 1);
            None
        } else if index < count {
            let removed_workspace = self.workspaces.remove(index as usize);

            let target_workspace_index = index.saturating_sub(1);
            let target_workspace = self.workspaces.get_mut(target_workspace_index as usize).unwrap();

            // Move non-pinned windows to the target workspace.
            for window in removed_workspace.visible_windows().cloned() {
                if !window.pinned() {
                    // TODO: need to make sure parents are mapped before children
                    let location = removed_workspace.window_location(&window).unwrap_or_default();
                    let parent = window.parent();
                    target_workspace.map_window(window, location, false, parent.as_ref());
                }
            }
            for window in removed_workspace.minimized_windows().cloned() {
                if !window.pinned() {
                    let location = removed_workspace.minimized_window_location(&window).unwrap_or_default();
                    let bbox = removed_workspace.minimized_window_bbox(&window).unwrap_or_default();
                    target_workspace.add_minimized_window(window, location, bbox);
                }
            }

            self.set_xfconf_workspace_ids(&self.workspaces.iter().map(|workspace| workspace.id()).collect::<Vec<u64>>());
            self.set_xfconf_workspace_count(count - 1);
            // Update the workspace names list so other existing workspaces don't change names.
            let names = self
                .workspaces
                .iter()
                .map(|workspace| workspace.name().to_owned())
                .collect::<Vec<_>>();
            self.set_xfconf_workspace_names(names);

            self.ext_workspace_state.workspace_destroyed(&removed_workspace.id().to_string());

            // Now update all the workspace coordinates.
            for (i, workspace) in self.workspaces.iter_mut().enumerate().map(|(i, workspace)| (i as u32, workspace)) {
                update_workspace_position(workspace, i, count - 1, self.geometry, &mut self.ext_workspace_state);
            }

            let switch_to_workspace = if self.active_space == index {
                // We removed the active workspace, so switch to the workspace where we moved all
                // the windows to.
                // FIXME: We aren't able to reset active/focus on the new workspace from here.
                Some(target_workspace_index)
            } else if self.active_space > index {
                //  We removed a workspace "before" the active one, so to keep ourselves on the
                //  active workspace, we have to decrement the active_space.  This is one of the
                //  *only* times it's ok to set this directly and not go through the setter.
                self.active_space -= 1;
                None
            } else {
                None
            };

            if self.previous_active_space == index {
                // The previously active workspace is gone, so reset it to the current workspace
                // since there's nothing to toggle back to.
                self.previous_active_space = self.active_space;
            } else if self.previous_active_space > index {
                // We removed a workspace "before" the previous one, so to keep the previous
                // workspace pointing to the same workspace, decrement it.  This is one of the
                // *only* times it's ok to set this directly and not go through the setter.
                self.previous_active_space -= 1;
            }

            switch_to_workspace
        } else {
            None
        }
    }

    pub fn refresh_spaces(&mut self) {
        profiling::scope!("refresh_spaces");
        for workspace in &mut self.workspaces {
            workspace.refresh();
        }
    }

    pub fn find_window<P>(&self, predicate: P) -> Option<WindowElement>
    where
        P: Fn(&WindowElement) -> bool + Clone,
    {
        self.workspaces
            .iter()
            .find_map(|workspace| workspace.find_window(predicate.clone()))
    }

    pub fn find_window_and_workspace<P>(&mut self, predicate: P) -> Option<(WindowElement, u32, &Workspace)>
    where
        P: Fn(&WindowElement) -> bool + Clone,
    {
        self.workspaces.iter().enumerate().find_map(|(index, workspace)| {
            workspace
                .find_window(predicate.clone())
                .map(|window| (window, index as u32, workspace))
        })
    }

    pub fn find_window_and_workspace_mut<P>(&mut self, predicate: P) -> Option<(WindowElement, u32, &mut Workspace)>
    where
        P: Fn(&WindowElement) -> bool + Clone,
    {
        self.workspaces.iter_mut().enumerate().find_map(|(index, workspace)| {
            workspace
                .find_window(predicate.clone())
                .map(|window| (window, index as u32, workspace))
        })
    }

    pub fn preferred_output_for_window(&self, window: &WindowElement) -> Option<Output> {
        self.workspace_for_window(window)
            .and_then(|workspace| workspace.preferred_output_for_window(window))
    }

    pub fn outputs_for_window(&self, window: &WindowElement) -> Vec<Output> {
        self.workspaces
            .iter()
            .find_map(|workspace| {
                let outputs = workspace.outputs_for_window(window);
                (!outputs.is_empty()).then_some(outputs)
            })
            .unwrap_or_else(Vec::new)
    }

    pub fn surface_outputs_for_window(&self, window: &WindowElement) -> Vec<Output> {
        self.workspaces
            .iter()
            .find_map(|workspace| {
                let geometry = window.surface_geometry();
                let location = workspace
                    .window_location(window)
                    .or_else(|| workspace.minimized_window_geometry(window).map(|geom| geom.loc));
                let outputs = if geometry.size.w > 0
                    && geometry.size.h > 0
                    && let Some(location) = location
                {
                    let rect = Rectangle::new(location + geometry.loc, geometry.size);
                    workspace
                        .outputs()
                        .filter(|output| workspace.output_geometry(output).is_some_and(|geom| geom.overlaps(rect)))
                        .cloned()
                        .collect::<Vec<_>>()
                } else {
                    workspace.outputs_for_window(window)
                };
                (!outputs.is_empty()).then_some(outputs)
            })
            .unwrap_or_else(Vec::new)
    }

    pub fn workspace_for_window_with_index(&self, window: &WindowElement) -> Option<(u32, &Workspace)> {
        if self
            .active_workspace()
            .window_location(window)
            .or_else(|| self.active_workspace().minimized_window_location(window))
            .is_some()
        {
            Some((self.active_space, self.active_workspace()))
        } else {
            self.workspaces().iter().enumerate().find_map(|(i, workspace)| {
                workspace
                    .window_location(window)
                    .or_else(|| workspace.minimized_window_location(window))
                    .map(|_| (i as u32, workspace))
            })
        }
    }

    pub fn workspace_for_window(&self, window: &WindowElement) -> Option<&Workspace> {
        if self
            .active_workspace()
            .window_location(window)
            .or_else(|| self.active_workspace().minimized_window_location(window))
            .is_some()
        {
            Some(self.active_workspace())
        } else {
            self.workspaces().iter().find(|workspace| {
                workspace
                    .window_location(window)
                    .or_else(|| workspace.minimized_window_location(window))
                    .is_some()
            })
        }
    }

    pub fn workspace_for_window_mut(&mut self, window: &WindowElement) -> Option<&mut Workspace> {
        if self
            .active_workspace()
            .window_location(window)
            .or_else(|| self.active_workspace().minimized_window_location(window))
            .is_some()
        {
            Some(self.active_workspace_mut())
        } else {
            self.workspaces_mut().iter_mut().find(|workspace| {
                workspace
                    .window_location(window)
                    .or_else(|| workspace.minimized_window_location(window))
                    .is_some()
            })
        }
    }

    pub fn workspace_for_window_with_index_mut(&mut self, window: &WindowElement) -> Option<(u32, &mut Workspace)> {
        if self
            .active_workspace()
            .window_location(window)
            .or_else(|| self.active_workspace().minimized_window_location(window))
            .is_some()
        {
            Some((self.active_space, self.active_workspace_mut()))
        } else {
            self.workspaces_mut().iter_mut().enumerate().find_map(|(i, workspace)| {
                workspace
                    .window_location(window)
                    .or_else(|| workspace.minimized_window_location(window))
                    .map(|_| (i as u32, workspace))
            })
        }
    }

    pub(super) fn move_window_by_index(&mut self, window: &WindowElement, old_index: u32, new_index: u32) -> bool {
        let count = self.workspaces.len() as u32;
        if old_index < count && new_index < count && old_index != new_index {
            let mut props = window.props();

            match props.workspace_loc {
                WorkspaceLocation::Single(_) => {
                    let workspace = self.workspaces.get_mut(old_index as usize).unwrap();
                    let location = workspace.window_location(window).unwrap_or_default();
                    let parent = window.parent();
                    let fullscreen_outputs = workspace.fullscreen_outputs_for_window(window);
                    workspace.unmap_window(window);

                    let workspace = self.workspaces.get_mut(new_index as usize).unwrap();
                    // TODO: need to make sure parents are mapped before children
                    workspace.map_window(window.clone(), location, true, parent.as_ref());

                    props.workspace_loc = WorkspaceLocation::Single(new_index);
                    drop(props);

                    if window.fullscreened() {
                        for output in fullscreen_outputs {
                            workspace.set_window_fullscreen(window, &output);
                        }
                    }
                    true
                }

                WorkspaceLocation::All => false,
            }
        } else {
            false
        }
    }

    pub(super) fn destination_index_for_window_move(&self, window: &WindowElement, target: WorkspaceMove) -> Option<u32> {
        match target {
            WorkspaceMove::Index(index) => ((index as usize) < self.workspaces.len()).then_some(index),
            WorkspaceMove::Next { wrap } => self.workspace_for_window_with_index(window).and_then(|(old_index, _)| {
                let count = self.workspaces.len() as u32;
                if old_index + 1 < count {
                    Some(old_index + 1)
                } else if wrap {
                    Some(0)
                } else {
                    None
                }
            }),
            WorkspaceMove::Previous { wrap } => self.workspace_for_window_with_index(window).and_then(|(old_index, _)| {
                if old_index > 0 {
                    Some(old_index - 1)
                } else if wrap {
                    Some(self.workspaces.len() as u32 - 1)
                } else {
                    None
                }
            }),
            WorkspaceMove::Direction { direction, wrap } => self.workspace_for_window_with_index(window).and_then(|(_, workspace)| {
                self.position_for_direction(workspace, direction, wrap)
                    .and_then(|new_pos| workspace_index_for_position(new_pos.x, new_pos.y, self.geometry, self.workspaces.len() as u32))
            }),
        }
    }

    pub(super) fn new_window<P: Into<Point<i32, Logical>>>(
        &mut self,
        window: WindowElement,
        location: P,
        activate: bool,
        workspace_number: Option<u32>,
        parent: Option<&WindowElement>,
    ) {
        window.0.user_data().insert_if_missing(|| self.output_change_sender.clone());

        let (ws_num, workspace) = if let Some((ws_num, workspace)) =
            workspace_number.and_then(|num| self.workspaces.get_mut(num as usize).map(|workspace| (num, workspace)))
        {
            (ws_num, workspace)
        } else {
            (self.active_space, self.workspaces.get_mut(self.active_space as usize).unwrap())
        };

        if let Some(parent) = parent {
            window.props().workspace_loc = parent.props().workspace_loc;
        } else {
            window.props().workspace_loc = WorkspaceLocation::Single(ws_num);
        }
        workspace.map_window(window.clone(), location, activate, parent);
    }

    pub(super) fn remove_window(&mut self, window: &WindowElement) {
        for workspace in self.workspaces_mut() {
            workspace.unmap_window(window);
            workspace.remove_minimized_window(window);
        }
    }

    pub(super) fn relocate_window<P: Into<Point<i32, Logical>>>(&mut self, window: &WindowElement, location: P) -> bool {
        let location = location.into();
        self.workspaces_mut().iter_mut().fold(false, |relocated, workspace| {
            workspace.relocate_window(window, location) | relocated
        })
    }

    // Reflects an override-redirect window's client-driven X stacking: `above` is the sibling it
    // now sits directly on top of, or `None` if it dropped to the bottom.  Guarded to override-
    // redirect windows because it deliberately skips the stacking-layer / _NET_CLIENT_LIST_STACKING
    // / foreign-toplevel syncing that managed-window restacking goes through.
    #[cfg(feature = "xwayland")]
    pub fn x11_restack_override_redirect(&mut self, window: &WindowElement, above: Option<&WindowElement>) {
        if window.is_override_redirect()
            && let Some(workspace) = self.workspace_for_window_mut(window)
        {
            match above {
                Some(reference) if workspace.window_location(reference).is_some() => workspace.raise_window_above(window, reference, false),
                None => workspace.lower_window(window),
                Some(_) => {}
            }
        }
    }

    pub fn translate_minimized_window(&mut self, window: &WindowElement, delta: Point<i32, Logical>) {
        for workspace in self.workspaces_mut() {
            workspace.translate_minimized_window(window, delta);
        }
    }

    pub fn minimized_window_geometry(&self, window: &WindowElement) -> Option<Rectangle<i32, Logical>> {
        self.workspaces
            .iter()
            .find_map(|workspace| workspace.minimized_window_geometry(window))
    }

    pub fn minimized_window_bbox(&self, window: &WindowElement) -> Option<Rectangle<i32, Logical>> {
        self.workspaces.iter().find_map(|workspace| workspace.minimized_window_bbox(window))
    }

    /// The scale of the output containing `pos` (global logical), used to hit-test decorations
    /// against the layout that output actually rendered (decorations are native px per output).
    /// Falls back to the first output, then to scale 1.
    pub(in crate::core) fn output_scale_at(&self, pos: Point<f64, Logical>) -> OutputScale {
        let pos = pos.to_i32_round();
        self.outputs()
            .find(|output| self.output_geometry(output).is_some_and(|geom| geom.contains(pos)))
            .or_else(|| self.outputs().next())
            .map(|output| output.current_scale())
            .unwrap_or(OutputScale::Integer(1))
    }

    pub(super) fn set_window_stacking_layer(&mut self, window: &WindowElement, layer: WindowStackingLayer) {
        if window.z_index() != layer as u8 {
            window.0.override_z_index(layer as u8);

            if !window.pinned()
                && let Some(workspace) = self.workspace_for_window_mut(window)
            {
                workspace.raise_window(window, false);
            } else {
                for workspace in self.workspaces.iter_mut() {
                    workspace.raise_window(window, false);
                }
            }
        }
    }

    pub(super) fn set_window_minimized(&mut self, window: &WindowElement) -> bool {
        self.workspaces.iter_mut().fold(false, |did_minimize, workspace| {
            workspace.set_window_minimized(window) | did_minimize
        })
    }

    pub(super) fn set_window_unminimized(&mut self, window: &WindowElement, activate: bool) -> bool {
        self.workspaces.iter_mut().fold(false, |did_unminimize, workspace| {
            workspace.set_window_unminimized(window, activate) | did_unminimize
        })
    }

    pub(super) fn set_window_fullscreen(&mut self, window: &WindowElement, output: &Output) -> Vec<WindowElement> {
        if !window.pinned() {
            if let Some(workspace) = self.workspace_for_window_mut(window) {
                workspace.set_window_fullscreen(window, output).into_iter().collect()
            } else {
                vec![]
            }
        } else {
            self.workspaces
                .iter_mut()
                .flat_map(|workspace| workspace.set_window_fullscreen(window, output))
                .collect::<HashSet<_>>()
                .into_iter()
                .collect()
        }
    }

    pub(super) fn set_window_unfullscreen(&mut self, window: &WindowElement) -> Vec<Output> {
        if !window.pinned() {
            if let Some(workspace) = self.workspace_for_window_mut(window) {
                workspace.set_window_unfullscreen(window).into_iter().collect()
            } else {
                vec![]
            }
        } else {
            self.workspaces
                .iter_mut()
                .flat_map(|workspace| workspace.set_window_unfullscreen(window))
                .collect::<HashSet<_>>()
                .into_iter()
                .collect()
        }
    }

    pub fn fullscreen_outputs_for_window(&self, window: &WindowElement) -> Vec<Output> {
        self.workspaces
            .iter()
            .flat_map(|workspace| workspace.fullscreen_outputs_for_window(window))
            .collect::<HashSet<_>>()
            .into_iter()
            .collect()
    }

    pub(super) fn set_window_workspace_num(&mut self, window: &WindowElement, workspace_loc: WorkspaceLocation) {
        let is_minimized = window.minimized();

        let workspace_loc = match workspace_loc {
            WorkspaceLocation::All => {
                if let Some((ws_num, workspace)) = self.workspace_for_window_with_index(window)
                    && let Some(location) = if !is_minimized {
                        workspace.window_location(window)
                    } else {
                        workspace.minimized_window_location(window)
                    }
                {
                    let fullscreen_outputs = workspace.fullscreen_outputs_for_window(window);

                    for (i, workspace) in self.workspaces_mut().iter_mut().enumerate() {
                        if ws_num as usize != i {
                            if !is_minimized {
                                // TODO: need to make sure parent is mapped before children
                                let parent = window.parent();
                                workspace.map_window(window.clone(), location, true, parent.as_ref());
                            } else {
                                let bbox = workspace.minimized_window_bbox(window).unwrap_or_default();
                                workspace.add_minimized_window(window.clone(), location, bbox);
                            }

                            for output in &fullscreen_outputs {
                                workspace.set_window_fullscreen(window, output);
                            }
                        }
                    }

                    Some(WorkspaceLocation::All)
                } else {
                    None
                }
            }

            WorkspaceLocation::Single(ws_num) => {
                let ws_num = if (ws_num as usize) < self.workspaces.len() {
                    ws_num
                } else {
                    self.active_workspace_index()
                };

                for (i, workspace) in self.workspaces_mut().iter_mut().enumerate() {
                    if ws_num as usize != i {
                        if !is_minimized {
                            workspace.unmap_window(window);
                        } else {
                            workspace.remove_minimized_window(window);
                        }
                    }
                }

                Some(WorkspaceLocation::Single(ws_num))
            }
        };

        if let Some(workspace_loc) = workspace_loc {
            window.props().workspace_loc = workspace_loc;
        }
    }

    pub fn window_geometry(&self, window: &WindowElement) -> Option<Rectangle<i32, Logical>> {
        self.workspaces.iter().find_map(|workspace| workspace.window_geometry(window))
    }

    pub(in crate::core) fn window_location(&self, window: &WindowElement) -> Option<Point<i32, Logical>> {
        self.workspaces.iter().find_map(|workspace| workspace.window_location(window))
    }

    pub(in crate::core) fn showing_desktop(&self) -> bool {
        self.showing_desktop
    }

    pub(super) fn set_showing_desktop(&mut self, showing_desktop: bool) {
        self.showing_desktop = showing_desktop;
    }

    fn get_workspace_names_uncached(&self) -> Vec<String> {
        self.xfwm4_channel
            .get_property::<Vec<String>>(PROP_WORKSPACE_NAMES)
            .unwrap_or_else(Vec::new)
    }

    fn get_workspace_ids_uncached(&self) -> Vec<u64> {
        self.xfwl4_channel
            .get_property::<Vec<u64>>(PROP_WORKSPACE_IDS)
            .unwrap_or_else(Vec::new)
    }

    pub(in crate::core) fn ext_workspace_state(&self) -> &ExtWorkspaceState<Xfwl4State<BackendData>> {
        &self.ext_workspace_state
    }

    fn set_xfconf_workspace_count(&self, num: u32) {
        self.xfwm4_channel.set_property(PROP_WORKSPACE_COUNT, num as i32);
    }

    fn set_xfconf_workspace_names(&self, names: Vec<String>) {
        self.xfwm4_channel.set_property(PROP_WORKSPACE_NAMES, names);
    }

    fn set_xfconf_workspace_ids(&self, ids: &[u64]) {
        self.xfwl4_channel.set_property(PROP_WORKSPACE_IDS, ids);
    }

    fn on_workspace_count_changed(&mut self, new_count: u32) -> Option<u32> {
        assert!(self.workspaces.len() <= i32::MAX as usize);
        let old_count = self.workspaces.len() as u32;
        self.update_geometry(self.geometry.h, new_count);

        if new_count > old_count {
            let names = self.get_workspace_names_uncached();
            let outputs = self
                .outputs()
                .flat_map(|output| self.output_geometry(output).map(|geom| (output.clone(), geom)))
                .collect::<Vec<_>>();

            let mut ids = self.get_workspace_ids_uncached();
            if ids.len() < new_count as usize {
                ids.extend(std::iter::repeat_with(rand::random::<u64>).take(new_count as usize - ids.len()));
                self.set_xfconf_workspace_ids(&ids);
            }

            let start = old_count;
            let render_dirty = Rc::clone(&self.render_dirty);
            let new_workspaces = zip_all_first(
                (start..new_count).zip(ids.into_iter().skip(start as usize)),
                names.into_iter().skip(start as usize),
            )
            .map(|((i, id), name)| {
                let name = name.unwrap_or_else(|| tr!("Workspace {}", i + 1));
                let position = position_for_workspace_index(i, self.geometry, new_count);
                let mut new_workspace = Workspace::new(id, name, position, Rc::clone(&render_dirty));
                for (output, geom) in &outputs {
                    new_workspace.map_output(output, geom.loc);
                }
                new_workspace
            });

            self.workspaces.extend(new_workspaces);

            for (i, workspace) in self.workspaces.iter_mut().enumerate().map(|(i, workspace)| (i as u32, workspace)) {
                if i < old_count {
                    update_workspace_position(workspace, i, new_count, self.geometry, &mut self.ext_workspace_state);
                } else {
                    self.ext_workspace_state.workspace_created(WorkspaceCreatedInput {
                        id: &workspace.id().to_string(),
                        name: workspace.name(),
                        coordinates: workspace.position(),
                        is_active: false,
                    });
                }
            }

            None
        } else if new_count < old_count {
            let removed = self.workspaces.split_off(new_count as usize);
            self.set_xfconf_workspace_ids(&self.workspaces.iter().map(|workspace| workspace.id()).collect::<Vec<u64>>());
            let target_workspace = self.workspaces.last_mut().unwrap();

            for removed_workspace in removed.into_iter().rev() {
                // Move non-pinned windows to the target workspace.
                for window in removed_workspace.visible_windows().cloned() {
                    if !window.pinned() {
                        let location = removed_workspace.window_location(&window).unwrap_or_default();
                        // TODO: need to make sure parents are mapped before children
                        let parent = window.parent();
                        target_workspace.map_window(window, location, false, parent.as_ref());
                    }
                }
                for window in removed_workspace.minimized_windows().cloned() {
                    if !window.pinned() {
                        let location = removed_workspace.minimized_window_location(&window).unwrap_or_default();
                        let bbox = removed_workspace.minimized_window_bbox(&window).unwrap_or_default();
                        target_workspace.add_minimized_window(window, location, bbox);
                    }
                }

                self.ext_workspace_state.workspace_destroyed(&removed_workspace.id().to_string());
            }

            for (i, workspace) in self.workspaces.iter_mut().enumerate().map(|(i, workspace)| (i as u32, workspace)) {
                update_workspace_position(workspace, i, new_count, self.geometry, &mut self.ext_workspace_state);
            }

            (self.active_space >= new_count).then_some(new_count - 1)
        } else {
            None
        }
    }

    fn on_workspace_names_changed(&mut self, new_names: Vec<String>) {
        for (i, (workspace, new_name)) in zip_all_first(self.workspaces.iter_mut(), new_names).enumerate() {
            let new_name = new_name.unwrap_or_else(|| tr!("Workspace {}", i + 1));
            if new_name != workspace.name() {
                workspace.set_name(new_name);
                self.ext_workspace_state.workspace_changed(
                    &workspace.id().to_string(),
                    WorkspaceChangedInput {
                        name: Some(workspace.name()),
                        ..Default::default()
                    },
                );
            }
        }
    }

    fn on_workspace_num_rows_changed(&mut self, new_nrows: u32) {
        if new_nrows != self.geometry.h {
            let nworkspaces = self.workspaces.len() as u32;
            self.update_geometry(new_nrows, nworkspaces);

            for (i, workspace) in self.workspaces.iter_mut().enumerate().map(|(i, workspace)| (i as u32, workspace)) {
                update_workspace_position(workspace, i, nworkspaces, self.geometry, &mut self.ext_workspace_state);
            }
        }
    }
}

impl<BackendData: Backend + 'static> ExtWorkspaceHandler for Xfwl4State<BackendData> {
    fn ext_workspace_state(&mut self) -> &mut ExtWorkspaceState<Self> {
        &mut self.core.workspace_manager.ext_workspace_state
    }

    fn on_workspace_activate(&mut self, workspace_id: &str) {
        if let Ok(workspace_id) = workspace_id.parse::<u64>()
            && let Some(workspace_num) = self
                .core
                .workspace_manager
                .workspaces
                .iter()
                .position(|workspace| workspace.id() == workspace_id)
        {
            self.set_active_workspace(workspace_num as u32);
        }
    }

    fn on_workspace_deactivate(&mut self, _workspace_id: &str) {
        // We don't support deactivating a workspace without activating another, so we just do
        // nothing here.
    }

    fn on_workspace_create(&mut self, workspace_name: &str) {
        self.core.workspace_manager.add_workspace(Some(workspace_name.to_owned()));
    }

    fn on_workspace_remove(&mut self, workspace_id: &str) {
        if let Ok(workspace_id) = workspace_id.parse::<u64>()
            && let Some(index) = self
                .core
                .workspace_manager
                .workspaces
                .iter()
                .position(|workspace| workspace.id() == workspace_id)
        {
            self.core.workspace_manager.remove_workspace(index as u32);
        }
    }

    fn on_new_client_bind(&mut self, client: &Client) {
        self.core.flush_client_workspace_events(client);
    }
}

#[inline]
fn position_for_workspace_index(index: u32, geometry: Size<u32, Logical>, nworkspaces: u32) -> Point<u32, Logical> {
    debug_assert!(nworkspaces > 0);
    debug_assert!(geometry.w > 0);
    debug_assert!(geometry.h > 0);

    let y = index / geometry.w;
    let x = index % geometry.w;
    Point::new(x, y)
}

#[inline]
fn workspace_index_for_position(col: u32, row: u32, geometry: Size<u32, Logical>, nworkspaces: u32) -> Option<u32> {
    debug_assert!(nworkspaces > 0);
    debug_assert!(geometry.w > 0);
    debug_assert!(geometry.h > 0);

    if row < geometry.h && col < geometry.w {
        let index = row * geometry.w + col;
        (index < nworkspaces).then_some(index)
    } else {
        None
    }
}

fn update_workspace_position<BackendData: Backend + 'static>(
    workspace: &mut Workspace,
    index: u32,
    nworkspaces: u32,
    geometry: Size<u32, Logical>,
    ext_workspace_state: &mut ExtWorkspaceState<Xfwl4State<BackendData>>,
) {
    let new_position = position_for_workspace_index(index, geometry, nworkspaces);
    if new_position != workspace.position() {
        workspace.set_position(new_position);
        ext_workspace_state.workspace_changed(
            &workspace.id().to_string(),
            WorkspaceChangedInput {
                coordinates: Some(new_position),
                ..Default::default()
            },
        );
    }
}
