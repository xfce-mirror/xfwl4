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
    backend::input::{InputTime, TouchSlot},
    input::touch::{DownEvent, UpEvent},
    utils::{Logical, Point, SERIAL_COUNTER},
};

use crate::{
    backend::Backend,
    core::{focus::PointerFocusTarget, shell::SSD, state::Xfwl4State},
};

impl<BackendData: Backend> Xfwl4State<BackendData> {
    pub(super) fn on_touch_down(
        &mut self,
        slot: TouchSlot,
        position: Point<f64, Logical>,
        assigned_monitor: Option<&str>,
        time: InputTime,
    ) {
        if let Some(handle) = self.core.seat.get_touch()
            && let Some(touch_location) = self.core.absolute_location_from_normalized(position, assigned_monitor)
        {
            let serial = SERIAL_COUNTER.next_serial();
            self.update_keyboard_focus(touch_location, serial);
            let under = self.core.surface_under(touch_location);
            handle.down(
                self,
                under.clone(),
                &DownEvent {
                    slot,
                    location: touch_location,
                    serial,
                    time,
                },
            );

            if let Some((focus, _)) = under
                && let Some(window) = match focus {
                    PointerFocusTarget::WlSurface(surface) => self.core.window_for_surface(&surface),
                    #[cfg(feature = "xwayland")]
                    PointerFocusTarget::X11Surface(surface) => self.core.x11_find_window_for_surface(&surface),
                    PointerFocusTarget::SSD(SSD(window)) => Some(window),
                }
            {
                self.core.update_last_user_interaction(&window);
            }
        }
    }

    pub(super) fn on_touch_up(&mut self, slot: TouchSlot, time: InputTime) {
        if let Some(handle) = self.core.seat.get_touch() {
            let serial = SERIAL_COUNTER.next_serial();
            handle.up(self, &UpEvent { slot, serial, time })
        }
    }

    pub(super) fn on_touch_motion(
        &mut self,
        slot: TouchSlot,
        position: Point<f64, Logical>,
        assigned_monitor: Option<&str>,
        time: InputTime,
    ) {
        if let Some(handle) = self.core.seat.get_touch()
            && let Some(touch_location) = self.core.absolute_location_from_normalized(position, assigned_monitor)
        {
            let under = self.core.surface_under(touch_location);
            handle.motion(
                self,
                under,
                &smithay::input::touch::MotionEvent {
                    slot,
                    location: touch_location,
                    time,
                },
            );
        }
    }

    pub(super) fn on_touch_frame(&mut self) {
        if let Some(handle) = self.core.seat.get_touch() {
            handle.frame(self);
        }
    }

    pub(super) fn on_touch_cancel(&mut self) {
        if let Some(handle) = self.core.seat.get_touch() {
            handle.cancel(self);
        }
    }
}
