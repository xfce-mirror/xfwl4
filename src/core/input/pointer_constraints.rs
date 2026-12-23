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

use smithay::{
    input::pointer::PointerHandle,
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point},
    wayland::{
        compositor::RegionAttributes,
        pointer_constraints::{ConstraintRemove, PointerConstraint, PointerConstraintsHandler, with_pointer_constraint},
        seat::WaylandFocus,
    },
};

use crate::{
    backend::Backend,
    core::{focus::PointerFocusTarget, state::Xfwl4State},
};

#[derive(Default)]
pub(super) struct PointerConstraintState {
    locked: bool,
    confined: bool,
    confine_region: Option<RegionAttributes>,
}

impl PointerConstraintState {
    pub(super) fn locked(&self) -> bool {
        self.locked
    }

    pub(super) fn confined(&self) -> bool {
        self.confined
    }

    pub(super) fn confine_region(&self) -> &Option<RegionAttributes> {
        &self.confine_region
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

pub(super) fn check_pointer_constraints<BackendData: Backend>(
    pointer: &PointerHandle<Xfwl4State<BackendData>>,
    pointer_location: Point<f64, Logical>,
    under: &Option<(PointerFocusTarget, Point<f64, Logical>)>,
) -> PointerConstraintState {
    if let Some((surface, surface_loc)) = under.as_ref().and_then(|(target, l)| Some((target.wl_surface()?, l))) {
        with_pointer_constraint(&surface, pointer, |constraint| match constraint {
            Some(constraint)
                if constraint.is_active()
                    && constraint
                        .region()
                        .is_none_or(|x| x.contains((pointer_location - *surface_loc).to_i32_round())) =>
            {
                match &*constraint {
                    PointerConstraint::Locked(_) => PointerConstraintState {
                        locked: true,
                        ..Default::default()
                    },
                    PointerConstraint::Confined(confine) => PointerConstraintState {
                        confined: true,
                        confine_region: confine.region().cloned(),
                        ..Default::default()
                    },
                }
            }
            _ => PointerConstraintState::default(),
        })
    } else {
        PointerConstraintState::default()
    }
}

pub(super) fn pointer_leaves_confinement(
    new_location: Point<f64, Logical>,
    old_under: &Option<(PointerFocusTarget, Point<f64, Logical>)>,
    new_under: &Option<(PointerFocusTarget, Point<f64, Logical>)>,
    confine_region: &Option<RegionAttributes>,
) -> bool {
    if let Some((surface, surface_loc)) = old_under {
        if new_under.as_ref().and_then(|(under, _)| under.wl_surface()) != surface.wl_surface() {
            true
        } else if let Some(region) = confine_region {
            !region.contains((new_location - *surface_loc).to_i32_round())
        } else {
            false
        }
    } else {
        false
    }
}

pub(super) fn try_activate_pointer_constraint<BackendData: Backend>(
    pointer: &PointerHandle<Xfwl4State<BackendData>>,
    pointer_location: Point<f64, Logical>,
    under: Option<(PointerFocusTarget, Point<f64, Logical>)>,
) {
    if let Some((under, surface_location)) = under.and_then(|(target, loc)| Some((target.wl_surface()?.into_owned(), loc))) {
        with_pointer_constraint(&under, pointer, |constraint| match constraint {
            Some(constraint) if !constraint.is_active() => {
                let point = (pointer_location - surface_location).to_i32_round();
                if constraint.region().is_none_or(|region| region.contains(point)) {
                    constraint.activate();
                }
            }
            _ => {}
        });
    }
}
