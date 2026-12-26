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

use std::time::Duration;

use calloop::RegistrationToken;
use smithay::{
    backend::input::{ButtonState, InputTime},
    input::pointer::{
        AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent, GesturePinchEndEvent,
        GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent,
        GrabStartData as PointerGrabStartData, MotionEvent, PointerHandle, RelativeMotionEvent,
    },
    reexports::{
        calloop::timer::{TimeoutAction, Timer},
        wayland_server::protocol::wl_pointer,
    },
    utils::{Logical, Point, Rectangle, SERIAL_COUNTER, Serial, Size},
};

use crate::{
    backend::Backend,
    core::{
        edge::{EdgeResistanceState, ScreenEdge},
        focus::PointerFocusTarget,
        input::{
            IGNORED_MODIFIERS,
            pointer_constraints::{
                PointerConstraintState, check_pointer_constraints, pointer_leaves_confinement, try_activate_pointer_constraint,
            },
        },
        shell::{GrabTrigger, ResizeEdge, WindowElement},
        state::{Xfwl4Core, Xfwl4State},
        util::{BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, Direction, DoubleClickState, XkbStateModifierMaskExt},
    },
};

pub(in crate::core) struct PointerState {
    pointer_window: Option<WindowElement>,
    pointer_window_needs_focus: bool,
    pointer_focus_dirty: bool,
    focus_timeout: Option<RegistrationToken>,
    raise_timeout: Option<RegistrationToken>,
    edge_resistance: EdgeResistanceState,
    easy_key_double_click_state: DoubleClickState,
}

impl PointerState {
    pub(super) fn new() -> Self {
        Self {
            pointer_window: None,
            pointer_window_needs_focus: false,
            pointer_focus_dirty: false,
            focus_timeout: None,
            raise_timeout: None,
            edge_resistance: EdgeResistanceState::new(),
            easy_key_double_click_state: DoubleClickState::default(),
        }
    }

    pub(in crate::core) fn is_pointer_window(&self, window: &WindowElement) -> bool {
        self.pointer_window.as_ref() == Some(window)
    }
}

impl<BackendData: Backend> Xfwl4State<BackendData> {
    pub(super) fn on_pointer_motion_relative(&mut self, delta: Point<f64, Logical>, delta_unaccel: Point<f64, Logical>, time: InputTime) {
        if let Some(output_bbox) = self.core.output_bounding_box() {
            let pointer_location = self.core.pointer.current_location();
            let pointer = self.core.pointer.clone();
            let under = self.core.surface_under(pointer_location);
            let constraints = check_pointer_constraints(&pointer, pointer_location, &under);

            pointer.relative_motion(
                self,
                under.clone(),
                &RelativeMotionEvent {
                    delta,
                    delta_unaccel,
                    time,
                },
            );

            let unclamped = pointer_location + delta;
            let clamped = self.core.clamp_to_outputs(unclamped, &output_bbox);

            let current_output_geo = self
                .core
                .workspace_manager
                .outputs()
                .find(|o| {
                    self.core
                        .workspace_manager
                        .output_geometry(o)
                        .is_some_and(|geo| geo.contains(pointer_location.to_i32_round()))
                })
                .and_then(|o| self.core.workspace_manager.output_geometry(o));

            let has_adjacent_output = self.core.workspace_manager.outputs().any(|o| {
                self.core
                    .workspace_manager
                    .output_geometry(o)
                    .is_some_and(|geo| geo.to_f64().contains(unclamped))
            });

            let edge_switching_allowed = if self.core.grab_state.active_move_grab().is_some() {
                self.core.config.wrap_windows()
            } else {
                !self.core.pointer.is_grabbed() && self.core.config.wrap_workspaces()
            };

            let new_pos = if edge_switching_allowed
                && !has_adjacent_output
                && let Some(output_geo) = current_output_geo
                && let Some(edge) = self.core.input_state.pointer.edge_resistance.update(
                    unclamped,
                    clamped,
                    &output_geo,
                    time.millis(),
                    self.core.config.wrap_resistance(),
                ) {
                self.edge_switch_workspace(edge, clamped, &output_bbox)
            } else {
                clamped
            };

            self.apply_pointer_motion(&pointer, new_pos, time, &under, &constraints);
        }
    }

    pub(super) fn on_pointer_motion_absolute(&mut self, position: Point<f64, Logical>, time: InputTime) {
        if let Some(bbox) = self.core.output_bounding_box() {
            let old_pos = self.core.pointer.current_location();
            let new_pos = self.core.clamp_to_outputs(
                Point::<f64, Logical>::new(
                    position.x * bbox.size.w as f64 + bbox.loc.x as f64,
                    position.y * bbox.size.h as f64 + bbox.loc.y as f64,
                ),
                &bbox,
            );
            let pointer = self.core.pointer.clone();
            let old_under = self.core.surface_under(old_pos);
            let constraints = check_pointer_constraints(&pointer, old_pos, &old_under);

            self.apply_pointer_motion(&pointer, new_pos, time, &old_under, &constraints);
        }
    }

    pub(super) fn on_pointer_button(&mut self, button: u32, state: ButtonState, time: InputTime) {
        let serial = SERIAL_COUNTER.next_serial();

        let location = self.core.pointer.current_location();
        let (target, window) = self
            .core
            .surface_under(location)
            .and_then(|(target, _)| self.core.window_for_pointer_focus_target(&target).map(|window| (target, window)))
            .unzip();

        let activate = self.core.config.click_to_focus();
        let easy_key_pressed = self.easy_key_pressed();

        if state == ButtonState::Pressed {
            if let Some(window) = &window {
                if !window.is_override_redirect()
                    && target.as_ref().is_some_and(PointerFocusTarget::is_client_surface)
                    && (button == BTN_LEFT || self.core.config.raise_with_any_button())
                {
                    let do_raise = self.core.config.raise_on_click()
                        || !window.has_decorations()
                        || (self.core.config.raise_on_focus() && !self.core.window_has_keyboard_focus(window, None));

                    if do_raise {
                        self.raise_window(window, serial, activate);
                    } else {
                        self.activate_window(window, false, self.core.config.activate_action(), None);
                    }
                }
            } else if activate {
                self.update_keyboard_focus(self.core.pointer.current_location(), serial);
            }
        }

        let swallow_event = if state == ButtonState::Pressed
            && easy_key_pressed
            && let Some(target) = target
            && let Some(window) = &window
        {
            if button == BTN_LEFT {
                let start_data = PointerGrabStartData {
                    focus: Some((target, location)),
                    button,
                    location,
                };
                self.start_maybe_window_move(
                    window.clone(),
                    self.core.seat.clone(),
                    serial,
                    GrabTrigger::Pointer,
                    Some(start_data),
                );
                true
            } else if button == BTN_RIGHT {
                let start_data = PointerGrabStartData {
                    focus: Some((target, location)),
                    button,
                    location,
                };

                let edges = self
                    .core
                    .workspace_manager
                    .active_workspace()
                    .window_geometry(window)
                    .map(|geom| {
                        let location = location.to_i32_round::<i32>() - geom.loc;
                        let corner_size = Size::<_, Logical>::from(((geom.size.w / 3).max(50), (geom.size.h / 3).max(50)));
                        let x_dist = geom.size.w / 2 - (geom.size.w / 2 - location.x).abs();
                        let y_dist = geom.size.h / 2 - (geom.size.h / 2 - location.y).abs();

                        if x_dist < corner_size.w && y_dist < corner_size.h {
                            if location.x < geom.size.w / 2 {
                                if location.y < geom.size.h / 2 {
                                    ResizeEdge::TOP_LEFT
                                } else {
                                    ResizeEdge::BOTTOM_LEFT
                                }
                            } else if location.y < geom.size.h / 2 {
                                ResizeEdge::TOP_RIGHT
                            } else {
                                ResizeEdge::BOTTOM_RIGHT
                            }
                        } else if x_dist / corner_size.w < y_dist / corner_size.h {
                            if location.x < geom.size.w / 2 {
                                ResizeEdge::LEFT
                            } else {
                                ResizeEdge::RIGHT
                            }
                        } else if location.y < geom.size.h / 2 {
                            ResizeEdge::TOP
                        } else {
                            ResizeEdge::BOTTOM
                        }
                    })
                    .unwrap_or(ResizeEdge::TOP);

                self.start_maybe_window_resize(
                    window.clone(),
                    self.core.seat.clone(),
                    serial,
                    edges,
                    GrabTrigger::Pointer,
                    Some(start_data),
                );

                true
            } else if button == BTN_MIDDLE {
                self.lower_window(window, serial, None);
                true
            } else {
                false
            }
        } else {
            false
        };

        if easy_key_pressed && let Some(window) = &window {
            if state == ButtonState::Released
                && self.core.input_state.pointer.easy_key_double_click_state.clicked_for_window(
                    &self.core.ui_settings,
                    window,
                    location,
                    time.millis(),
                )
            {
                self.perform_double_click_action(window);
            }
        } else {
            self.core.input_state.pointer.easy_key_double_click_state.reset();
        }

        if !swallow_event {
            let pointer = self.core.pointer.clone();
            pointer.button(
                self,
                &ButtonEvent {
                    button,
                    state: wl_pointer::ButtonState::from(state).try_into().unwrap(),
                    serial,
                    time,
                },
            );
            pointer.frame(self);

            if state == ButtonState::Pressed
                && let Some(window) = window
            {
                self.core.update_last_user_interaction(&window);
            }
        }

        // The release has just torn down the pointer grab that kept us from moving focus, and the
        // user may never move the pointer again before typing.
        if state == ButtonState::Released {
            self.update_focus_follows_mouse();
        }
    }

    fn easy_key_pressed(&mut self) -> bool {
        if let Some(keyboard) = self.core.seat.get_keyboard() {
            let easy_key = self.core.config.easy_click();
            let modifier_mask = keyboard.with_xkb_state(self, |ctx| {
                let xkb = ctx.xkb().lock().unwrap();
                // SAFETY: 'state' won't live longer than 'xkb'.
                let state = unsafe { xkb.state() };
                state.modifier_mask()
            }) & !IGNORED_MODIFIERS;

            modifier_mask == easy_key.modifier_mask()
        } else {
            false
        }
    }

    pub(super) fn on_pointer_axis(&mut self, frame: AxisFrame) {
        let vertical_amount = frame.axis.1;
        if self.easy_key_pressed() {
            self.core.workspace_manager.reset_scroll_amount();

            let zoomed = if self.core.config.zoom_desktop()
                && let Some(output) = self
                    .core
                    .workspace_manager
                    .output_under(self.core.pointer.current_location())
                    .next()
                && let Some(zoom_state) = self.core.outputs_config.zoom_state_for_output_mut(output)
            {
                zoom_state.scrolled_for_zoom(vertical_amount);
                true
            } else {
                false
            };

            if zoomed {
                self.schedule_render();
            }
        } else {
            if let Some(output) = self
                .core
                .workspace_manager
                .output_under(self.core.pointer.current_location())
                .next()
                && let Some(zoom_state) = self.core.outputs_config.zoom_state_for_output_mut(output)
            {
                zoom_state.reset_scroll_amount();
            }

            if vertical_amount != 0.0
                && self.core.config.scroll_workspaces()
                && self
                    .core
                    .surface_under_for_workspace(
                        self.core.pointer.current_location(),
                        self.core.workspace_manager.active_workspace_index(),
                    )
                    .is_none()
            {
                self.scrolled_for_workspace_switch(vertical_amount);
            } else {
                self.core.workspace_manager.reset_scroll_amount();
            }

            let pointer = self.core.pointer.clone();
            pointer.axis(self, frame);
            pointer.frame(self);
        }
    }

    pub(super) fn on_gesture_swipe_begin(&mut self, time: InputTime, fingers: u32) {
        let serial = SERIAL_COUNTER.next_serial();
        let pointer = self.core.pointer.clone();
        pointer.gesture_swipe_begin(self, &GestureSwipeBeginEvent { serial, time, fingers });
    }

    pub(super) fn on_gesture_swipe_update(&mut self, time: InputTime, delta: Point<f64, Logical>) {
        let pointer = self.core.pointer.clone();
        pointer.gesture_swipe_update(self, &GestureSwipeUpdateEvent { time, delta });
    }

    pub(super) fn on_gesture_swipe_end(&mut self, time: InputTime, cancelled: bool) {
        let serial = SERIAL_COUNTER.next_serial();
        let pointer = self.core.pointer.clone();
        pointer.gesture_swipe_end(self, &GestureSwipeEndEvent { serial, time, cancelled });
    }

    pub(super) fn on_gesture_pinch_begin(&mut self, time: InputTime, fingers: u32) {
        let serial = SERIAL_COUNTER.next_serial();
        let pointer = self.core.pointer.clone();
        pointer.gesture_pinch_begin(self, &GesturePinchBeginEvent { serial, time, fingers });
    }

    pub(super) fn on_gesture_pinch_update(&mut self, time: InputTime, delta: Point<f64, Logical>, scale: f64, rotation: f64) {
        let pointer = self.core.pointer.clone();
        pointer.gesture_pinch_update(
            self,
            &GesturePinchUpdateEvent {
                time,
                delta,
                scale,
                rotation,
            },
        );
    }

    pub(super) fn on_gesture_pinch_end(&mut self, time: InputTime, cancelled: bool) {
        let serial = SERIAL_COUNTER.next_serial();
        let pointer = self.core.pointer.clone();
        pointer.gesture_pinch_end(self, &GesturePinchEndEvent { serial, time, cancelled });
    }

    pub(super) fn on_gesture_hold_begin(&mut self, time: InputTime, fingers: u32) {
        let serial = SERIAL_COUNTER.next_serial();
        let pointer = self.core.pointer.clone();
        pointer.gesture_hold_begin(self, &GestureHoldBeginEvent { serial, time, fingers });
    }

    pub(super) fn on_gesture_hold_end(&mut self, time: InputTime, cancelled: bool) {
        let serial = SERIAL_COUNTER.next_serial();
        let pointer = self.core.pointer.clone();
        pointer.gesture_hold_end(self, &GestureHoldEndEvent { serial, time, cancelled });
    }

    pub(in crate::core) fn warp_pointer(
        &mut self,
        location: Point<f64, Logical>,
        focus: Option<(PointerFocusTarget, Point<f64, Logical>)>,
        serial: Serial,
        time: InputTime,
    ) {
        let pointer = self.core.pointer.clone();
        pointer.motion(self, focus, &MotionEvent { location, serial, time });
        pointer.frame(self);
        self.schedule_render();
    }

    fn apply_pointer_motion(
        &mut self,
        pointer: &PointerHandle<Xfwl4State<BackendData>>,
        new_pos: Point<f64, Logical>,
        time: InputTime,
        old_under: &Option<(PointerFocusTarget, Point<f64, Logical>)>,
        constraints: &PointerConstraintState,
    ) {
        self.schedule_render();

        if constraints.locked() {
            pointer.frame(self);
        } else {
            let new_under = self.core.surface_under(new_pos);

            if constraints.confined() && pointer_leaves_confinement(new_pos, old_under, &new_under, constraints.confine_region()) {
                pointer.frame(self);
            } else {
                pointer.motion(
                    self,
                    new_under.clone(),
                    &MotionEvent {
                        location: new_pos,
                        serial: SERIAL_COUNTER.next_serial(),
                        time,
                    },
                );
                pointer.frame(self);

                let pointer_window = new_under
                    .as_ref()
                    .and_then(|(target, _)| self.core.window_for_pointer_focus_target(target));
                self.core.set_pointer_window(pointer_window);
                self.update_focus_follows_mouse();
                self.update_pointer_output();

                try_activate_pointer_constraint(pointer, new_pos, new_under);
            }
        }
    }

    // Pointer focus only ever moves in response to pointer motion, so a scene change under a
    // stationary pointer leaves it on whatever used to be there: a window mapped under the pointer
    // never gets an enter, and the click that follows goes to the old focus instead.  Sites that
    // change what is on screen set the dirty flag, and this runs once per event loop iteration to
    // settle it -- by which point the commits of that iteration have refreshed the window bboxes
    // that `surface_under()` looks at.
    //
    // The motion goes out whenever the flag is set rather than only when the focused surface
    // changes, because a surface that stays focused while it moves underneath the pointer is just
    // as wrong: a window is mapped, gets its enter, and only then acks the configure that gives it
    // decorations, which shifts the surface out from under the coordinates the client was told
    // about.  Deciding that from the focus target alone would leave the client hit-testing against
    // a stale position forever.
    //
    // A held button is an implicit grab, and focus must not move out from under it, so the flag is
    // left set until an iteration finds the pointer ungrabbed rather than being dropped on the
    // floor by whatever mapped a window mid-drag.
    pub(in crate::core) fn refresh_pointer_focus(&mut self) {
        if self.core.input_state.pointer.pointer_focus_dirty && !self.core.pointer.is_grabbed() {
            self.core.input_state.pointer.pointer_focus_dirty = false;

            let pointer = self.core.pointer.clone();
            let location = pointer.current_location();
            let under = self.core.surface_under(location);
            let constraints = check_pointer_constraints(&pointer, location, &under);

            if !constraints.locked() {
                let time = self.core.now_input();
                self.warp_pointer(location, under.clone(), SERIAL_COUNTER.next_serial(), time);

                let pointer_window = under
                    .as_ref()
                    .and_then(|(target, _)| self.core.window_for_pointer_focus_target(target));
                self.core.set_pointer_window(pointer_window);
                self.update_focus_follows_mouse();

                try_activate_pointer_constraint(&pointer, location, under);
            }
        }
    }

    // Called on every motion event and on every button release, so the common case has to stay
    // cheap: `pointer_window_needs_focus` is armed only when the pointer moves to a different
    // window, and is disarmed by the first attempt that isn't held off by a pointer grab.  The
    // retry matters because smithay installs a ClickGrab for as long as any button is held, and we
    // won't move focus while the pointer is grabbed -- so a drag that crosses a window boundary
    // would otherwise leave that window unfocused until the pointer left it and came back.  X11
    // gets this for free: the server synthesizes an EnterNotify on ungrab.
    fn update_focus_follows_mouse(&mut self) {
        if self.core.input_state.pointer.pointer_window_needs_focus
            && self.core.input_state.pointer.focus_timeout.is_none()
            && !self.core.pointer.is_grabbed()
        {
            self.core.input_state.pointer.pointer_window_needs_focus = false;

            // Hovering a window a modal is blocking hands focus to the modal instead, so compare
            // against that rather than the hovered window, or every re-entry would re-fire.
            if let Some(window) = self.core.input_state.pointer.pointer_window.clone()
                && !self.core.config.click_to_focus()
                && !window.is_override_redirect()
                && window.accepts_focus()
                && !self
                    .core
                    .window_has_keyboard_focus(&window.modal_blocker().unwrap_or_else(|| window.clone()), None)
                && self.core.layer_surface_with_exclusive_focus().is_none()
            {
                let focus_delay = self.core.config.focus_delay();
                if focus_delay > 0 {
                    self.core.input_state.pointer.focus_timeout = self
                        .core
                        .loop_handle
                        .insert_source(
                            Timer::from_duration(Duration::from_millis(focus_delay as u64)),
                            move |_, _, state| {
                                state.core.input_state.pointer.focus_timeout = None;
                                if state.core.input_state.pointer.is_pointer_window(&window) {
                                    if state.core.pointer.is_grabbed() {
                                        state.core.input_state.pointer.pointer_window_needs_focus = true;
                                    } else {
                                        state.activate_pointer_window(&window);
                                    }
                                }
                                TimeoutAction::Drop
                            },
                        )
                        .ok();
                } else {
                    self.activate_pointer_window(&window);
                }
            }
        }
    }

    fn activate_pointer_window(&mut self, window: &WindowElement) {
        let raise_on_focus = self.core.config.raise_on_focus();
        let raise_delay = self.core.config.raise_delay();
        let raise_now = raise_on_focus && raise_delay <= 0;

        self.activate_window(window, raise_now, self.core.config.activate_action(), None);

        if raise_on_focus && raise_delay > 0 {
            let window = window.clone();
            self.core.input_state.pointer.raise_timeout = self
                .core
                .loop_handle
                .insert_source(
                    Timer::from_duration(Duration::from_millis(raise_delay as u64)),
                    move |_, _, state| {
                        state.core.input_state.pointer.raise_timeout = None;
                        if !state.core.pointer.is_grabbed() {
                            state.raise_window(&window, SERIAL_COUNTER.next_serial(), true);
                        }
                        TimeoutAction::Drop
                    },
                )
                .ok();
        }
    }

    fn edge_switch_workspace(&mut self, edge: ScreenEdge, pos: Point<f64, Logical>, bbox: &Rectangle<i32, Logical>) -> Point<f64, Logical> {
        let direction = match edge {
            ScreenEdge::Left => Direction::Left,
            ScreenEdge::Right => Direction::Right,
            ScreenEdge::Top => Direction::Up,
            ScreenEdge::Bottom => Direction::Down,
        };

        if let Some(new_index) = self
            .core
            .workspace_manager
            .workspace_index_for_direction(direction, self.core.config.wrap_layout())
        {
            let bbox_f64 = bbox.to_f64();
            let warped: Point<f64, Logical> = match edge {
                ScreenEdge::Left => (bbox_f64.loc.x + bbox_f64.size.w - 2.0, pos.y).into(),
                ScreenEdge::Right => (bbox_f64.loc.x + 1.0, pos.y).into(),
                ScreenEdge::Top => (pos.x, bbox_f64.loc.y + bbox_f64.size.h - 2.0).into(),
                ScreenEdge::Bottom => (pos.x, bbox_f64.loc.y + 1.0).into(),
            };

            let move_window = self.core.grab_state.active_move_grab().map(|g| g.window());
            if let Some(window) = move_window
                && let Some((old_index, _)) = self.core.workspace_manager.workspace_for_window_with_index(&window)
                && old_index != new_index
                && let Some(current_loc) = self
                    .core
                    .grab_state
                    .wireframe()
                    .map(|wf| wf.geometry().loc)
                    .or_else(|| self.core.workspace_manager.active_workspace().window_location(&window))
                && self.move_window_to_workspace_old_new_index(&window, old_index, new_index)
            {
                let new_loc = current_loc + (warped - pos).to_i32_round();
                if let Some(wireframe) = self.core.grab_state.wireframe_mut() {
                    wireframe.update_location(new_loc);
                } else {
                    self.relocate_window(&window, new_loc);
                    self.core.queue_window_session_sync(&window);
                }
                if let Some(move_grab) = self.core.grab_state.active_move_grab() {
                    move_grab.reset_location_after_warp(warped, new_loc);
                }
            }

            self.set_active_workspace(new_index);

            warped
        } else {
            pos
        }
    }
}

impl<BackendData: Backend + 'static> Xfwl4Core<BackendData> {
    pub(in crate::core) fn output_under_pointer(&self) -> Option<smithay::output::Output> {
        let pos = self.pointer.current_location().to_i32_round();
        self.workspace_manager
            .outputs()
            .find(|o| self.workspace_manager.output_geometry(o).unwrap().contains(pos))
            .cloned()
    }

    fn output_bounding_box(&self) -> Option<Rectangle<i32, Logical>> {
        self.workspace_manager
            .outputs()
            .filter_map(|o| self.workspace_manager.output_geometry(o))
            .reduce(|acc, geo| acc.merge(geo))
    }

    fn clamp_to_outputs(&self, pos: Point<f64, Logical>, bbox: &Rectangle<i32, Logical>) -> Point<f64, Logical> {
        let bbox_f64 = bbox.to_f64();
        let clamped_x = pos.x.clamp(bbox_f64.loc.x, bbox_f64.loc.x + bbox_f64.size.w - 1.0);
        let clamped_y = pos.y.clamp(bbox_f64.loc.y, bbox_f64.loc.y + bbox_f64.size.h - 1.0);

        // Find the nearest output to snap the pointer onto, avoiding gaps between outputs.
        let nearest_output_geo = self
            .workspace_manager
            .outputs()
            .filter_map(|o| self.workspace_manager.output_geometry(o))
            .min_by_key(|geo| {
                let dx = if clamped_x < geo.loc.x as f64 {
                    (geo.loc.x as f64 - clamped_x) as i64
                } else if clamped_x >= (geo.loc.x + geo.size.w) as f64 {
                    (clamped_x - (geo.loc.x + geo.size.w - 1) as f64) as i64
                } else {
                    0
                };
                let dy = if clamped_y < geo.loc.y as f64 {
                    (geo.loc.y as f64 - clamped_y) as i64
                } else if clamped_y >= (geo.loc.y + geo.size.h) as f64 {
                    (clamped_y - (geo.loc.y + geo.size.h - 1) as f64) as i64
                } else {
                    0
                };
                dx * dx + dy * dy
            });

        if let Some(geo) = nearest_output_geo {
            let geo_f64 = geo.to_f64();
            (
                clamped_x.clamp(geo_f64.loc.x, geo_f64.loc.x + geo_f64.size.w - 1.0),
                clamped_y.clamp(geo_f64.loc.y, geo_f64.loc.y + geo_f64.size.h - 1.0),
            )
                .into()
        } else {
            (clamped_x, clamped_y).into()
        }
    }

    // Arming `pointer_window_needs_focus` here is what lets focus-follows-mouse stay cheap: the
    // evaluation is retried on every motion event until it gets one attempt in without a pointer
    // grab holding it off, and this flag is the cheap gate that keeps the rest of the checks from
    // running once that has happened.
    pub(in crate::core) fn set_pointer_window(&mut self, window: Option<WindowElement>) {
        if self.input_state.pointer.pointer_window != window {
            self.input_state.pointer.pointer_window = window;
            self.input_state.pointer.pointer_window_needs_focus = true;
            self.cancel_focus_follows_mouse_timers();
        }
    }

    pub(in crate::core) fn set_pointer_focus_dirty(&mut self) {
        self.input_state.pointer.pointer_focus_dirty = true;
        // `refresh_pointer_focus()` retries on a later event loop iteration when the pointer is
        // grabbed, so there has to be one even if nothing else wakes the loop.
        self.wake_event_loop();
    }

    pub(in crate::core) fn cancel_focus_follows_mouse_timers(&mut self) {
        if let Some(token) = self.input_state.pointer.focus_timeout.take() {
            self.loop_handle.remove(token);
        }
        if let Some(token) = self.input_state.pointer.raise_timeout.take() {
            self.loop_handle.remove(token);
        }
    }
}
