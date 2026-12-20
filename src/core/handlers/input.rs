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
// DEALINGS IN THE SOFTWARE.

use smithay::{
    backend::input::{Event, InputEvent, KeyboardKeyEvent, TabletToolDescriptor},
    desktop::{PopupKind, PopupManager, space::SpaceElement},
    input::{
        pointer::{CursorImageStatus, PointerHandle},
        tablet::{
            TabletSeatHandler,
            tool::{GrabStartData as TabletToolGrabStartData, TabletToolGrab},
        },
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point, Rectangle, SERIAL_COUNTER},
    wayland::{
        input_method::{InputMethodHandler, PopupSurface},
        keyboard_shortcuts_inhibit::{KeyboardShortcutsInhibitHandler, KeyboardShortcutsInhibitState, KeyboardShortcutsInhibitor},
        pointer_constraints::{ConstraintRemove, PointerConstraintsHandler, with_pointer_constraint},
        seat::WaylandFocus,
        text_input::TextInputActivation,
        virtual_keyboard::{VirtualKeyboardBackend, VirtualKeyboardDevice, VirtualKeyboardHandler, VirtualKeyboardSpecialEvent},
    },
};
use tracing::warn;

use crate::{
    backend::Backend,
    core::{focus::PointerFocusTarget, shell::TabletToolDownGrab, state::Xfwl4State},
};

impl<BackendData: Backend> TabletSeatHandler for Xfwl4State<BackendData> {
    type ToolFocus = PointerFocusTarget;

    fn tablet_tool_image(&mut self, _tool: &TabletToolDescriptor, image: CursorImageStatus) {
        // TODO: tablet tools should have their own cursors
        self.core.cursor_state.set_cursor_status(image);
    }

    fn down_grab(&mut self, start_data: TabletToolGrabStartData<Self>) -> impl TabletToolGrab<Self> {
        TabletToolDownGrab::new(start_data)
    }
}

impl<BackendData: Backend> InputMethodHandler for Xfwl4State<BackendData> {
    fn new_popup(&mut self, surface: PopupSurface) {
        if let Err(err) = self.core.shell_state.popup_manager_mut().track_popup(PopupKind::from(surface)) {
            warn!("Failed to track popup: {}", err);
        }
    }

    fn popup_repositioned(&mut self, _: PopupSurface) {}

    fn dismiss_popup(&mut self, surface: PopupSurface) {
        if let Some(parent) = surface.get_parent().map(|parent| parent.surface.clone()) {
            let _ = PopupManager::dismiss_popup(&parent, &PopupKind::from(surface));
        }
    }

    fn parent_geometry(&self, parent: &WlSurface) -> Rectangle<i32, smithay::utils::Logical> {
        self.window_for_surface(parent).map(|window| window.geometry()).unwrap_or_default()
    }
}

impl<BackendData: Backend> KeyboardShortcutsInhibitHandler for Xfwl4State<BackendData> {
    fn keyboard_shortcuts_inhibit_state(&mut self) -> &mut KeyboardShortcutsInhibitState {
        &mut self.core.protocol_delegates.keyboard_shortcuts_inhibit_state
    }

    fn new_inhibitor(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        // Just grant the wish for everyone
        inhibitor.activate();
    }
}

impl<BackendData: Backend> PointerConstraintsHandler for Xfwl4State<BackendData> {
    fn new_constraint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>) {
        // XXX region
        if let Some(current_focus) = pointer.current_focus()
            && current_focus.wl_surface().as_deref() == Some(surface)
        {
            with_pointer_constraint(surface, pointer, |constraint| {
                if let Some(constraint) = constraint {
                    constraint.activate();
                }
            });
        }
    }

    fn remove_constraint(&mut self, _surface: &WlSurface, pointer: &PointerHandle<Self>, constraint_remove: ConstraintRemove) {
        // A constraint broken by the pointer leaving the surface is not worth warping for: the
        // pointer is already somewhere else on purpose.
        let hint = if matches!(constraint_remove, ConstraintRemove::Destroyed(_))
            && let Some((hint_surface, hint_location)) = self.core.cursor_state.pointer_constraint_cursor_hint()
            && let Some(window) = self.core.workspace_manager.active_workspace().window_for_surface(hint_surface)
            && let Some(geom) = self.core.workspace_manager.window_geometry(&window)
        {
            Some(geom.loc.to_f64() + *hint_location)
        } else {
            None
        };

        if let Some(hint) = hint {
            pointer.set_location(hint);
            self.update_pointer_output();
            self.schedule_render();
        }
        self.core.cursor_state.clear_pointer_constraint_cursor_hint();
    }

    fn cursor_position_hint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>, location: Point<f64, Logical>) {
        if with_pointer_constraint(surface, pointer, |constraint| constraint.is_some_and(|c| c.is_active())) {
            self.core
                .cursor_state
                .update_pointer_constraint_cursor_hint(surface.clone(), location);
        }
    }
}

impl<BackendData: Backend> VirtualKeyboardHandler for Xfwl4State<BackendData> {
    fn process_virtual_keyboard_event(&mut self, event: InputEvent<VirtualKeyboardBackend>) {
        let allow_event = |device: &VirtualKeyboardDevice| {
            !self.core.session_is_locked() || device.client().is_some_and(|client| self.core.is_session_lock_client(&client.id()))
        };

        match event {
            InputEvent::DeviceAdded { device } | InputEvent::Special(VirtualKeyboardSpecialEvent::KeymapChanged { device }) => {
                if allow_event(&device) {
                    self.activate_virtual_keyboard_keymap(&device);
                }
            }

            InputEvent::Keyboard { event } => {
                let device = event.device();
                if allow_event(&device) {
                    self.activate_virtual_keyboard_keymap(&device);

                    let serial = SERIAL_COUNTER.next_serial();
                    let action =
                        self.on_keyboard_key_from_source(device.source(), event.key_code().into(), event.state(), event.time(), serial);
                    self.process_common_key_action(action, serial);
                }
            }

            InputEvent::Special(VirtualKeyboardSpecialEvent::Modifiers {
                device,
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
            }) => {
                if allow_event(&device) {
                    self.activate_virtual_keyboard_keymap(&device);

                    if let Some(keyboard) = self.core.seat.get_keyboard() {
                        keyboard.with_xkb_state(self, |mut context| {
                            context.set_modifier_mask(mods_depressed, mods_latched, mods_locked, group)
                        });
                    }
                }
            }

            InputEvent::DeviceRemoved { device } => {
                let seat_keymap_id = self.core.seat.get_keyboard().map(|keyboard| keyboard.keymap_file().id());
                if device.keymap().map(|keymap| keymap.id()) == seat_keymap_id {
                    self.restore_configured_keymap();
                }
            }

            _ => (),
        }
    }
}

impl<BackendData: Backend> TextInputActivation for Xfwl4State<BackendData> {}
