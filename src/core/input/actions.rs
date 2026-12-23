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
//
// Portions of this file are based on "anvil", an example compositor
// based on the smithay crate, and are licensed under the MIT license
// with the following terms:
//
// Copyright (C) Victor Berger <victor.berger@m4x.org>
// Copyright (C) Drakulix (Victoria Brekenfeld)
//
// Permission is hereby granted, free of charge, to any person obtaining a
// copy of this software and associated documentation files (the "Software"),
// to deal in the Software without restriction, including without limitation
// the rights to use, copy, modify, merge, publish, distribute, sublicense,
// and/or sell copies of the Software, and to permit persons to whom the
// Software is furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in
// all copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
// FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER

use std::process::Command;

use smithay::utils::Serial;
use tracing::{error, info};

use crate::{
    backend::Backend,
    core::{
        config::{SwitchWorkspace, WmShortcutAction},
        cycle::SwitchScope,
        focus::KeyboardFocusTarget,
        handlers::xfwl4_compositor_ui::ActionLocation,
        input::KeyAction,
        shell::{GrabTrigger, ResizeEdge},
        state::{Xfwl4Core, Xfwl4State},
    },
};

impl<BackendData: Backend> Xfwl4State<BackendData> {
    pub(in crate::core) fn process_common_key_action(&mut self, action: KeyAction, serial: Serial) {
        let focused_window = || {
            self.core.current_keyboard_focus().and_then(|focus| match focus {
                KeyboardFocusTarget::Window(w) => self.core.workspace_manager.active_workspace().find_window(|elem| elem.0 == w),
                _ => None,
            })
        };

        match action {
            KeyAction::None => (),

            KeyAction::Quit => {
                info!("Quitting.");
                self.shutdown();
            }

            KeyAction::VtSwitch(num) => {
                self.backend.switch_vt(num);
            }

            KeyAction::Run(argv0, args) => {
                info!("Starting program: {}", argv0.display());
                let activation_token = self.core.create_compositor_activation_token().to_owned();
                if let Err(err) = self.spawn_subprocess(
                    Command::new(&argv0)
                        .args(args)
                        .env("DESKTOP_STARTUP_ID", activation_token.as_str())
                        .env("XDG_ACTIVATION_TOKEN", activation_token.as_str()),
                ) {
                    error!("Failed to start program {}: {err}", argv0.display());
                }
            }

            KeyAction::WmAction(WmShortcutAction::PopupMenu) => {
                if let Some(window) = focused_window() {
                    let seat = self.core.seat.clone();
                    let pointer_location = self.core.pointer.current_location().to_i32_round();
                    self.pop_up_window_menu(&window, &seat, serial, ActionLocation::Absolute(pointer_location));
                }
            }

            KeyAction::WmAction(WmShortcutAction::CloseWindow) => {
                if let Some(window) = focused_window() {
                    self.close_window(&window);
                } else if self.core.current_keyboard_focus().is_none() || self.core.focused_layer_surface_allows_logout() {
                    // Nothing at all is focused (not even layer-shell or popup surfaces), so
                    // consider that as "on the desktop" and trigger xfce4-session's logout dialog.
                    self.core.request_logout();
                }
            }

            KeyAction::WmAction(WmShortcutAction::MaximizeWindow(fill_mode)) => {
                if let Some(window) = focused_window() {
                    if !window.maximized_with_fill(fill_mode) {
                        self.set_window_maximized(&window, fill_mode, None);
                    } else {
                        self.set_window_unmaximized(&window, None);
                    }
                }
            }

            KeyAction::WmAction(WmShortcutAction::FillWindow(fill_mode)) => {
                if let Some(window) = focused_window() {
                    self.fill_window(&window, fill_mode);
                }
            }

            KeyAction::WmAction(WmShortcutAction::TileWindow(mode)) => {
                if let Some(window) = focused_window() {
                    self.toggle_window_tiled(&window, mode);
                }
            }

            KeyAction::WmAction(WmShortcutAction::ShadeWindow) => {
                if let Some(window) = focused_window() {
                    self.set_window_shaded(&window, !window.shaded());
                }
            }

            KeyAction::WmAction(WmShortcutAction::PinWindow) => {
                if let Some(window) = focused_window() {
                    self.set_window_pinned(&window, !window.pinned());
                }
            }

            KeyAction::WmAction(WmShortcutAction::ToggleFullscreen) => {
                if let Some(window) = focused_window() {
                    let is_fullscreen = window.fullscreened();
                    if is_fullscreen {
                        self.set_window_unfullscreen(&window);
                    } else {
                        self.set_window_fullscreen(&window, None);
                    }
                }
            }

            KeyAction::WmAction(WmShortcutAction::HideWindow) => {
                if let Some(window) = focused_window() {
                    self.set_window_minimized(&window);
                }
            }

            KeyAction::WmAction(WmShortcutAction::Move) => {
                if let Some(window) = focused_window() {
                    let seat = self.core.seat.clone();
                    self.start_window_move(window, seat, serial, GrabTrigger::Keyboard);
                }
            }

            KeyAction::WmAction(WmShortcutAction::Resize) => {
                if let Some(window) = focused_window() {
                    let seat = self.core.seat.clone();
                    self.start_window_resize(window, seat, serial, ResizeEdge::BOTTOM_RIGHT, GrabTrigger::Keyboard);
                }
            }

            KeyAction::WmAction(WmShortcutAction::ToggleAbove) => {
                if let Some(window) = focused_window() {
                    if window.always_on_top() {
                        self.set_window_normal_stacking(&window);
                    } else {
                        self.set_window_always_on_top(&window);
                    }
                }
            }

            KeyAction::WmAction(WmShortcutAction::LowerWindow) => {
                if let Some(window) = focused_window() {
                    self.lower_window(&window, serial, None);
                }
            }

            KeyAction::WmAction(WmShortcutAction::RaiseWindow) => {
                if let Some(window) = focused_window() {
                    self.raise_window(&window, serial, true);
                }
            }

            KeyAction::WmAction(WmShortcutAction::RaiseLowerWindow) => {
                if let Some(window) = focused_window() {
                    let workspace = self.core.workspace_manager.active_workspace_mut();
                    let is_top = workspace.visible_windows().last().is_some_and(|last| last == &window);
                    if is_top {
                        self.lower_window(&window, serial, None);
                    } else {
                        self.raise_window(&window, serial, true);
                    }
                }
            }

            KeyAction::WmAction(WmShortcutAction::NavigateToWorkspace(SwitchWorkspace::Direction(direction))) => {
                if let Some(index) = self
                    .core
                    .workspace_manager
                    .workspace_index_for_direction(direction, self.core.config.wrap_layout())
                {
                    self.set_active_workspace(index);
                }
            }
            KeyAction::WmAction(WmShortcutAction::NavigateToWorkspace(SwitchWorkspace::Next)) => {
                if let Some(index) = self.core.workspace_manager.next_workspace_index(self.core.config.wrap_cycle()) {
                    self.set_active_workspace(index);
                }
            }
            KeyAction::WmAction(WmShortcutAction::NavigateToWorkspace(SwitchWorkspace::Previous)) => {
                if let Some(index) = self.core.workspace_manager.prev_workspace_index(self.core.config.wrap_cycle()) {
                    self.set_active_workspace(index);
                }
            }
            KeyAction::WmAction(WmShortcutAction::NavigateToWorkspace(SwitchWorkspace::Number(num))) => self.toggle_active_workspace(num),
            KeyAction::WmAction(WmShortcutAction::AddWorkspace) => self.append_workspace(),
            KeyAction::WmAction(WmShortcutAction::AddAdjacentWorkspace) => {
                let cur_num = self.core.workspace_manager.active_workspace_index();
                self.insert_workspace(cur_num + 1);
            }
            KeyAction::WmAction(WmShortcutAction::DelWorkspace) => {
                let n_workspaces = self.core.workspace_manager.workspaces().len() as u32;
                self.remove_workspace(n_workspaces - 1);
            }
            KeyAction::WmAction(WmShortcutAction::DelActiveWorkspace) => {
                let cur_num = self.core.workspace_manager.active_workspace_index();
                self.remove_workspace(cur_num);
            }
            KeyAction::WmAction(WmShortcutAction::MoveWindowToWorkspace(SwitchWorkspace::Direction(direction))) => {
                if let Some(window) = focused_window()
                    && let Some(new_index) = self.move_window_to_workspace_in_direction(&window, direction)
                {
                    self.set_active_workspace(new_index);
                }
            }
            KeyAction::WmAction(WmShortcutAction::MoveWindowToWorkspace(SwitchWorkspace::Previous)) => {
                if let Some(window) = focused_window()
                    && let Some(new_index) = self.move_window_to_previous_workspace(&window)
                {
                    self.set_active_workspace(new_index);
                }
            }
            KeyAction::WmAction(WmShortcutAction::MoveWindowToWorkspace(SwitchWorkspace::Next)) => {
                if let Some(window) = focused_window()
                    && let Some(new_index) = self.move_window_to_next_workspace(&window)
                {
                    self.set_active_workspace(new_index);
                }
            }
            KeyAction::WmAction(WmShortcutAction::MoveWindowToWorkspace(SwitchWorkspace::Number(num))) => {
                if let Some(window) = focused_window()
                    && self.move_window_to_workspace_index(&window, num)
                {
                    self.set_active_workspace(num);
                }
            }

            KeyAction::WmAction(WmShortcutAction::MoveWindowToMonitor(direction)) => {
                if let Some(window) = focused_window() {
                    self.move_window_to_output_in_direction(&window, direction);
                }
            }

            KeyAction::WmAction(WmShortcutAction::CycleWindows) => self.create_tabwin(false),
            KeyAction::WmAction(WmShortcutAction::CycleReverseWindows) => self.create_tabwin(true),

            KeyAction::WmAction(WmShortcutAction::ShowDesktop) => self.toggle_show_desktop(),

            KeyAction::WmAction(WmShortcutAction::SwitchApplication) => {
                if let Some(window) = focused_window() {
                    self.switch_to_window(&window, SwitchScope::DifferentApplication);
                }
            }
            KeyAction::WmAction(WmShortcutAction::SwitchWindow) => {
                if let Some(window) = focused_window() {
                    self.switch_to_window(&window, SwitchScope::SameApplication);
                }
            }

            KeyAction::WmAction(
                WmShortcutAction::Cancel | WmShortcutAction::Up | WmShortcutAction::Down | WmShortcutAction::Left | WmShortcutAction::Right,
            ) => {
                // I'm pretty sure we should never get here, as up/down/left/right/cancel are
                // explicitly ignored by the keyboard shortcut handler.  These are only used in
                // special circumstances like tabwin navigation and keyboard-interactive
                // move/resize.
                tracing::debug!("Got {action:?}, which is unexpected here");
            }
        }
    }
}

impl<BackendData: Backend + 'static> Xfwl4Core<BackendData> {
    fn focused_layer_surface_allows_logout(&self) -> bool {
        const MATCHING_NAMESPACES: &[&str] = &["desktop", "desktop-icons", "xfce4-panel"];

        self.current_keyboard_focus().is_some_and(
            |focus| matches!(focus, KeyboardFocusTarget::LayerSurface(surface) if MATCHING_NAMESPACES.contains(&surface.namespace())),
        )
    }
}
