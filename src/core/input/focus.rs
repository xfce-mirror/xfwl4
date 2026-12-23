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

use std::ops::ControlFlow;

use smithay::{
    desktop::{LayerMap, LayerSurface, WindowSurfaceType, find_popup_root_surface, layer_map_for_output, space::SpaceElement},
    input::{Seat, keyboard::KeyboardHandle},
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{IsAlive, Logical, Point, Rectangle, Serial},
    wayland::input_method::InputMethodSeat,
};

use crate::{
    backend::Backend,
    core::{
        focus::{KeyboardFocusTarget, PointerFocusTarget},
        scene::SceneVisitor,
        shell::{LayerSurfaceExt, WindowElement},
        state::{Xfwl4Core, Xfwl4State},
        workspaces::Workspace,
    },
};

struct HitTestContext<'a> {
    workspace: &'a Workspace,
    layer_map: &'a LayerMap,
    pos: Point<f64, Logical>,
    output_geo: Rectangle<i32, Logical>,
    output_scale: f64,
}

enum SceneKeyboardFocusTarget {
    Window(WindowElement),
    LayerSurface(LayerSurface),
    PreservePreviousFocus,
}

struct KeyboardFocusContext<'a> {
    hit_test_context: HitTestContext<'a>,
}

impl<'a> HitTestContext<'a> {
    fn target_from_window(
        &self,
        window: &WindowElement,
        surface_type: WindowSurfaceType,
    ) -> Option<(PointerFocusTarget, Point<f64, Logical>)> {
        self.workspace.window_location(window).and_then(|loc| {
            let loc = loc - SpaceElement::geometry(window).loc;
            window
                .surface_under(self.pos - loc.to_f64(), surface_type, self.output_scale)
                .map(|(surface, surf_loc)| (surface, (surf_loc + loc).to_f64()))
        })
    }

    fn target_from_layer_surface(
        &self,
        layer_surface: &LayerSurface,
        surface_type: WindowSurfaceType,
    ) -> Option<(PointerFocusTarget, Point<f64, Logical>)> {
        self.layer_map.layer_geometry(layer_surface).and_then(|layer_geom| {
            layer_surface
                .surface_under(self.pos - self.output_geo.loc.to_f64() - layer_geom.loc.to_f64(), surface_type)
                .map(|(surface, loc)| {
                    (
                        PointerFocusTarget::from(surface),
                        (loc + self.output_geo.loc + layer_geom.loc).to_f64(),
                    )
                })
        })
    }
}

impl<'a> SceneVisitor for HitTestContext<'a> {
    type Break = (PointerFocusTarget, Point<f64, Logical>);

    fn visit_window_popups(&mut self, window: &WindowElement) -> ControlFlow<Self::Break> {
        let surface_type = if window.is_x11_popup_like() {
            WindowSurfaceType::ALL
        } else {
            WindowSurfaceType::POPUP | WindowSurfaceType::SUBSURFACE
        };
        self.target_from_window(window, surface_type)
            .map(ControlFlow::Break)
            .unwrap_or(ControlFlow::Continue(()))
    }

    fn visit_window_surfaces(&mut self, window: &WindowElement) -> ControlFlow<Self::Break> {
        self.target_from_window(window, WindowSurfaceType::TOPLEVEL | WindowSurfaceType::SUBSURFACE)
            .map(ControlFlow::Break)
            .unwrap_or(ControlFlow::Continue(()))
    }

    fn visit_layer_popups(&mut self, surface: &LayerSurface) -> ControlFlow<Self::Break> {
        self.target_from_layer_surface(surface, WindowSurfaceType::POPUP | WindowSurfaceType::SUBSURFACE)
            .map(ControlFlow::Break)
            .unwrap_or(ControlFlow::Continue(()))
    }

    fn visit_layer_surfaces(&mut self, surface: &LayerSurface) -> ControlFlow<Self::Break> {
        self.target_from_layer_surface(surface, WindowSurfaceType::TOPLEVEL | WindowSurfaceType::SUBSURFACE)
            .map(ControlFlow::Break)
            .unwrap_or(ControlFlow::Continue(()))
    }

    fn visit_cycle_wireframe(&mut self) -> ControlFlow<Self::Break> {
        ControlFlow::Continue(())
    }
}

impl<'a> SceneVisitor for KeyboardFocusContext<'a> {
    type Break = SceneKeyboardFocusTarget;

    fn visit_window_popups(&mut self, window: &WindowElement) -> ControlFlow<Self::Break> {
        let surface_type = if window.is_x11_popup_like() {
            WindowSurfaceType::ALL
        } else {
            WindowSurfaceType::POPUP | WindowSurfaceType::SUBSURFACE
        };
        self.hit_test_context
            .target_from_window(window, surface_type)
            .map(|_| ControlFlow::Break(SceneKeyboardFocusTarget::Window(window.clone())))
            .unwrap_or(ControlFlow::Continue(()))
    }

    fn visit_window_surfaces(&mut self, window: &WindowElement) -> ControlFlow<Self::Break> {
        self.hit_test_context
            .target_from_window(window, WindowSurfaceType::TOPLEVEL | WindowSurfaceType::SUBSURFACE)
            .map(|_| ControlFlow::Break(SceneKeyboardFocusTarget::Window(window.clone())))
            .unwrap_or(ControlFlow::Continue(()))
    }

    fn visit_layer_popups(&mut self, surface: &LayerSurface) -> ControlFlow<Self::Break> {
        if self
            .hit_test_context
            .target_from_layer_surface(surface, WindowSurfaceType::POPUP | WindowSurfaceType::SUBSURFACE)
            .is_some()
        {
            if surface.can_receive_keyboard_focus() {
                ControlFlow::Break(SceneKeyboardFocusTarget::LayerSurface(surface.clone()))
            } else {
                // If the user clicks on a non-focusable layer surface's popup, we should stop
                // here; otherwise we'll transfer focus to something underneath the layer surface,
                // if anything is there.  Other machinery will transfer keyboard focus to the popup
                // itself if needed.
                ControlFlow::Break(SceneKeyboardFocusTarget::PreservePreviousFocus)
            }
        } else {
            ControlFlow::Continue(())
        }
    }

    fn visit_layer_surfaces(&mut self, surface: &LayerSurface) -> ControlFlow<Self::Break> {
        if self
            .hit_test_context
            .target_from_layer_surface(surface, WindowSurfaceType::TOPLEVEL | WindowSurfaceType::SUBSURFACE)
            .is_some()
        {
            if surface.can_receive_keyboard_focus() {
                ControlFlow::Break(SceneKeyboardFocusTarget::LayerSurface(surface.clone()))
            } else {
                // If the user clicks on a non-focusable layer surface, we should stop here; otherwise
                // we'll transfer focus to something underneath the layer surface, if anything is
                // there.
                ControlFlow::Break(SceneKeyboardFocusTarget::PreservePreviousFocus)
            }
        } else {
            ControlFlow::Continue(())
        }
    }

    fn visit_cycle_wireframe(&mut self) -> ControlFlow<Self::Break> {
        ControlFlow::Continue(())
    }
}

impl<BackendData: Backend> Xfwl4State<BackendData> {
    pub(super) fn update_keyboard_focus(&mut self, location: Point<f64, Logical>, serial: Serial) {
        let keyboard = self.core.seat.get_keyboard().unwrap();
        let touch = self.core.seat.get_touch();
        let input_method = self.core.seat.input_method();

        // change the keyboard focus unless the pointer or keyboard is grabbed
        // We test for any matching surface type here but always use the root
        // (in case of a window the toplevel) surface for the focus.
        // So for example if a user clicks on a subsurface or popup the toplevel
        // will receive the keyboard focus. Directly assigning the focus to the
        // matching surface leads to issues with clients dismissing popups and
        // subsurface menus (for example firefox-wayland).
        // see here for a discussion about that issue:
        // https://gitlab.freedesktop.org/wayland/wayland/-/issues/294

        if self.core.session_is_locked() {
            if let Some(output) = { self.core.workspace_manager.output_under(location).next().cloned() }
                && let Some(surface) = self.core.session_lock_wl_surface_for_output(&output).cloned()
            {
                self.focus_target(KeyboardFocusTarget::LockSurface(surface), serial, None);
            }
        } else if !self.core.pointer.is_grabbed()
            && (!keyboard.is_grabbed() || input_method.keyboard_grabbed())
            && !touch.map(|touch| touch.is_grabbed()).unwrap_or(false)
            && let Some(output) = { self.core.workspace_manager.output_under(location).next().cloned() }
            && let Some(output_geo) = self.core.workspace_manager.output_geometry(&output)
        {
            let target = {
                let workspace = self.core.workspace_manager.active_workspace();
                let layer_map = layer_map_for_output(&output);
                let mut keyboard_focus_context = KeyboardFocusContext {
                    hit_test_context: HitTestContext {
                        workspace,
                        layer_map: &layer_map,
                        pos: location,
                        output_geo,
                        output_scale: output.current_scale().fractional_scale(),
                    },
                };
                keyboard_focus_context.walk_scene(workspace, &layer_map, &output, self.core.grab_state.active_popup_grab_root())
            };

            match target {
                Some(SceneKeyboardFocusTarget::Window(window)) => {
                    self.activate_window(&window, self.core.config.raise_on_focus(), self.core.config.activate_action(), None);
                }
                Some(SceneKeyboardFocusTarget::LayerSurface(layer_surface)) => {
                    self.focus_target(layer_surface, serial, None);
                }
                Some(SceneKeyboardFocusTarget::PreservePreviousFocus) | None => (),
            }
        }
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
            self.core
                .layer_surface_with_exclusive_focus()
                .is_none_or(|layer_surface| match &focus {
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

    // Layer surfaces keep keyboard focus independently of the window stack, so don't take
    // focus away from one just because no window is left to hand it to.
    pub(in crate::core) fn clear_window_focus(&mut self, serial: Serial) {
        if !self
            .core
            .current_keyboard_focus()
            .is_some_and(|focus| self.core.focus_is_layer_shell(&focus))
        {
            self.update_focus_target(None, serial, None);
        }
    }
}

impl<BackendData: Backend + 'static> Xfwl4Core<BackendData> {
    pub(in crate::core) fn current_keyboard_focus(&self) -> Option<KeyboardFocusTarget> {
        self.seat
            .get_keyboard()
            .as_ref()
            .and_then(KeyboardHandle::current_focus)
            .filter(IsAlive::alive)
    }

    pub(in crate::core) fn keyboard_focus_target_is_usable(&self, focus: &KeyboardFocusTarget) -> bool {
        match focus {
            KeyboardFocusTarget::Window(window) => self
                .workspace_manager
                .active_workspace()
                .find_window(|elem| elem.0 == *window)
                .is_some_and(|window| !window.minimized()),
            KeyboardFocusTarget::LayerSurface(layer) => layer.is_mapped(),
            KeyboardFocusTarget::Popup(popup) => popup.alive(),
            KeyboardFocusTarget::LockSurface(surface) => surface.alive(),
        }
    }
}

impl<BackendData: Backend + 'static> Xfwl4Core<BackendData> {
    // A window's `active()` flag tracks the workspace's designated active window, which is not the
    // same thing as holding the keyboard focus: layer-shell surfaces (the panel, the desktop,
    // notifications) take focus without disturbing it, and popups take it from their own parent.
    pub(in crate::core) fn window_has_keyboard_focus(&self, window: &WindowElement, seat: Option<&Seat<Xfwl4State<BackendData>>>) -> bool {
        seat.unwrap_or(&self.seat)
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
                self.workspace_manager.active_workspace().outputs().any(|output| {
                    layer_map_for_output(output)
                        .layer_for_surface(&root, WindowSurfaceType::ALL)
                        .is_some()
                })
            }),
            KeyboardFocusTarget::Window(_) => false,
            KeyboardFocusTarget::LockSurface(_) => false,
        }
    }

    pub(in crate::core) fn surface_under(&self, pos: Point<f64, Logical>) -> Option<(PointerFocusTarget, Point<f64, Logical>)> {
        self.surface_under_for_workspace(pos, self.workspace_manager.active_workspace_index())
    }

    pub(in crate::core) fn surface_under_for_workspace(
        &self,
        pos: Point<f64, Logical>,
        workspace_num: u32,
    ) -> Option<(PointerFocusTarget, Point<f64, Logical>)> {
        let output_for_pos = || {
            self.workspace_manager.outputs().find(|o| {
                let geometry = self.workspace_manager.output_geometry(o).unwrap();
                geometry.contains(pos.to_i32_round())
            })
        };

        if self.session_is_locked() {
            output_for_pos()
                .and_then(|output| self.workspace_manager.output_geometry(output).map(|geom| (output, geom)))
                .and_then(|(output, geom)| {
                    self.session_lock_wl_surface_for_output(output)
                        .map(|surface| (PointerFocusTarget::WlSurface(surface.clone()), geom.loc.to_f64()))
                })
        } else if let Some(workspace) = self.workspace_manager.workspaces().get(workspace_num as usize)
            && let Some(output) = output_for_pos()
            && let Some(output_geo) = self.workspace_manager.output_geometry(output)
        {
            let layer_map = layer_map_for_output(output);
            let mut hit_test_context = HitTestContext {
                workspace,
                layer_map: &layer_map,
                pos,
                output_geo,
                output_scale: output.current_scale().fractional_scale(),
            };
            hit_test_context.walk_scene(workspace, &layer_map, output, self.grab_state.active_popup_grab_root())
        } else {
            None
        }
    }

    pub(super) fn absolute_location_from_normalized(
        &self,
        position: Point<f64, Logical>,
        assigned_monitor: Option<&str>,
    ) -> Option<Point<f64, Logical>> {
        let output = assigned_monitor
            .and_then(|edid_hash| self.outputs_config.enabled_output_for_edid_hash(edid_hash))
            .filter(|output| self.workspace_manager.output_geometry(output).is_some())
            .or_else(|| {
                self.workspace_manager
                    .outputs()
                    .find(|output| output.name().starts_with("eDP"))
                    .or_else(|| self.workspace_manager.outputs().next())
                    .cloned()
            })?;
        let output_geometry = self.workspace_manager.output_geometry(&output)?;
        let transform = output.current_transform();
        let size = transform.invert().transform_size(output_geometry.size);
        let scaled = Point::<f64, Logical>::from((position.x * size.w as f64, position.y * size.h as f64));
        Some(transform.transform_point_in(scaled, &size.to_f64()) + output_geometry.loc.to_f64())
    }

    pub(in crate::core) fn keyboard_focus_target_for_surface(&self, surface: &WlSurface) -> Option<KeyboardFocusTarget> {
        self.shell_state
            .popup_manager()
            .find_popup(surface)
            .map(KeyboardFocusTarget::from)
            .or_else(|| self.window_for_surface(surface).map(KeyboardFocusTarget::from))
            .or_else(|| {
                self.workspace_manager
                    .outputs()
                    .find_map(|output| {
                        layer_map_for_output(output)
                            .layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)
                            .cloned()
                    })
                    .map(KeyboardFocusTarget::from)
            })
    }

    pub(in crate::core) fn window_for_pointer_focus_target(&self, target: &PointerFocusTarget) -> Option<WindowElement> {
        match target {
            PointerFocusTarget::WlSurface(surface) => self.workspace_manager.active_workspace().window_for_surface(surface),
            #[cfg(feature = "xwayland")]
            PointerFocusTarget::X11Surface(surface) => surface
                .wl_surface()
                .and_then(|surface| self.workspace_manager.active_workspace().window_for_surface(&surface)),
            PointerFocusTarget::SSD(window) => Some(window.0.clone()),
        }
    }
}
