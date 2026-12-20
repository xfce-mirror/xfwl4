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

use std::collections::VecDeque;

use smithay::{
    desktop::{PopupUngrabStrategy, WindowSurface, WindowSurfaceType, find_popup_root_surface, layer_map_for_output, space::SpaceElement},
    input::Seat,
    output::Output,
    reexports::{wayland_protocols::xdg::shell::server::xdg_toplevel, wayland_server::Resource},
    utils::{Logical, Point, Rectangle, SERIAL_COUNTER, Serial, Size},
    wayland::seat::WaylandFocus,
};

use crate::{
    backend::Backend,
    core::{
        config::{ActivateAction, OutputAndRect, adjacent_monitor_in_direction},
        cycle::CyclingPhase,
        focus::KeyboardFocusTarget,
        handlers::ToplevelChangedInput,
        placement::FillMode,
        shell::{
            TileMode, WindowCapabilities, WindowElement, WindowFlags, WindowLayout, WorkspaceLocation, output_and_geom_for_anchored_layout,
            remove_all_layout_states, ssd::DecorationInput, xdg::send_unfulfilled_configure,
        },
        state::Xfwl4State,
        util::{Direction, LayerSurfaceExt},
        workspaces::manager::WorkspaceMove,
    },
    util::OutputExt,
};

mod manager;
mod stacking;
mod workspace;

pub use manager::{WindowOutputChangeEvent, WindowStackingLayer, WorkspaceManager};
pub use workspace::Workspace;

impl WindowElement {
    fn set_minimized_state(&self, is_minimized: bool) {
        self.props().is_minimized = is_minimized;

        match self.0.underlying_surface() {
            WindowSurface::Wayland(surface) => {
                surface.with_pending_state(|state| {
                    if is_minimized {
                        state.states.set(xdg_toplevel::State::Suspended);
                    } else {
                        state.states.unset(xdg_toplevel::State::Suspended);
                    }
                });

                if surface.is_initial_configure_sent() {
                    surface.send_pending_configure();
                }
            }
            #[cfg(feature = "xwayland")]
            WindowSurface::X11(x11_surface) => {
                if x11_surface.is_hidden() != is_minimized {
                    let _ = x11_surface.set_hidden(is_minimized);
                }
            }
        }
    }
}

impl<BackendData: Backend + 'static> Xfwl4State<BackendData> {
    pub(in crate::core) fn set_active_workspace(&mut self, workspace_number: u32) {
        let previously_active = self.active_window();

        // Annoying, need to do this first before 'self' gets borrowed mutably below.
        let window_under_pointer = self
            .surface_under_for_workspace(self.core.pointer.current_location(), workspace_number)
            .and_then(|(target, _)| self.window_for_pointer_focus_target(&target));

        let changed = if let Some((_, new_workspace)) = self.core.workspace_manager.set_active_workspace(workspace_number) {
            let new_active_window = if self.core.config.click_to_focus() {
                new_workspace.active_window().cloned()
            } else {
                window_under_pointer.clone()
            }
            .or_else(|| new_workspace.topmost_focusable_window().cloned());

            if let Some(active_window) = new_active_window {
                self.activate_window(&active_window, true, self.core.config.activate_action(), None);
            } else {
                self.clear_window_focus(SERIAL_COUNTER.next_serial());
            }

            self.core.set_pointer_window(window_under_pointer);
            self.core.set_pointer_focus_dirty();
            true
        } else {
            false
        };

        if changed {
            #[cfg(feature = "xwayland")]
            {
                self.core.xwayland_state.update_active_workspace(workspace_number);
                self.x11_update_window_stacking_order();
            }
            self.core.cancel_focus_follows_mouse_timers();
        }

        self.notify_active_window_change(previously_active);
    }

    pub(in crate::core) fn toggle_active_workspace(&mut self, workspace_number: u32) {
        if workspace_number == self.core.workspace_manager.active_workspace_index() && self.core.config.toggle_workspaces() {
            let prev_ws_num = self.core.workspace_manager.previous_active_workspace_index();
            self.set_active_workspace(prev_ws_num);
        } else {
            self.set_active_workspace(workspace_number);
        }
    }

    pub(in crate::core) fn scrolled_for_workspace_switch(&mut self, amount: f64) {
        let steps = self.core.workspace_manager.scrolled_for_switch(amount);
        if steps != 0 {
            let wrap = self.core.config.wrap_cycle();
            let new_index = self.core.workspace_manager.sequential_workspace_index(steps, wrap);
            if let Some(index) = new_index {
                self.set_active_workspace(index);
            }
        }
    }

    pub(in crate::core) fn append_workspace(&mut self) {
        self.core.workspace_manager.add_workspace(None);

        #[cfg(feature = "xwayland")]
        {
            self.core
                .xwayland_state
                .update_workspace_count(self.core.workspace_manager.workspaces().len() as u32);
            self.core
                .xwayland_state
                .update_workspace_names(self.core.workspace_manager.workspace_names());
            self.core
                .xwayland_state
                .update_workspace_layout(self.core.workspace_manager.geometry());
            self.x11_update_workarea();
            self.x11_update_window_stacking_order();
        }
    }

    pub(in crate::core) fn insert_workspace(&mut self, at_index: u32) {
        self.core.workspace_manager.insert_workspace(at_index, None);

        #[cfg(feature = "xwayland")]
        {
            self.core
                .xwayland_state
                .update_workspace_count(self.core.workspace_manager.workspaces().len() as u32);
            self.core
                .xwayland_state
                .update_workspace_names(self.core.workspace_manager.workspace_names());
            self.core
                .xwayland_state
                .update_workspace_layout(self.core.workspace_manager.geometry());
            self.core
                .xwayland_state
                .update_active_workspace(self.core.workspace_manager.active_workspace_index());
            self.x11_update_workarea();
            self.x11_update_window_stacking_order();
        }
    }

    pub(in crate::core) fn remove_workspace(&mut self, index: u32) {
        if let Some(new_ws_num) = self.core.workspace_manager.remove_workspace(index) {
            self.set_active_workspace(new_ws_num);
        }

        #[cfg(feature = "xwayland")]
        {
            self.core
                .xwayland_state
                .update_workspace_count(self.core.workspace_manager.workspaces().len() as u32);
            self.core
                .xwayland_state
                .update_workspace_names(self.core.workspace_manager.workspace_names());
            self.core
                .xwayland_state
                .update_workspace_layout(self.core.workspace_manager.geometry());
            self.x11_update_workarea();
            self.x11_update_window_stacking_order();
        }
    }

    pub(in crate::core) fn new_window<P: Into<Point<i32, Logical>>>(
        &mut self,
        window: WindowElement,
        location: P,
        allow_activate: bool,
        workspace_number: Option<u32>,
    ) {
        let previously_active = self.active_window();

        if !window.props().flags.contains(WindowFlags::NO_CYCLE) {
            self.core.cycling_state.add_window(window.clone());
        }

        let workspace_number = workspace_number.unwrap_or_else(|| self.core.workspace_manager.active_workspace_index());
        window.props().workspace_loc = WorkspaceLocation::Single(workspace_number);

        let give_focus = allow_activate
            && self.core.config.focus_new()
            && workspace_number == self.core.workspace_manager.active_workspace_index()
            && self.core.cycling_state.cycling_phase() == CyclingPhase::None;
        let parent = window.parent();

        self.core
            .workspace_manager
            .new_window(window.clone(), location, give_focus, Some(workspace_number), parent.as_ref());
        self.update_window_decorations_scale(&window);

        #[cfg(feature = "xwayland")]
        self.core.xwayland_state.update_window_workspace_location(&window);

        if give_focus {
            self.focus_window(&window, SERIAL_COUNTER.next_serial(), None);
        }

        if self.core.cycling_state.cycling_phase() == CyclingPhase::Active {
            self.add_window_to_tabwin(&window);
        }

        #[cfg(feature = "xwayland")]
        self.x11_update_window_stacking_order();

        self.core.set_pointer_focus_dirty();

        self.notify_active_window_change(previously_active);

        self.core.update_window_stacking_serial(&window);
        self.core.queue_window_session_sync(&window);
    }

    pub(in crate::core) fn focus_window(&mut self, window: &WindowElement, serial: Serial, seat: Option<Seat<Self>>) {
        let window = window.modal_blocker().unwrap_or_else(|| window.clone());
        self.core.cycling_state.move_window_to_front(&window);
        self.focus_target(window, serial, seat);
    }

    pub(in crate::core) fn focus_target<F: Into<KeyboardFocusTarget>>(&mut self, focus: F, serial: Serial, seat: Option<Seat<Self>>) {
        let focus = focus.into();
        self.update_focus_target(Some(focus), serial, seat);
    }

    pub(in crate::core) fn update_focus_target<F: Into<Option<KeyboardFocusTarget>>>(
        &mut self,
        focus: F,
        serial: Serial,
        seat: Option<Seat<Self>>,
    ) {
        let focus = focus.into();
        let change_permitted = if self.core.session_is_locked() {
            let permitted = focus.as_ref().is_none_or(|focus| self.core.session_lock_owns_focus_target(focus));
            if !permitted {
                tracing::debug!("Suppressing attempt to move focus to non lock surface while session is locked.  Stack:");
                let error = anyhow::anyhow!("");
                tracing::debug!("{}", error.backtrace());
            }
            permitted
        } else {
            self.layer_surface_with_exclusive_focus().is_none_or(|layer_surface| match &focus {
                Some(KeyboardFocusTarget::LayerSurface(surface)) => layer_surface == *surface,
                Some(KeyboardFocusTarget::Popup(popup)) => find_popup_root_surface(popup)
                    .ok()
                    .is_some_and(|root| root == *layer_surface.wl_surface()),
                None => true,
                _ => false,
            })
        };

        if change_permitted {
            if let Some(KeyboardFocusTarget::Window(window)) = &focus
                && let Some(window) = self.core.workspace_manager.active_workspace().find_window(|elem| elem.0 == *window)
            {
                self.set_window_urgent_state(&window, false);
            }

            if let Some(keyboard) = seat.as_ref().unwrap_or(&self.core.seat).get_keyboard() {
                keyboard.set_focus(self, focus, serial);
            }

            self.schedule_render();
        }
    }

    // A window's `active()` flag tracks the workspace's designated active window, which is not the
    // same thing as holding the keyboard focus: layer-shell surfaces (the panel, the desktop,
    // notifications) take focus without disturbing it, and popups take it from their own parent.
    pub(in crate::core) fn window_has_keyboard_focus(&self, window: &WindowElement, seat: Option<&Seat<Self>>) -> bool {
        seat.unwrap_or(&self.core.seat)
            .get_keyboard()
            .and_then(|keyboard| keyboard.current_focus())
            .is_some_and(|focus| match focus {
                KeyboardFocusTarget::Window(focused) => focused == window.0,
                KeyboardFocusTarget::Popup(popup) => {
                    find_popup_root_surface(&popup).is_ok_and(|root| self.window_for_surface(&root).as_ref() == Some(window))
                }
                KeyboardFocusTarget::LayerSurface(_) => false,
                KeyboardFocusTarget::LockSurface(_) => false,
            })
    }

    fn focus_is_layer_shell(&self, focus: &KeyboardFocusTarget) -> bool {
        match focus {
            KeyboardFocusTarget::LayerSurface(_) => true,
            KeyboardFocusTarget::Popup(popup) => find_popup_root_surface(popup).is_ok_and(|root| {
                self.core.workspace_manager.active_workspace().outputs().any(|output| {
                    layer_map_for_output(output)
                        .layer_for_surface(&root, WindowSurfaceType::ALL)
                        .is_some()
                })
            }),
            KeyboardFocusTarget::Window(_) => false,
            KeyboardFocusTarget::LockSurface(_) => false,
        }
    }

    // Layer surfaces keep keyboard focus independently of the window stack, so don't take
    // focus away from one just because no window is left to hand it to.
    fn clear_window_focus(&mut self, serial: Serial) {
        if !self
            .core
            .current_keyboard_focus()
            .is_some_and(|focus| self.focus_is_layer_shell(&focus))
        {
            self.update_focus_target(None, serial, None);
        }
    }

    pub(in crate::core) fn relocate_window<P: Into<Point<i32, Logical>>>(&mut self, window: &WindowElement, location: P) {
        if self.core.workspace_manager.relocate_window(window, location) {
            self.update_window_decorations_scale(window);
            #[cfg(feature = "xwayland")]
            self.x11_window_send_configure(window);
        }
    }

    fn fullscreen_window_centered_location(output_geom: Rectangle<i32, Logical>, window_size: Size<i32, Logical>) -> Point<i32, Logical> {
        let output_size = output_geom.size.to_f64();
        let window_size = window_size.to_f64();
        let offset =
            Point::<f64, Logical>::from(((output_size.w - window_size.w) / 2., (output_size.h - window_size.h) / 2.)).to_i32_round();
        output_geom.loc + offset
    }

    pub(in crate::core) fn recenter_fullscreen_window(&mut self, window: &WindowElement) {
        let Some(geom) = self.core.workspace_manager.window_geometry(window).filter(|geom| !geom.is_empty()) else {
            return;
        };

        let mut relocated = false;
        for output in self.core.workspace_manager.fullscreen_outputs_for_window(window) {
            if let Some(output_geom) = self.core.workspace_manager.output_geometry(&output) {
                let location = Self::fullscreen_window_centered_location(output_geom, geom.size);
                self.relocate_window(window, location);
                relocated = true;
            }
        }

        if relocated {
            self.core.set_pointer_focus_dirty();
        }
    }

    pub(in crate::core) fn remove_window(&mut self, window: &WindowElement) {
        if window.session_state_dirty() {
            self.core.sync_session_store_for_window(window);
        }

        // Only losing the focused window should move focus; removing one that never had it must
        // leave focus where it is, or closing a background window would steal it.
        let was_focused = window.active() || self.window_has_keyboard_focus(window, None);

        self.core.cycling_state.remove_window(window);
        self.core.workspace_manager.remove_window(window);
        self.core.compositor_ui_state.tabwin_remove_window(window.window_id());
        self.core.close_dialog_for_window(window);

        // Forgetting it as the pointer window also cancels any focus timer still aimed at it, and
        // lets focus-follows-mouse re-evaluate against whatever is underneath rather than waiting
        // for the pointer to cross a window boundary.
        if self.core.input_state.is_pointer_window(window) {
            self.core.set_pointer_window(None);
        }
        self.core.set_pointer_focus_dirty();

        if was_focused && self.core.cycling_state.cycling_phase() == CyclingPhase::None {
            if let Some(window) = { self.core.workspace_manager.active_workspace().topmost_focusable_window().cloned() } {
                self.activate_window(&window, true, self.core.config.activate_action(), None);
            } else {
                self.clear_window_focus(SERIAL_COUNTER.next_serial());
            }
        }

        #[cfg(feature = "xwayland")]
        self.x11_update_window_stacking_order();
    }

    fn active_window(&self) -> Option<WindowElement> {
        self.core.workspace_manager.active_workspace().active_window().cloned()
    }

    fn notify_toplevel_state(&mut self, window: &WindowElement) {
        self.core.toplevel_changed(
            window,
            ToplevelChangedInput {
                state: Some(window.state()),
                ..Default::default()
            },
        );
    }

    // The active window changes through several paths (activation, raising,
    // lowering, workspace switches); each captures the previously-active window
    // and calls this afterward, so foreign-toplevel clients are always notified,
    // deactivated window before activated window.
    fn notify_active_window_change(&mut self, previously_active: Option<WindowElement>) {
        let now_active = self.active_window();
        if previously_active != now_active {
            if let Some(window) = &previously_active {
                self.notify_toplevel_state(window);
            }
            if let Some(window) = &now_active {
                self.notify_toplevel_state(window);
            }
        }
    }

    pub(in crate::core) fn activate_window(
        &mut self,
        window: &WindowElement,
        raise: bool,
        action: ActivateAction,
        seat: Option<Seat<Self>>,
    ) {
        // The modal takes the activation as well as the focus, or its parent would keep the active
        // titlebar while keystrokes went to the modal.
        let window = &window.modal_blocker().unwrap_or_else(|| window.clone());

        let previously_active = self.active_window();
        let active_workspace_index = self.core.workspace_manager.active_workspace_index();
        let window_workspace_index = match window.props().workspace_loc {
            WorkspaceLocation::Single(num) => num,
            WorkspaceLocation::All => active_workspace_index,
        };

        if active_workspace_index == window_workspace_index || action != ActivateAction::None {
            let window_workspace_index = if active_workspace_index != window_workspace_index {
                match action {
                    ActivateAction::Bring => {
                        self.move_window_to_workspace(window, WorkspaceMove::Index(active_workspace_index));
                        active_workspace_index
                    }
                    ActivateAction::Switch => {
                        self.set_active_workspace(window_workspace_index);
                        window_workspace_index
                    }
                    ActivateAction::None => window_workspace_index,
                }
            } else {
                window_workspace_index
            };

            let old_active_window = self
                .core
                .workspace_manager
                .active_workspace()
                .visible_windows()
                .find(|active_window| active_window.active())
                .cloned();

            if window.minimized() {
                self.set_window_unminimized(window, SERIAL_COUNTER.next_serial(), false);
            }

            if raise {
                self.raise_window(window, SERIAL_COUNTER.next_serial(), true);
            } else if let Some(workspace) = self
                .core
                .workspace_manager
                .workspaces_mut()
                .get_mut(window_workspace_index as usize)
            {
                workspace.set_active_window(Some(window));
            }

            if old_active_window.as_ref() != Some(window) || !self.window_has_keyboard_focus(window, seat.as_ref()) {
                let serial = SERIAL_COUNTER.next_serial();
                self.focus_window(window, serial, seat);
            }
        }

        self.notify_active_window_change(previously_active);
    }

    fn set_window_minimized_internal(&mut self, window: &WindowElement) {
        if self.core.workspace_manager.set_window_minimized(window) {
            if !self.core.config.cycle_minimized() {
                self.core.cycling_state.move_window_to_back(window);
            }
            window.set_minimized_state(true);
            window.set_activate(false);

            self.update_window_capabilities(window);
            self.core.set_pointer_focus_dirty();

            self.core.toplevel_changed(
                window,
                ToplevelChangedInput {
                    state: Some(window.state()),
                    ..Default::default()
                },
            );

            self.core.update_window_stacking_serial(window);
            self.core.queue_window_session_sync(window);
        }
    }

    pub(in crate::core) fn set_window_minimized(&mut self, window: &WindowElement) {
        if window.capabilities().contains(WindowCapabilities::MINIMIZE) {
            // Here we do a breadth-first traversal, but upside down.
            let mut windows = Vec::new();
            let mut queue = VecDeque::new();
            queue.push_back(window.clone());

            while let Some(window) = queue.pop_front() {
                for child in window.children() {
                    queue.push_back(child);
                }
                windows.push(window);
            }

            let was_active = windows.into_iter().rev().fold(false, |was_active_accum, window| {
                let was_active = window.active();
                self.set_window_minimized_internal(&window);
                was_active_accum | was_active
            });

            if was_active {
                if let Some(window) = { self.core.workspace_manager.active_workspace().topmost_focusable_window().cloned() } {
                    self.activate_window(&window, true, self.core.config.activate_action(), None);
                } else {
                    self.clear_window_focus(SERIAL_COUNTER.next_serial());
                }
            }
        }
    }

    fn set_window_unminimized_internal(&mut self, window: &WindowElement, serial: Serial, activate: bool) {
        if self.core.workspace_manager.set_window_unminimized(window, activate) {
            // Clearing the minimized flag first, so that the window has its SHADE capability back
            // by the time we ask to unshade it.
            window.set_minimized_state(false);
            self.set_window_shaded(window, false);

            if activate {
                self.focus_window(window, serial, None);
            }

            self.update_window_capabilities(window);
            self.core.set_pointer_focus_dirty();

            #[cfg(feature = "xwayland")]
            self.x11_update_window_stacking_order();

            self.core.toplevel_changed(
                window,
                ToplevelChangedInput {
                    state: Some(window.state()),
                    ..Default::default()
                },
            );

            self.core.update_window_stacking_serial(window);
            self.core.queue_window_session_sync(window);
        }
    }

    pub(in crate::core) fn set_window_unminimized(&mut self, window: &WindowElement, serial: Serial, activate: bool) {
        let previously_active = self.active_window();

        self.maybe_clear_show_desktop_for(window);

        // Minimizing a window minimizes its descendants too, so restore the whole tree,
        // walking from the root down so parents are remapped before their children.
        let mut queue = VecDeque::new();
        queue.push_back(window.root_ancestor());
        while let Some(w) = queue.pop_front() {
            for child in w.children() {
                queue.push_back(child);
            }
            self.set_window_unminimized_internal(&w, serial, activate && &w == window);
        }

        self.notify_active_window_change(previously_active);
    }

    pub(in crate::core) fn toggle_show_desktop(&mut self) {
        if self.core.workspace_manager.showing_desktop() {
            self.deactivate_show_desktop();
        } else {
            self.activate_show_desktop();
        }
    }

    pub(in crate::core) fn activate_show_desktop(&mut self) {
        if !self.core.workspace_manager.showing_desktop() {
            let windows: Vec<WindowElement> = self
                .core
                .workspace_manager
                .workspaces()
                .iter()
                .flat_map(|ws| ws.visible_windows().cloned())
                .filter(is_show_desktop_eligible)
                .collect();

            for window in &windows {
                window.props().was_shown_before_show_desktop = true;
                self.set_window_minimized(window);
            }

            self.core.workspace_manager.set_showing_desktop(true);
            #[cfg(feature = "xwayland")]
            self.core.xwayland_state.set_showing_desktop(true);
        }
    }

    pub(in crate::core) fn deactivate_show_desktop(&mut self) {
        if self.core.workspace_manager.showing_desktop() {
            let to_restore: Vec<WindowElement> = self
                .core
                .workspace_manager
                .workspaces()
                .iter()
                .flat_map(|ws| ws.minimized_windows().cloned())
                .filter(|w| w.props().was_shown_before_show_desktop)
                .collect();

            self.core.workspace_manager.set_showing_desktop(false);
            for w in &to_restore {
                w.props().was_shown_before_show_desktop = false;
            }
            #[cfg(feature = "xwayland")]
            self.core.xwayland_state.set_showing_desktop(false);

            let serial = SERIAL_COUNTER.next_serial();
            for window in &to_restore {
                self.set_window_unminimized(window, serial, false);
            }

            let focus_target = to_restore
                .iter()
                // Prefer focusing a fullscreen window from the restore set.
                .find(|w| w.fullscreened())
                .or_else(|| to_restore.last())
                .cloned();
            if let Some(target) = focus_target {
                self.activate_window(&target, true, self.core.config.activate_action(), None);
            }
        }
    }

    fn maybe_clear_show_desktop_for(&mut self, window: &WindowElement) {
        if self.core.workspace_manager.showing_desktop() && window.props().was_shown_before_show_desktop {
            self.core.workspace_manager.set_showing_desktop(false);
            for ws in self.core.workspace_manager.workspaces() {
                for w in ws.visible_windows().chain(ws.minimized_windows()) {
                    w.props().was_shown_before_show_desktop = false;
                }
            }
            #[cfg(feature = "xwayland")]
            self.core.xwayland_state.set_showing_desktop(false);
        }
    }

    pub(in crate::core) fn set_window_maximized(
        &mut self,
        window: &WindowElement,
        fill_mode: FillMode,
        anchor: Option<Point<f64, Logical>>,
    ) {
        if window.capabilities().contains(WindowCapabilities::MAXIMIZE) {
            self.enter_anchored_layout(window, WindowLayout::Maximized(fill_mode), anchor);
        } else if let Some(surface) = window.0.toplevel() {
            send_unfulfilled_configure(surface);
        }
    }

    pub(in crate::core) fn set_window_unmaximized(&mut self, window: &WindowElement, new_location: Option<Point<i32, Logical>>) {
        if window.maximized() {
            self.exit_anchored_layout(window, new_location);
        } else if let Some(surface) = window.0.toplevel() {
            send_unfulfilled_configure(surface);
        }
    }

    /// Enters an anchored layout (maximized or tiled), replacing whichever layout (if any) is
    /// currently active.
    ///
    /// `saved_geom` holds the window's normal geometry, which will (usually) be restored when
    /// existing the anchored layout, so it is only captured when transitioning out of the normal
    /// layout, and is never overwritten when transitioning directly between different anchored
    /// layouts.
    ///
    /// If entering the layout fails (e.g. the size hints don't allow for it), the previous layout
    /// is restored.
    fn enter_anchored_layout(&mut self, window: &WindowElement, layout: WindowLayout, anchor: Option<Point<f64, Logical>>) {
        self.set_window_shaded(window, false);

        if let Some((output, output_geom)) = output_and_geom_for_anchored_layout(&self.core.workspace_manager, window, anchor) {
            let old_geom = self.core.workspace_manager.window_geometry(window);
            let mut props = window.props();
            let previous_layout = props.window_layout;
            let captured_saved_geom = props.saved_geom.is_none();
            if captured_saved_geom {
                props.saved_geom = old_geom.filter(|geom| !geom.is_empty());
            }
            props.window_layout = layout;
            drop(props);

            if let Some(mut window_decorations) = window.decorations_mut() {
                window_decorations.update(DecorationInput::Maximized(match layout {
                    WindowLayout::Maximized(fill_mode) => Some(fill_mode),
                    WindowLayout::Normal | WindowLayout::Tiled(_) => None,
                }));
            }
            #[cfg(feature = "xwayland")]
            self.core.xwayland_state.update_window_frame_extents(window);
            self.update_window_capabilities(window);

            if self.apply_anchored_layout(window, layout, &output, output_geom).is_none() {
                let mut props = window.props();
                props.window_layout = previous_layout;
                if captured_saved_geom {
                    props.saved_geom = None;
                }
                drop(props);

                if let Some(mut window_decorations) = window.decorations_mut() {
                    window_decorations.update(DecorationInput::Maximized(match previous_layout {
                        WindowLayout::Maximized(fill_mode) => Some(fill_mode),
                        WindowLayout::Normal | WindowLayout::Tiled(_) => None,
                    }));
                }
            }

            self.core.toplevel_changed(
                window,
                ToplevelChangedInput {
                    state: Some(window.state()),
                    ..Default::default()
                },
            );

            self.core.queue_window_session_sync(window);
        }
    }

    fn exit_anchored_layout(&mut self, window: &WindowElement, new_location: Option<Point<i32, Logical>>) {
        self.set_window_shaded(window, false);

        let saved_geom = {
            let mut props = window.props();
            props.window_layout = WindowLayout::Normal;
            props.anchored_output = None;
            props.saved_geom.take()
        };

        if let Some(mut window_decorations) = window.decorations_mut() {
            window_decorations.update(DecorationInput::Maximized(None));
        }
        #[cfg(feature = "xwayland")]
        self.core.xwayland_state.update_window_frame_extents(window);
        self.update_window_capabilities(window);

        let content_size = saved_geom.map(|mut geom| {
            // `saved_geom` is the full frame rect including decoration extents; the configure
            // size is the content size.
            let extents = window.decorations().map(|decorations| decorations.decorations_extents());
            geom.size.w = (geom.size.w - extents.map(|e| e.left + e.right).unwrap_or(0)).max(1);
            geom.size.h = (geom.size.h - extents.map(|e| e.top + e.bottom).unwrap_or(0)).max(1);
            geom
        });

        match window.0.underlying_surface() {
            WindowSurface::Wayland(surface) => {
                surface.with_pending_state(|state| {
                    remove_all_layout_states(state);
                    state.size = content_size.map(|geom| geom.size);
                });

                send_unfulfilled_configure(surface);
            }

            #[cfg(feature = "xwayland")]
            WindowSurface::X11(surface) => {
                let _ = surface.set_maximized(false);
                if let Some(content_size) = content_size {
                    let _ = surface.configure(window.x11_client_rect(content_size));
                }
            }
        }

        self.core.toplevel_changed(
            window,
            ToplevelChangedInput {
                state: Some(window.state()),
                ..Default::default()
            },
        );

        if let Some(new_location) = new_location.or_else(|| saved_geom.map(|geom| geom.loc)) {
            self.relocate_window(window, new_location);
        }

        self.core.queue_window_session_sync(window);
    }

    /// Clears all anchored-layout bookkeeping.
    ///
    /// This drops `saved_geom` without restoring it, and doesn't configure the client, so the
    /// caller must do so when ready.
    pub(in crate::core) fn clear_anchored_metadata(&mut self, window: &WindowElement) {
        let mut props = window.props();
        props.saved_geom = None;
        props.window_layout = WindowLayout::Normal;
        props.anchored_output = None;
        drop(props);

        // The decoration and X11 updates below are no-ops unless the window was maximized
        // (tiled windows are never flagged as either); capabilities never depend on the layout
        // and the update is change-detected in any case.
        if let Some(mut window_decorations) = window.decorations_mut() {
            window_decorations.update(DecorationInput::Maximized(None));
        }
        #[cfg(feature = "xwayland")]
        self.core.xwayland_state.update_window_frame_extents(window);
        self.update_window_capabilities(window);

        match window.0.underlying_surface() {
            WindowSurface::Wayland(surface) => {
                surface.with_pending_state(|state| {
                    remove_all_layout_states(state);
                });
            }

            #[cfg(feature = "xwayland")]
            WindowSurface::X11(surface) => {
                let _ = surface.set_maximized(false);
            }
        }

        self.core.toplevel_changed(
            window,
            ToplevelChangedInput {
                state: Some(window.state()),
                ..Default::default()
            },
        );
    }

    pub(in crate::core) fn set_window_tiled(&mut self, window: &WindowElement, mode: TileMode, anchor: Option<Point<f64, Logical>>) {
        if window.can_tile() {
            self.enter_anchored_layout(window, WindowLayout::Tiled(mode), anchor);
        }
    }

    pub(in crate::core) fn reapply_anchored_layouts(&mut self) {
        let outputs: Vec<_> = self.core.workspace_manager.outputs().cloned().collect();
        for output in &outputs {
            self.reapply_anchored_layouts_on_output(output);
        }
    }

    pub(in crate::core) fn reapply_anchored_layouts_on_output(&mut self, output: &Output) {
        let affected: Vec<WindowElement> = self
            .core
            .workspace_manager
            .workspaces()
            .iter()
            .enumerate()
            .flat_map(|(workspace_num, workspace)| {
                workspace
                    .visible_windows()
                    .filter(move |window| {
                        (!window.pinned() || workspace_num == 0)
                            && window.current_layout() != WindowLayout::Normal
                            && window.props().anchored_output.as_ref().and_then(|w| w.upgrade()).as_ref() == Some(output)
                    })
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .collect();

        if let Some(output_geom) = self.core.workspace_manager.output_geometry(output) {
            let mut untile_windows = Vec::new();
            for window in &affected {
                let layout = window.current_layout();
                if self.apply_anchored_layout(window, layout, output, output_geom).is_none() {
                    untile_windows.push(window.clone());
                }
            }
            for window in untile_windows {
                self.set_window_untiled(&window, None);
            }

            for window in affected {
                self.core.queue_window_session_sync(&window);
            }
        }
    }

    pub(in crate::core) fn apply_anchored_layout(
        &mut self,
        window: &WindowElement,
        layout: WindowLayout,
        output: &Output,
        output_geom: Rectangle<i32, Logical>,
    ) -> Option<()> {
        let zone = self.output_window_area(output, output_geom);

        window.clear_resize_state();

        if let Some(mut geometry) = layout.geometry_in_zone(zone) {
            match layout {
                WindowLayout::Maximized(FillMode::Vertical) => {
                    if let Some(saved_geom) = { window.props().saved_geom } {
                        geometry.loc.x = saved_geom.loc.x;
                        geometry.size.w = saved_geom.size.w;
                    }
                }
                WindowLayout::Maximized(FillMode::Horizontal) => {
                    if let Some(saved_geom) = { window.props().saved_geom } {
                        geometry.loc.y = saved_geom.loc.y;
                        geometry.size.h = saved_geom.size.h;
                    }
                }
                _ => (),
            }

            if let Some(mut window_decorations) = window.decorations_mut() {
                window_decorations.refresh_layout();
                let e = window_decorations.decorations_extents();
                geometry.size.w -= e.left + e.right;
                geometry.size.h -= e.top + e.bottom;
            }
            #[cfg(feature = "xwayland")]
            self.core.xwayland_state.update_window_frame_extents(window);

            let fits_hints = if matches!(layout, WindowLayout::Tiled(_)) {
                let (min, max) = window.min_max_sizes();
                geometry.size.w >= min.w
                    && geometry.size.h >= min.h
                    && (max.w == 0 || geometry.size.w <= max.w)
                    && (max.h == 0 || geometry.size.h <= max.h)
            } else {
                true
            };

            if fits_hints {
                window.props().anchored_output = Some(output.downgrade());

                let xdg_states = layout.as_xdg_toplevel_states();

                match window.0.underlying_surface() {
                    WindowSurface::Wayland(surface) => {
                        surface.with_pending_state(|state| {
                            remove_all_layout_states(state);
                            for s in xdg_states {
                                state.states.set(*s);
                            }
                            state.size = Some(geometry.size);
                            state.bounds = Some(geometry.size);
                        });
                        if surface.is_initial_configure_sent() {
                            surface.send_pending_configure();
                        }
                    }

                    #[cfg(feature = "xwayland")]
                    WindowSurface::X11(surface) => {
                        let _ = surface.set_maximized(matches!(layout, WindowLayout::Maximized(_)));
                        let _ = surface.configure(window.x11_client_rect(geometry));
                    }
                }

                if !window.minimized() {
                    self.relocate_window(window, geometry.loc);
                }

                Some(())
            } else {
                None
            }
        } else {
            None
        }
    }

    pub(in crate::core) fn toggle_window_tiled(&mut self, window: &WindowElement, mode: TileMode) {
        if window.tile_mode().is_some_and(|tile_mode| tile_mode == mode) {
            self.set_window_untiled(window, None);
        } else {
            self.set_window_tiled(window, mode, None);
        }
    }

    pub(in crate::core) fn set_window_untiled(&mut self, window: &WindowElement, new_location: Option<Point<i32, Logical>>) {
        if window.tile_mode().is_some() {
            self.exit_anchored_layout(window, new_location);
        }
    }

    pub(in crate::core) fn set_window_shaded(&mut self, window: &WindowElement, is_shaded: bool) {
        if window.capabilities().contains(WindowCapabilities::SHADE) || !is_shaded {
            let mut props = window.props();
            let changed = if props.is_shaded != is_shaded {
                props.is_shaded = is_shaded;
                if let Some(mut decorations) = window.decorations_mut() {
                    decorations.update(DecorationInput::Shaded(is_shaded));
                }
                #[cfg(feature = "xwayland")]
                self.core.xwayland_state.update_window_frame_extents(window);

                true
            } else {
                false
            };
            drop(props);

            if changed {
                #[cfg(feature = "xwayland")]
                if let WindowSurface::X11(x11_surface) = window.0.underlying_surface() {
                    let _ = x11_surface.set_shaded(is_shaded);
                }

                self.core.toplevel_changed(
                    window,
                    ToplevelChangedInput {
                        state: Some(window.state()),
                        ..Default::default()
                    },
                );

                self.core.queue_window_session_sync(window);
            }
        }
    }

    fn set_window_pinned_internal(&mut self, window: &WindowElement, is_pinned: bool) {
        let cur_is_pinned = window.props().workspace_loc == WorkspaceLocation::All;
        if cur_is_pinned != is_pinned {
            let (new_ws_loc, new_ws_id) = if is_pinned {
                (WorkspaceLocation::All, None)
            } else {
                let idx = self.core.workspace_manager.active_workspace_index();
                let id = self.core.workspace_manager.active_workspace().id().to_string();
                (WorkspaceLocation::Single(idx), Some(id))
            };

            if is_pinned {
                let workspace_count = self.core.workspace_manager.workspaces().len() as u32;
                self.unfullscreen_conflicting_windows(window, 0..workspace_count);
            }
            self.core.workspace_manager.set_window_workspace_num(window, new_ws_loc);
            self.core.set_pointer_focus_dirty();

            if let Some(mut window_decorations) = window.decorations_mut() {
                window_decorations.update(DecorationInput::Pinned(is_pinned));
            }

            #[cfg(feature = "xwayland")]
            self.core.xwayland_state.update_window_workspace_location(window);

            self.core.toplevel_changed(
                window,
                ToplevelChangedInput {
                    state: Some(window.state()),
                    workspace_id: Some(new_ws_id),
                    ..Default::default()
                },
            );

            #[cfg(feature = "xwayland")]
            self.x11_update_window_stacking_order();

            self.core.update_window_stacking_serial(window);
            self.core.queue_window_session_sync(window);
        }
    }

    pub(in crate::core) fn set_window_pinned(&mut self, window: &WindowElement, is_pinned: bool) {
        // A whole tree lives on the same workspace, so it is the root that decides whether it may
        // be pinned: a child that could not be pinned on its own still has to follow its parent.
        let root = window.root_ancestor();

        if root.capabilities().contains(WindowCapabilities::PIN) || !is_pinned {
            // Do a breadth-first traversal, (un)pinning each window as we go down the tree.
            let mut queue = VecDeque::new();
            queue.push_back(root);
            while let Some(child) = queue.pop_front() {
                self.set_window_pinned_internal(&child, is_pinned);
                for child in child.children() {
                    queue.push_back(child);
                }
            }
        }
    }

    // Returns if the layer changed
    fn set_window_stacking_layer_internal(&mut self, window: &WindowElement, layer: WindowStackingLayer) -> bool {
        let old_layer = window.stacking_layer();

        if layer != old_layer {
            self.core.workspace_manager.set_window_stacking_layer(window, layer);
            self.core.set_pointer_focus_dirty();

            self.core.update_window_stacking_serial(window);
            self.core.queue_window_session_sync(window);

            #[cfg(feature = "xwayland")]
            if let WindowSurface::X11(surface) = window.0.underlying_surface() {
                let _ = surface.set_below(matches!(
                    layer,
                    WindowStackingLayer::AlwaysOnBottom | WindowStackingLayer::Background
                ));
                let _ = surface.set_above(layer >= WindowStackingLayer::AlwaysOnTop);
                self.x11_update_window_stacking_order();
            }

            if matches!(layer, WindowStackingLayer::AlwaysOnTop | WindowStackingLayer::AlwaysOnBottom)
                || (layer == WindowStackingLayer::Normal
                    && matches!(old_layer, WindowStackingLayer::AlwaysOnTop | WindowStackingLayer::AlwaysOnBottom))
            {
                self.core.toplevel_changed(
                    window,
                    ToplevelChangedInput {
                        state: Some(window.state()),
                        ..Default::default()
                    },
                );
            }

            true
        } else {
            false
        }
    }

    // A raise normalizes the whole tree onto its root's layer, so the layer belongs to the tree
    // rather than to one window: setting it on a child alone would be undone by the next raise.
    pub(in crate::core) fn set_window_stacking_layer(&mut self, window: &WindowElement, layer: WindowStackingLayer) {
        // Since the layer belongs to the tree, it is the root that decides whether it may change:
        // a child that could not be raised on its own still has to follow its parent.
        let root = window.root_ancestor();

        let capabilities = root.capabilities();
        if (layer == WindowStackingLayer::AlwaysOnTop && capabilities.contains(WindowCapabilities::ABOVE))
            || (layer == WindowStackingLayer::AlwaysOnBottom && capabilities.contains(WindowCapabilities::BELOW))
            || !matches!(layer, WindowStackingLayer::AlwaysOnTop | WindowStackingLayer::AlwaysOnBottom)
        {
            let mut layer_changed = false;

            let mut queue = VecDeque::new();
            queue.push_back(root.clone());
            while let Some(descendant) = queue.pop_front() {
                layer_changed |= self.set_window_stacking_layer_internal(&descendant, layer);
                queue.extend(descendant.children());
            }

            if layer_changed {
                // Moving a window to another layer raises it within that layer, so the tree has to be
                // re-ordered afterwards or it ends up stacked in the order it happened to be walked in.
                self.raise_window_tree(&root, SERIAL_COUNTER.next_serial(), None);
            }
        }
    }

    pub(in crate::core) fn set_window_always_on_top(&mut self, window: &WindowElement) {
        self.set_window_stacking_layer(window, WindowStackingLayer::AlwaysOnTop);
    }

    pub(in crate::core) fn set_window_always_on_bottom(&mut self, window: &WindowElement) {
        self.set_window_stacking_layer(window, WindowStackingLayer::AlwaysOnBottom);
    }

    pub(in crate::core) fn set_window_normal_stacking(&mut self, window: &WindowElement) {
        self.set_window_stacking_layer(window, WindowStackingLayer::Normal);
    }

    fn should_allow_fullscreen(&mut self, window: &WindowElement, output: &Output) -> bool {
        let should_allow_for_grab_window = |grab_window: &WindowElement| {
            if self.core.workspace_manager.outputs_for_window(grab_window).contains(output) {
                let allow_fullscreen = grab_window.is_above_fullscreen() || grab_window.same_client_as(window);
                let dismiss_grab = !grab_window.is_above_fullscreen();
                (allow_fullscreen, dismiss_grab)
            } else {
                (true, false)
            }
        };

        self.core.grab_state.active_popup_grab_mut().is_none_or(|grab| {
            let (allow_fullscreen, dismiss_grab) = match &grab.keyboard_grab_start_data().focus {
                None => (true, true),
                Some(KeyboardFocusTarget::Window(grab_window)) => self
                    .core
                    .workspace_manager
                    .find_window(|elem| elem.0 == *grab_window)
                    .as_ref()
                    .map(should_allow_for_grab_window)
                    .unwrap_or((true, true)),
                Some(KeyboardFocusTarget::LayerSurface(layer_surface)) => {
                    if layer_map_for_output(output)
                        .layers()
                        .any(|a_layer_surface| a_layer_surface == layer_surface)
                    {
                        let allow_fullscreen = layer_surface.is_above_fullscreen()
                            || window
                                .0
                                .wl_surface()
                                .is_some_and(|surface| layer_surface.same_client_as(&surface.id()));
                        let dismiss_grab = !layer_surface.is_above_fullscreen();
                        (allow_fullscreen, dismiss_grab)
                    } else {
                        (true, false)
                    }
                }
                Some(KeyboardFocusTarget::Popup(popup)) => find_popup_root_surface(popup)
                    .ok()
                    .and_then(|root| {
                        self.core
                            .workspace_manager
                            .find_window(|elem| elem.0.wl_surface().is_some_and(|surface| surface.as_ref() == &root))
                            .as_ref()
                            .map(should_allow_for_grab_window)
                    })
                    .unwrap_or((true, true)),
                Some(KeyboardFocusTarget::LockSurface(_)) => (true, false),
            };

            if allow_fullscreen && dismiss_grab {
                grab.ungrab(PopupUngrabStrategy::All);
            }

            allow_fullscreen
        })
    }

    pub(in crate::core) fn set_window_fullscreen(&mut self, window: &WindowElement, output: Option<Output>) {
        if window.capabilities().contains(WindowCapabilities::FULLSCREEN) {
            let current_geometry = self.core.workspace_manager.window_geometry(window).filter(|geom| !geom.is_empty());
            let record_fullscreen = || {
                let mut props = window.props();
                if !props.is_fullscreened {
                    props.pre_fullscreen_layout = Some(props.window_layout);
                    props.window_layout = WindowLayout::Normal;
                    props.anchored_output = None;
                    if props.saved_geom.is_none() {
                        props.saved_geom = current_geometry;
                    }
                }
            };

            let workspace = self.core.workspace_manager.active_workspace_mut();
            let output_and_geometry = output
                .or_else(|| workspace.outputs_for_window(window).into_iter().next())
                .or_else(|| self.core.workspace_manager.outputs().next().cloned())
                .and_then(|output| self.core.workspace_manager.output_geometry(&output).map(|geom| (output, geom)));

            if let Some((output, output_geom)) = output_and_geometry
                && self.should_allow_fullscreen(window, &output)
            {
                self.set_window_shaded(window, false);

                let (fullscreened, old_fullscreen_windows) = match window.0.underlying_surface() {
                    WindowSurface::Wayland(surface) => {
                        let (fullscreened, old_fullscreen_window) =
                            if let Ok(client) = self.core.display_handle.get_client(surface.wl_surface().id()) {
                                let wl_output = output.client_outputs(&client).last();

                                record_fullscreen();
                                self.disable_decorations_for_window(window);

                                surface.with_pending_state(|state| {
                                    state.states.set(xdg_toplevel::State::Fullscreen);
                                    state.size = Some(output_geom.size);
                                    state.fullscreen_output = wl_output;
                                });
                                tracing::trace!("Fullscreening: {:?}", window);
                                (true, self.core.workspace_manager.set_window_fullscreen(window, &output))
                            } else {
                                (false, vec![])
                            };

                        // The protocol demands us to always reply with a configure,
                        // regardless of we fulfilled the request or not
                        if surface.is_initial_configure_sent() {
                            surface.send_configure();
                        }

                        (fullscreened, old_fullscreen_window)
                    }

                    #[cfg(feature = "xwayland")]
                    WindowSurface::X11(surface) => {
                        record_fullscreen();
                        self.disable_decorations_for_window(window);
                        let _ = surface.set_fullscreen(true);
                        let _ = surface.configure(window.x11_client_rect(output_geom));
                        tracing::trace!("Fullscreening: {:?}", window);
                        (true, self.core.workspace_manager.set_window_fullscreen(window, &output))
                    }
                };

                self.backend.reset_buffers(&output);

                for old_fullscreen_window in old_fullscreen_windows {
                    self.set_window_unfullscreen(&old_fullscreen_window);
                }

                if fullscreened {
                    window.props().is_fullscreened = true;

                    if let WindowSurface::Wayland(_) = window.0.underlying_surface() {
                        self.recenter_fullscreen_window(window);
                    }

                    self.update_window_capabilities(window);
                    self.core.toplevel_changed(
                        window,
                        ToplevelChangedInput {
                            state: Some(window.state()),
                            ..Default::default()
                        },
                    );
                }

                self.core.queue_window_session_sync(window);
            } else if let Some(surface) = window.0.toplevel() {
                surface.with_pending_state(|state| state.states.unset(xdg_toplevel::State::Fullscreen));
                send_unfulfilled_configure(surface);
            }
        } else if let Some(surface) = window.0.toplevel() {
            send_unfulfilled_configure(surface);
        }
    }

    pub(in crate::core) fn set_window_unfullscreen(&mut self, window: &WindowElement) {
        if window.fullscreened() {
            let pre_fullscreen_layout = {
                let mut props = window.props();
                props.is_fullscreened = false;
                props.pre_fullscreen_layout.take()
            };

            for output in self.core.workspace_manager.set_window_unfullscreen(window) {
                self.backend.reset_buffers(&output);
            }

            match window.0.underlying_surface() {
                WindowSurface::Wayland(surface) => {
                    surface.with_pending_state(|state| {
                        state.states.unset(xdg_toplevel::State::Fullscreen);
                        state.fullscreen_output = None;
                    });
                }

                #[cfg(feature = "xwayland")]
                WindowSurface::X11(surface) => {
                    let _ = surface.set_fullscreen(false);
                }
            }

            self.update_window_capabilities(window);

            if window.wants_decorations() {
                self.enable_decorations_for_window(window);
            } else {
                self.disable_decorations_for_window(window);
            }

            if let Some(layout @ (WindowLayout::Maximized(_) | WindowLayout::Tiled(_))) = pre_fullscreen_layout {
                self.enter_anchored_layout(window, layout, None);
            } else {
                let saved_geom = {
                    let mut props = window.props();
                    props.saved_geom.take()
                };
                let content_size = saved_geom.map(|mut geom| {
                    let extents = window.decorations().map(|decorations| decorations.decorations_extents());
                    geom.size.w = (geom.size.w - extents.map(|e| e.left + e.right).unwrap_or(0)).max(1);
                    geom.size.h = (geom.size.h - extents.map(|e| e.top + e.bottom).unwrap_or(0)).max(1);
                    geom
                });

                match window.0.underlying_surface() {
                    WindowSurface::Wayland(surface) => {
                        surface.with_pending_state(|state| {
                            state.size = content_size.map(|geom| geom.size);
                        });

                        send_unfulfilled_configure(surface);
                    }

                    #[cfg(feature = "xwayland")]
                    WindowSurface::X11(surface) => {
                        if let Some(content_size) = content_size {
                            let _ = surface.configure(window.x11_client_rect(content_size));
                        } else if let Some(workspace) = self.core.workspace_manager.workspace_for_window_mut(window) {
                            let _ = surface.configure(workspace.window_bbox(window));
                        }
                    }
                }

                if let Some(saved_geom) = saved_geom {
                    self.relocate_window(window, saved_geom.loc);
                }
            }

            self.core.queue_window_session_sync(window);
            self.core.toplevel_changed(
                window,
                ToplevelChangedInput {
                    state: Some(window.state()),
                    ..Default::default()
                },
            );
        }
    }

    fn raise_window_internal(&mut self, window: &WindowElement, root_stacking: WindowStackingLayer, serial: Serial, activate: bool) {
        self.set_window_stacking_layer_internal(window, root_stacking);

        let active_ws_num = self.core.workspace_manager.active_workspace_index();
        let workspace_and_index = if !window.pinned() {
            self.core.workspace_manager.workspace_for_window_with_index_mut(window)
        } else {
            Some((active_ws_num, self.core.workspace_manager.active_workspace_mut()))
        };

        if let Some((ws_num, workspace)) = workspace_and_index {
            workspace.raise_window(window, activate);
            if ws_num == active_ws_num && activate {
                self.focus_window(window, serial, None);
            }
        }

        #[cfg(feature = "xwayland")]
        self.x11_update_window_stacking_order();

        if self.core.workspace_manager.workspace_for_window(window).is_some() && self.core.update_window_stacking_serial(window) {
            self.core.queue_window_session_sync(window);
        }
    }

    fn group_transients_for(&mut self, window: &WindowElement) -> Vec<WindowElement> {
        self.core
            .workspace_manager
            .workspace_for_window(window)
            .map(|workspace| {
                workspace
                    .visible_windows()
                    .filter(|other| *other != window && other.is_group_transient() && other.same_application_as(window))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    // Depth-first from `root`, so each window lands above its parent and a subtree stays contiguous
    // instead of interleaving with its siblings'.  The branch holding `activate_target` is visited
    // last at every level, which puts it above its siblings rather than leaving whichever was
    // created most recently on top.
    fn raise_window_tree(&mut self, root: &WindowElement, serial: Serial, activate_target: Option<&WindowElement>) {
        let root_stacking = root.stacking_layer();
        let ancestry = activate_target
            .map(|window| window.ancestry().collect::<Vec<_>>())
            .unwrap_or_default();

        let mut stack = vec![root.clone()];
        while let Some(child) = stack.pop() {
            self.raise_window_internal(&child, root_stacking, serial, activate_target == Some(&child));

            let mut children = child.children();
            if let Some(index) = children.iter().position(|child| ancestry.contains(child)) {
                let on_path = children.remove(index);
                children.push(on_path);
            }
            // A modal belongs on top of its siblings no matter which of them is being raised.
            children.sort_by_key(|child| child.modal());
            stack.extend(children.into_iter().rev());
        }
    }

    pub(in crate::core) fn raise_window(&mut self, window: &WindowElement, serial: Serial, activate: bool) {
        // Raising still covers the whole tree, but the modal is what ends up activated and on top
        // of its siblings.
        let window = &window.modal_blocker().unwrap_or_else(|| window.clone());

        let previously_active = self.active_window();

        self.raise_window_tree(&window.root_ancestor(), serial, activate.then_some(window));

        // A group transient sits above the whole application, so raising any of the application's
        // other windows has to carry them along or they would end up buried.
        if !window.is_group_transient() {
            for transient in self.group_transients_for(window) {
                self.raise_window_tree(&transient, serial, None);
            }
        }

        self.core.set_pointer_focus_dirty();

        self.notify_active_window_change(previously_active);
    }

    fn lower_window_internal(&mut self, window: &WindowElement, below: Option<&WindowElement>) {
        if let Some(workspace) = if !window.pinned() {
            self.core.workspace_manager.workspace_for_window_mut(window)
        } else {
            Some(self.core.workspace_manager.active_workspace_mut())
        } {
            if let Some(below) = below {
                workspace.lower_window_below(window, below);
            } else {
                workspace.lower_window(window);
            }
        }
    }

    pub(in crate::core) fn lower_window(&mut self, window: &WindowElement, serial: Serial, below: Option<WindowElement>) {
        let previously_active = self.active_window();

        let mut windows = Vec::new();
        let mut queue = VecDeque::new();
        queue.push_back(window.root_ancestor());
        while let Some(child) = queue.pop_front() {
            for grandchild in child.children() {
                queue.push_back(grandchild);
            }
            windows.push(child);
        }

        // With no reference window each one is dropped to the bottom of the stack, so whichever
        // moves last ends up lowest and the tree has to be walked leaves-first to leave the root
        // underneath its children.  A reference window instead slots each one directly beneath it,
        // so whichever moves last ends up highest, and the same ordering needs the opposite walk.
        if below.is_none() {
            windows.reverse();
        }

        let mut serials_changed = false;
        let was_active = windows.into_iter().fold(false, |was_active_accum, child| {
            let was_active = child.active();
            self.lower_window_internal(&child, below.as_ref());
            serials_changed |= self.core.update_window_stacking_serial(&child);
            was_active_accum | was_active
        });

        let active_ws_num = self.core.workspace_manager.active_workspace_index();
        let workspace_and_index = if !window.pinned() {
            self.core.workspace_manager.workspace_for_window_with_index_mut(window)
        } else {
            Some((active_ws_num, self.core.workspace_manager.active_workspace_mut()))
        };

        if let Some((ws_num, workspace)) = workspace_and_index
            && was_active
        {
            // Next activate and give focus to the now-top window in the stack.
            if let Some(new_focus) = workspace.topmost_focusable_window().cloned() {
                workspace.raise_window(&new_focus, true);
                serials_changed |= self.core.update_window_stacking_serial(&new_focus);
                if ws_num == active_ws_num {
                    self.focus_window(&new_focus, serial, None);
                }
            }
        }

        #[cfg(feature = "xwayland")]
        self.x11_update_window_stacking_order();

        self.core.set_pointer_focus_dirty();

        self.notify_active_window_change(previously_active);

        if serials_changed {
            self.core.queue_window_session_sync(window);
        }
    }

    fn notify_workspace_changed(&mut self, window: &WindowElement, new_ws_num: Option<u32>) {
        if let Some(new_ws_num) = new_ws_num
            && let Some(workspace_id) = self
                .core
                .workspace_manager
                .workspaces()
                .get(new_ws_num as usize)
                .map(|workspace| workspace.id().to_string())
        {
            self.core.set_pointer_focus_dirty();
            self.core.update_window_stacking_serial(window);
            self.core.queue_window_session_sync(window);
            self.core.toplevel_changed(
                window,
                ToplevelChangedInput {
                    state: Some(window.state()),
                    workspace_id: Some(Some(workspace_id)),
                    ..Default::default()
                },
            );
        }
    }

    fn move_window_to_workspace(&mut self, window: &WindowElement, target: WorkspaceMove) -> Option<u32> {
        let old_index = self
            .core
            .workspace_manager
            .workspace_for_window_with_index(window)
            .map(|(index, _)| index);
        let new_index = self.core.workspace_manager.destination_index_for_window_move(window, target);

        if let (Some(old_index), Some(new_index)) = (old_index, new_index)
            && old_index != new_index
        {
            self.unfullscreen_conflicting_windows(window, [new_index]);
            let new_ws_num = self
                .core
                .workspace_manager
                .move_window_by_index(window, old_index, new_index)
                .then_some(new_index);
            self.notify_workspace_changed(window, new_ws_num);

            #[cfg(feature = "xwayland")]
            if new_ws_num.is_some() {
                self.core.xwayland_state.update_window_workspace_location(window);
                self.x11_update_window_stacking_order();
            }

            new_ws_num
        } else {
            None
        }
    }

    fn unfullscreen_conflicting_windows(&mut self, window: &WindowElement, workspace_indices: impl IntoIterator<Item = u32>) {
        if window.fullscreened() {
            let fullscreen_outputs = self.core.workspace_manager.fullscreen_outputs_for_window(window);
            let conflicting = workspace_indices
                .into_iter()
                .filter_map(|index| self.core.workspace_manager.workspaces().get(index as usize))
                .flat_map(|workspace| {
                    fullscreen_outputs
                        .iter()
                        .filter_map(|output| workspace.fullscreen_window_for_output(output))
                })
                .filter(|existing| existing != window)
                .collect::<Vec<_>>();

            for existing in conflicting {
                self.set_window_unfullscreen(&existing);
            }
        }
    }

    pub(in crate::core) fn move_window_to_workspace_in_direction(&mut self, window: &WindowElement, direction: Direction) -> Option<u32> {
        self.move_window_to_workspace(
            window,
            WorkspaceMove::Direction {
                direction,
                wrap: self.core.config.wrap_layout(),
            },
        )
    }

    pub(in crate::core) fn move_window_to_workspace_index(&mut self, window: &WindowElement, new_index: u32) -> bool {
        self.move_window_to_workspace(window, WorkspaceMove::Index(new_index)).is_some()
    }

    pub(in crate::core) fn move_window_to_workspace_old_new_index(
        &mut self,
        window: &WindowElement,
        old_index: u32,
        new_index: u32,
    ) -> bool {
        old_index != new_index && self.move_window_to_workspace(window, WorkspaceMove::Index(new_index)).is_some()
    }

    pub(in crate::core) fn move_window_to_previous_workspace(&mut self, window: &WindowElement) -> Option<u32> {
        self.move_window_to_workspace(
            window,
            WorkspaceMove::Previous {
                wrap: self.core.config.wrap_layout(),
            },
        )
    }

    pub(in crate::core) fn move_window_to_next_workspace(&mut self, window: &WindowElement) -> Option<u32> {
        self.move_window_to_workspace(
            window,
            WorkspaceMove::Next {
                wrap: self.core.config.wrap_layout(),
            },
        )
    }

    pub(in crate::core) fn move_window_to_output(&mut self, window: &WindowElement, new_output: Output) {
        if let Some(current_output_and_rect) = self.output_and_rect_for_window(window)
            && let Some(new_output_rect) = new_output.geometry()
        {
            let OutputAndRect {
                output: current_output,
                rect: current_output_rect,
            } = current_output_and_rect;
            let current_zone_rect = self.output_window_area(&current_output, current_output_rect);
            let new_zone_rect = self.output_window_area(&new_output, new_output_rect);
            let outputs_before = self.core.workspace_manager.surface_outputs_for_window(window);

            let moved = if window.minimized() {
                self.core
                    .workspace_manager
                    .translate_minimized_window(window, new_zone_rect.loc - current_zone_rect.loc);
                self.core.queue_window_session_sync(window);
                true
            } else if let Some(current_window_loc) = self.core.workspace_manager.window_location(window) {
                let offset_in_current_output = current_window_loc - current_zone_rect.loc;
                let new_location = new_zone_rect.loc + offset_in_current_output;
                self.relocate_window(window, new_location);

                let layout = window.current_layout();
                if layout != WindowLayout::Normal {
                    self.apply_anchored_layout(window, layout, &new_output, new_output_rect);
                }
                true
            } else {
                false
            };

            if moved {
                let outputs_after = self.core.workspace_manager.surface_outputs_for_window(window);
                let outputs_added = outputs_after
                    .iter()
                    .filter(|output| !outputs_before.contains(output))
                    .cloned()
                    .collect();
                let outputs_removed = outputs_before
                    .iter()
                    .filter(|output| !outputs_after.contains(output))
                    .cloned()
                    .collect();
                self.core.set_pointer_focus_dirty();
                self.core.queue_window_session_sync(window);
                self.core.toplevel_changed(
                    window,
                    ToplevelChangedInput {
                        state: Some(window.state()),
                        outputs_added,
                        outputs_removed,
                        ..Default::default()
                    },
                );
            }
        }
    }

    pub(in crate::core) fn move_window_to_output_in_direction(&mut self, window: &WindowElement, direction: Direction) {
        if let Some(current_output_and_rect) = self.output_and_rect_for_window(window)
            && let outputs_and_rects = self.outputs_and_rects()
            && let Some(OutputAndRect { output: new_output, .. }) =
                adjacent_monitor_in_direction(&outputs_and_rects, &current_output_and_rect, direction)
        {
            self.move_window_to_output(window, new_output);
        }
    }

    pub(in crate::core) fn set_window_parent(&mut self, window: &WindowElement, parent: Option<WindowElement>) {
        let previously_active = self.active_window();
        let old_parent = window.parent();
        if window.set_parent(parent.clone()) {
            if let Some(old_parent) = old_parent {
                old_parent.remove_child(window);
            }

            if let Some(parent) = &parent {
                parent.add_child(window.clone());
            }
        }

        if let Some(parent) = parent {
            // Windows are only stacked relative to each other within a layer, so the new child has
            // to join its parent's before it can be raised above it.
            self.set_window_stacking_layer(window, parent.root_ancestor().stacking_layer());

            let workspace_loc = parent.props().workspace_loc;
            match workspace_loc {
                WorkspaceLocation::Single(num) => {
                    self.set_window_pinned(window, false);

                    if let Some(workspace) = self.core.workspace_manager.workspaces_mut().get_mut(num as usize)
                        && workspace.window_location(window).is_some()
                    {
                        let activate = workspace.active_window().is_some_and(|active| active == &parent);
                        workspace.raise_window_above(window, &parent, activate);
                    }
                }

                WorkspaceLocation::All => {
                    self.set_window_pinned(window, true);

                    for workspace in self.core.workspace_manager.workspaces_mut() {
                        if workspace.window_location(window).is_some() {
                            let activate = workspace.active_window().is_some_and(|active| active == &parent);
                            workspace.raise_window_above(window, &parent, activate);
                        }
                    }
                }
            }
        }

        self.notify_active_window_change(previously_active);
        self.update_window_capabilities(window);

        let parent = Some(window.parent().and_then(|parent| self.core.toplevel_id_for_window(&parent)));
        self.core.toplevel_changed(
            window,
            ToplevelChangedInput {
                state: Some(window.state()),
                parent,
                ..Default::default()
            },
        );

        #[cfg(feature = "xwayland")]
        self.x11_update_window_stacking_order();
    }
}

fn is_show_desktop_eligible(window: &WindowElement) -> bool {
    { !window.props().flags }.contains(WindowFlags::NO_CYCLE)
        && match window.0.underlying_surface() {
            WindowSurface::Wayland(_) => true,
            #[cfg(feature = "xwayland")]
            WindowSurface::X11(surface) => {
                use smithay::xwayland::xwm::WmWindowType;

                !surface.is_override_redirect()
                    && !surface.is_skip_taskbar()
                    && surface.window_type().is_none_or(|wmtype| {
                        !matches!(
                            wmtype,
                            WmWindowType::Combo
                                | WmWindowType::Desktop
                                | WmWindowType::Dnd
                                | WmWindowType::Dock
                                | WmWindowType::DropdownMenu
                                | WmWindowType::Menu
                                | WmWindowType::Notification
                                | WmWindowType::PopupMenu
                                | WmWindowType::Splash
                                | WmWindowType::Toolbar
                                | WmWindowType::Tooltip
                                | WmWindowType::Utility
                        )
                    })
            }
        }
}
