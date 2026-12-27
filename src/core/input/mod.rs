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

use calloop::LoopHandle;
use smithay::{backend::input::InputTime, reexports::wayland_server::DisplayHandle, utils::SERIAL_COUNTER};

use crate::{
    backend::{Backend, KeyboardInputEvent, PointerInputEvent, SwitchInputEvent, TabletInputEvent, TouchInputEvent, TranslatedInput},
    core::{
        input::{keyboard::KeyboardState, pointer::PointerState},
        shell::WindowElement,
        state::{Xfwl4Core, Xfwl4State},
    },
};

mod actions;
mod device;
mod focus;
mod input_method;
mod keyboard;
mod pointer;
mod pointer_constraints;
mod tablet;
mod touch;

pub(in crate::core) use keyboard::{
    Binding, IGNORED_MODIFIERS, KeyContext, KeyContextState, ModifierMask, ShortcutKey, current_keyboard_modifier_and_layout,
    key_context_from_handle,
};

pub(in crate::core) struct InputState<BackendData: Backend + 'static> {
    pub(in crate::core) keyboard: KeyboardState<BackendData>,
    pub(in crate::core) pointer: PointerState,
    last_user_interaction: InputTime,
}

impl<BackendData: Backend + 'static> InputState<BackendData> {
    pub(in crate::core) fn new(dh: &DisplayHandle, loop_handle: LoopHandle<'static, Xfwl4State<BackendData>>) -> Self {
        Self {
            keyboard: KeyboardState::new(dh, loop_handle),
            pointer: PointerState::new(),
            last_user_interaction: InputTime::from_millis(0),
        }
    }

    // Whether the user has touched anything since `when`, which is a window's own last interaction
    // time; a window that has never been interacted with can never be the most recent one.
    #[cfg(feature = "xwayland")]
    pub(in crate::core) fn user_interacted_since(&self, when: Option<InputTime>) -> bool {
        when.is_none_or(|when| when.millis() < self.last_user_interaction.millis())
    }
}

impl<BackendData: Backend + 'static> Xfwl4Core<BackendData> {
    fn update_last_user_interaction(&mut self, window: &WindowElement) {
        let now = InputTime::now();
        window.props().last_user_interaction = Some(now);
        self.input_state.last_user_interaction = now;
    }
}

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
