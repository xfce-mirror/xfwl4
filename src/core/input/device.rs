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
    backend::input::{Switch, SwitchState},
    input::{
        keyboard::KeyboardSource,
        tablet::{TabletSeatTrait, tool as tablet_tool},
    },
    utils::SERIAL_COUNTER,
};

use crate::{
    backend::{Backend, DeviceCapabilities},
    core::{state::Xfwl4State, util::LaptopLidState},
};

impl<BackendData: Backend> Xfwl4State<BackendData> {
    pub(super) fn on_switch(&mut self, switch: Switch, state: SwitchState) {
        if switch == Switch::Lid {
            self.core.update_laptop_lid_state(match state {
                SwitchState::On => LaptopLidState::Closed,
                SwitchState::Off => LaptopLidState::Open,
            });
        }
    }

    pub(super) fn on_device_added(&mut self, caps: DeviceCapabilities) {
        if caps.has_keyboard
            && let Some(led_state) = self.core.seat.get_keyboard().map(|keyboard| keyboard.led_state())
        {
            self.backend.update_led_state(led_state);
        }
        if caps.has_touch && self.core.seat.get_touch().is_none() {
            self.core.seat.add_touch();
        }
        if let Some(tablet_descriptor) = caps.tablet_descriptor {
            self.core
                .seat
                .tablet_seat()
                .add_wp_tablet(&self.core.display_handle.clone(), &tablet_descriptor);
        }
    }

    pub(super) fn on_device_removed(&mut self, caps: DeviceCapabilities) {
        if caps.has_keyboard {
            self.core.input_state.keyboard.stop_key_repeat();
            self.teardown_source_keys(KeyboardSource::MAIN);
        }
        if let Some(tablet_descriptor) = caps.tablet_descriptor {
            let tablet_seat = self.core.seat.tablet_seat();
            tablet_seat.remove_tablet(&tablet_descriptor);
            // If there are no tablets in seat we can remove all tools
            if tablet_seat.count_tablets() == 0 {
                let time = self.core.now_input();
                // Dropping a tool sends only 'removed' to clients, but the protocol requires that a
                // tool still in proximity leave it first, so any held buttons and a down tip are
                // released.  The handles are collected up front because sending events needs the
                // state that hands them out.
                let tools = tablet_seat.get_tools();
                tools.into_values().filter(|tool| tool.current_tablet().is_some()).for_each(|tool| {
                    tool.proximity_out(
                        self,
                        &tablet_tool::ProximityOutEvent {
                            serial: SERIAL_COUNTER.next_serial(),
                            time,
                        },
                    );
                    tool.frame(self, time);
                });

                tablet_seat.clear_tools();
            }
        }
    }
}
