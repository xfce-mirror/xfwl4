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

use smithay::utils::SERIAL_COUNTER;

use crate::{
    backend::{Backend, KeyboardInputEvent, PointerInputEvent, SwitchInputEvent, TabletInputEvent, TouchInputEvent, TranslatedInput},
    core::state::Xfwl4State,
};

impl<BackendData: Backend> Xfwl4State<BackendData> {
    pub(crate) fn dispatch_translated_input(&mut self, input: TranslatedInput) {
        let cancels_tap = matches!(
            &input,
            TranslatedInput::Pointer(
                PointerInputEvent::Button { .. }
                    | PointerInputEvent::Axis { .. }
                    | PointerInputEvent::GestureSwipeBegin { .. }
                    | PointerInputEvent::GestureSwipeUpdate { .. }
                    | PointerInputEvent::GestureSwipeEnd { .. }
                    | PointerInputEvent::GesturePinchBegin { .. }
                    | PointerInputEvent::GesturePinchUpdate { .. }
                    | PointerInputEvent::GesturePinchEnd { .. }
                    | PointerInputEvent::GestureHoldBegin { .. }
                    | PointerInputEvent::GestureHoldEnd { .. }
            ) | TranslatedInput::Touch(TouchInputEvent::Down { .. } | TouchInputEvent::Up { .. } | TouchInputEvent::Cancel)
                | TranslatedInput::Tablet(
                    TabletInputEvent::ToolAxis(_)
                        | TabletInputEvent::ToolTip(_)
                        | TabletInputEvent::ToolButton(_)
                        | TabletInputEvent::PadButton(_)
                        | TabletInputEvent::PadRing(_)
                        | TabletInputEvent::PadStrip(_)
                )
        );
        if cancels_tap {
            self.cancel_shortcut_tap_candidate();
        }

        match &input {
            TranslatedInput::DeviceAdded(_) | TranslatedInput::DeviceRemoved(_) => {}
            _ => self.core.notify_activity(&self.core.seat.clone()),
        }

        match input {
            TranslatedInput::Keyboard(KeyboardInputEvent::Key { keycode, state, time }) => {
                let serial = SERIAL_COUNTER.next_serial();
                let resolution = self.on_keyboard_key(keycode, state, time, serial);
                if let Some(action) = resolution.action {
                    self.process_common_key_action(action, serial, time);
                }
            }
            TranslatedInput::Pointer(PointerInputEvent::MotionRelative {
                delta,
                delta_unaccel,
                time,
            }) => {
                self.on_pointer_motion_relative(delta, delta_unaccel, time);
            }
            TranslatedInput::Pointer(PointerInputEvent::MotionAbsolute { position, time }) => {
                self.on_pointer_motion_absolute(position, time);
            }
            TranslatedInput::Pointer(PointerInputEvent::Button { button, state, time }) => {
                self.on_pointer_button(button, state, time);
            }
            TranslatedInput::Pointer(PointerInputEvent::Axis { frame }) => {
                self.on_pointer_axis(frame);
            }
            TranslatedInput::Pointer(PointerInputEvent::GestureSwipeBegin { time, fingers }) => {
                self.on_gesture_swipe_begin(time, fingers);
            }
            TranslatedInput::Pointer(PointerInputEvent::GestureSwipeUpdate { time, delta }) => {
                self.on_gesture_swipe_update(time, delta);
            }
            TranslatedInput::Pointer(PointerInputEvent::GestureSwipeEnd { time, cancelled }) => {
                self.on_gesture_swipe_end(time, cancelled);
            }
            TranslatedInput::Pointer(PointerInputEvent::GesturePinchBegin { time, fingers }) => {
                self.on_gesture_pinch_begin(time, fingers);
            }
            TranslatedInput::Pointer(PointerInputEvent::GesturePinchUpdate {
                time,
                delta,
                scale,
                rotation,
            }) => {
                self.on_gesture_pinch_update(time, delta, scale, rotation);
            }
            TranslatedInput::Pointer(PointerInputEvent::GesturePinchEnd { time, cancelled }) => {
                self.on_gesture_pinch_end(time, cancelled);
            }
            TranslatedInput::Pointer(PointerInputEvent::GestureHoldBegin { time, fingers }) => {
                self.on_gesture_hold_begin(time, fingers);
            }
            TranslatedInput::Pointer(PointerInputEvent::GestureHoldEnd { time, cancelled }) => {
                self.on_gesture_hold_end(time, cancelled);
            }
            TranslatedInput::Touch(TouchInputEvent::Down {
                slot,
                position,
                assigned_monitor,
                time,
            }) => {
                self.on_touch_down(slot, position, assigned_monitor.as_deref(), time);
            }
            TranslatedInput::Touch(TouchInputEvent::Up { slot, time }) => {
                self.on_touch_up(slot, time);
            }
            TranslatedInput::Touch(TouchInputEvent::Motion {
                slot,
                position,
                assigned_monitor,
                time,
            }) => {
                self.on_touch_motion(slot, position, assigned_monitor.as_deref(), time);
            }
            TranslatedInput::Touch(TouchInputEvent::Frame) => {
                self.on_touch_frame();
            }
            TranslatedInput::Touch(TouchInputEvent::Cancel) => {
                self.on_touch_cancel();
            }
            TranslatedInput::Tablet(TabletInputEvent::ToolProximity(data)) => {
                self.on_tablet_tool_proximity(data);
            }
            TranslatedInput::Tablet(TabletInputEvent::ToolAxis(data)) => {
                self.on_tablet_tool_axis(data);
            }
            TranslatedInput::Tablet(TabletInputEvent::ToolTip(data)) => {
                self.on_tablet_tool_tip(data);
            }
            TranslatedInput::Tablet(TabletInputEvent::ToolButton(data)) => {
                self.on_tablet_tool_button(data);
            }
            TranslatedInput::Tablet(TabletInputEvent::PadButton(data)) => {
                self.on_tablet_pad_button(data);
            }
            TranslatedInput::Tablet(TabletInputEvent::PadRing(data)) => {
                self.on_tablet_pad_ring(data);
            }
            TranslatedInput::Tablet(TabletInputEvent::PadStrip(data)) => {
                self.on_tablet_pad_strip(data);
            }
            TranslatedInput::Switch(SwitchInputEvent { switch, state }) => {
                self.on_switch(switch, state);
            }
            TranslatedInput::DeviceAdded(caps) => {
                self.on_device_added(caps);
            }
            TranslatedInput::DeviceRemoved(caps) => {
                self.on_device_removed(caps);
            }
        }
    }
}
