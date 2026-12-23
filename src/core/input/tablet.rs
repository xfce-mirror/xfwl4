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
    backend::input::{ProximityState, TabletToolDescriptor, TabletToolTipState},
    input::{
        pointer::{CursorImageStatus, MotionEvent},
        tablet::{
            TabletSeatHandler, TabletSeatTrait,
            tool::{self as tablet_tool, GrabStartData, TabletToolGrab},
        },
    },
    utils::SERIAL_COUNTER,
};

use crate::{
    backend::{
        Backend, TabletPadButtonData, TabletPadRingData, TabletPadStripData, TabletToolAxisData, TabletToolButtonData,
        TabletToolProximityData, TabletToolTipData,
    },
    core::{focus::PointerFocusTarget, shell::TabletToolDownGrab, state::Xfwl4State},
};

impl<BackendData: Backend> TabletSeatHandler for Xfwl4State<BackendData> {
    type ToolFocus = PointerFocusTarget;

    fn tablet_tool_image(&mut self, _tool: &TabletToolDescriptor, image: CursorImageStatus) {
        // TODO: tablet tools should have their own cursors
        self.core.cursor_state.set_cursor_status(image);
    }

    fn down_grab(&mut self, start_data: GrabStartData<Self>) -> impl TabletToolGrab<Self> {
        TabletToolDownGrab::new(start_data)
    }
}

impl<BackendData: Backend> Xfwl4State<BackendData> {
    pub(super) fn on_tablet_tool_proximity(&mut self, data: TabletToolProximityData) {
        let TabletToolProximityData {
            descriptor,
            tablet,
            state,
            position,
            axis,
            time,
        } = data;
        let dh = self.core.display_handle.clone();
        let tablet_seat = self.core.seat.tablet_seat();

        if let Some(pointer_location) = self.core.absolute_location_from_normalized(position, None) {
            let under = self.core.surface_under(pointer_location);
            let tablet_handle = tablet_seat.get_tablet(&tablet);
            let tool_handle = tablet_seat
                .get_tool(&descriptor)
                .unwrap_or_else(|| tablet_seat.add_wp_tool(self, &dh, &descriptor));

            self.warp_pointer(pointer_location, under.clone(), SERIAL_COUNTER.next_serial(), time);
            self.update_pointer_output();

            if let Some(tablet_handle) = tablet_handle {
                match state {
                    ProximityState::In => tool_handle.proximity_in(
                        self,
                        under,
                        tablet_handle,
                        &tablet_tool::ProximityInEvent {
                            location: pointer_location,
                            axis: Some(axis),
                            serial: SERIAL_COUNTER.next_serial(),
                            time,
                        },
                    ),
                    ProximityState::Out => tool_handle.proximity_out(
                        self,
                        &tablet_tool::ProximityOutEvent {
                            serial: SERIAL_COUNTER.next_serial(),
                            time,
                        },
                    ),
                }

                tool_handle.frame(self, time);
            }
        }
    }

    pub(super) fn on_tablet_tool_axis(&mut self, data: TabletToolAxisData) {
        let TabletToolAxisData {
            descriptor,
            position,
            axis,
            time,
        } = data;
        let tablet_seat = self.core.seat.tablet_seat();

        if let Some(pointer_location) = self.core.absolute_location_from_normalized(position, None) {
            let pointer = self.core.pointer.clone();
            let under = self.core.surface_under(pointer_location);
            let tool_handle = tablet_seat.get_tool(&descriptor);

            // Don't use warp_pointer here, as we need to delay the frame event until after sending
            // the tool motion.
            pointer.motion(
                self,
                under.clone(),
                &MotionEvent {
                    location: pointer_location,
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                },
            );
            self.schedule_render();

            if let Some(tool_handle) = tool_handle
                && tool_handle.current_tablet().is_some()
            {
                tool_handle.axis(self, axis);

                tool_handle.motion(
                    self,
                    under,
                    &tablet_tool::MotionEvent {
                        location: pointer_location,
                        serial: SERIAL_COUNTER.next_serial(),
                        time,
                    },
                );

                tool_handle.frame(self, time);
            }

            pointer.frame(self);
            self.update_pointer_output();
        }
    }

    pub(super) fn on_tablet_tool_tip(&mut self, data: TabletToolTipData) {
        let TabletToolTipData {
            descriptor,
            position: _,
            tip_state,
            time,
        } = data;
        let tool_handle = self.core.seat.tablet_seat().get_tool(&descriptor);

        if let Some(tool_handle) = tool_handle {
            let serial = SERIAL_COUNTER.next_serial();

            match tip_state {
                TabletToolTipState::Down => {
                    tool_handle.down(self, &tablet_tool::DownEvent { serial, time });
                    // change the keyboard focus
                    self.update_keyboard_focus(self.core.pointer.current_location(), serial);
                }
                TabletToolTipState::Up => {
                    tool_handle.up(self, &tablet_tool::UpEvent { serial, time });
                }
            }

            tool_handle.frame(self, time);
        }
    }

    pub(super) fn on_tablet_tool_button(&mut self, data: TabletToolButtonData) {
        let TabletToolButtonData {
            descriptor,
            button,
            state,
            time,
        } = data;
        let tool_handle = self.core.seat.tablet_seat().get_tool(&descriptor);

        if let Some(tool_handle) = tool_handle {
            tool_handle.button(
                self,
                &tablet_tool::ButtonEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    button,
                    state,
                    time,
                },
            );

            tool_handle.frame(self, time);
        }
    }

    pub(super) fn on_tablet_pad_button(&mut self, data: TabletPadButtonData) {
        tracing::trace!(?data, "tablet pad button");
        // TODO: smithay does not yet support wp_tablet_pad_v2
    }

    pub(super) fn on_tablet_pad_ring(&mut self, data: TabletPadRingData) {
        tracing::trace!(?data, "tablet pad ring");
        // TODO: smithay does not yet support wp_tablet_pad_v2
    }

    pub(super) fn on_tablet_pad_strip(&mut self, data: TabletPadStripData) {
        tracing::trace!(?data, "tablet pad strip");
        // TODO: smithay does not yet support wp_tablet_pad_v2
    }
}
