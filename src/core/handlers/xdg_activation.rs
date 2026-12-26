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

use std::{cell::RefCell, time::Duration};

use smithay::{
    input::Seat,
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::SERIAL_COUNTER,
    wayland::{
        compositor,
        seat::WaylandFocus,
        xdg_activation::{XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData},
    },
};

use crate::{
    backend::Backend,
    core::{
        config::Xfwl4Config,
        focus::KeyboardFocusTarget,
        shell::WindowElement,
        state::{Xfwl4Core, Xfwl4State},
    },
};

const MAX_TOKEN_LIFETIME: Duration = Duration::from_secs(5);

enum ActivationTokenExtraData {
    Compositor,
    GlobalShortcut,
    Client {
        serial_is_from_current_focus: Option<bool>,
        surface_is_focused: Option<bool>,
    },
}

// GTK3 has some weird behavior around xdg_activation, where it will send an activate request for
// both its app-global startup ID and its window-specific startup ID.  If the "right" one gets to
// us first, then we'll drop it when the second one arrives and fail the activation.  So instead of
// storing a single token, store everything that arrives before we've mapped the window.
struct PendingActivationTokens(RefCell<Vec<XdgActivationTokenData>>);

impl<BackendData: Backend> XdgActivationHandler for Xfwl4State<BackendData> {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.core.protocol_delegates.xdg_activation_state
    }

    fn token_created(&mut self, _token: XdgActivationToken, data: XdgActivationTokenData) -> bool {
        let extra_data = if data
            .serial
            .as_ref()
            .is_some_and(|(serial, _)| self.core.input_state.keyboard.last_hotkey_trigger_serial == Some(*serial))
        {
            ActivationTokenExtraData::GlobalShortcut
        } else {
            let (surface_is_focused, serial_is_from_current_focus) = data
                .serial
                .and_then(|(serial, seat)| {
                    Seat::<Self>::from_resource(&seat)
                        .and_then(|seat| seat.get_keyboard())
                        .map(|keyboard| {
                            let surface_is_focused = data
                                .surface
                                .as_ref()
                                .and_then(|surface| {
                                    self.core.current_keyboard_focus().map(|focus| match focus {
                                        KeyboardFocusTarget::Window(window) => {
                                            window.wl_surface().map(|focus| focus.as_ref() == surface).unwrap_or(false)
                                        }
                                        KeyboardFocusTarget::Popup(popup) => popup.wl_surface() == surface,
                                        KeyboardFocusTarget::LayerSurface(layer_surf) => layer_surf.wl_surface() == surface,
                                        KeyboardFocusTarget::LockSurface(_) => false,
                                    })
                                })
                                .unwrap_or(false);

                            let serial_is_from_current_focus =
                                keyboard.last_enter().is_some_and(|last_enter| serial.is_no_older_than(&last_enter));

                            (surface_is_focused, serial_is_from_current_focus)
                        })
                })
                .unzip();

            ActivationTokenExtraData::Client {
                serial_is_from_current_focus,
                surface_is_focused,
            }
        };
        data.user_data.insert_if_missing(|| extra_data);

        true
    }

    fn request_activation(&mut self, _token: XdgActivationToken, token_data: XdgActivationTokenData, surface: WlSurface) {
        if let Some((window, _, workspace)) = self
            .core
            .workspace_manager
            .find_window_and_workspace_mut(|elem| elem.wl_surface().is_some_and(|elem_surface| elem_surface.as_ref() == &surface))
        {
            if has_valid_activation::<BackendData>(&self.core.config, &window, &token_data) {
                let raise_on_focus = self.core.config.raise_on_focus();
                let seat = token_data.serial.and_then(|(_, seat)| Seat::from_resource(&seat));
                self.activate_window(&window, raise_on_focus, self.core.config.activate_action(), seat);
            } else {
                if let Some(topmost_window) = workspace.visible_windows().last().cloned() {
                    workspace.lower_window_below(&window, &topmost_window);
                } else {
                    self.raise_window(&window, SERIAL_COUNTER.next_serial(), false);
                }

                self.set_window_urgent_state(&window, true);
            }
        } else {
            compositor::with_states(&surface, |states| {
                if let Some(data) = states.data_map.get::<PendingActivationTokens>() {
                    data.0.borrow_mut().push(token_data);
                } else {
                    states
                        .data_map
                        .insert_if_missing(|| PendingActivationTokens(RefCell::new(vec![token_data])));
                }
            });
        }
    }
}

impl<BackendData: Backend + 'static> Xfwl4Core<BackendData> {
    pub(in crate::core) fn create_compositor_activation_token(&mut self) -> &XdgActivationToken {
        let (token, data) = self.protocol_delegates.xdg_activation_state.create_external_token(None);
        data.user_data.insert_if_missing(|| ActivationTokenExtraData::Compositor);
        tracing::debug!(?token, "created compositor token");
        token
    }

    pub(in crate::core) fn take_valid_pending_activation(&self, window: &WindowElement) -> bool {
        window
            .0
            .wl_surface()
            .and_then(|surface| {
                compositor::with_states(&surface, |states| {
                    states
                        .data_map
                        .get::<PendingActivationTokens>()
                        .map(|data| std::mem::take(&mut *data.0.borrow_mut()))
                })
            })
            .map(|tokens| {
                tokens
                    .into_iter()
                    .any(|token_data| has_valid_activation::<BackendData>(&self.config, window, &token_data))
            })
            .unwrap_or(false)
    }
}

fn has_valid_activation<BackendData: Backend + 'static>(
    config: &Xfwl4Config,
    window: &WindowElement,
    token_data: &XdgActivationTokenData,
) -> bool {
    let current_focus = token_data
        .serial
        .as_ref()
        .and_then(|(_, seat)| Seat::<Xfwl4State<BackendData>>::from_resource(seat))
        .and_then(|seat| seat.get_keyboard())
        .and_then(|keyboard| keyboard.current_focus());

    if matches!(current_focus, Some(KeyboardFocusTarget::Window(w)) if w == window.0) {
        // Window is already focused; nothing to do.
        false
    } else if !config.prevent_focus_stealing() {
        true
    } else {
        // This may be too strict, but we can see...
        let unexpired = token_data.timestamp.elapsed() < MAX_TOKEN_LIFETIME;
        let valid = match token_data.user_data.get::<ActivationTokenExtraData>() {
            Some(ActivationTokenExtraData::Compositor | ActivationTokenExtraData::GlobalShortcut) => true,
            Some(ActivationTokenExtraData::Client {
                serial_is_from_current_focus,
                surface_is_focused,
            }) => serial_is_from_current_focus.unwrap_or(false) && surface_is_focused.unwrap_or(false),
            None => false,
        };

        unexpired && valid
    }
}
