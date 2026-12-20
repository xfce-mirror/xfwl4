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

use std::{ffi::OsString, ops::ControlFlow, process::Command, time::Duration};

use calloop::{LoopHandle, RegistrationToken};
use gtk::gdk::ModifierType;
use smithay::{
    backend::input::{ButtonState, InputTime, KeyState, ProximityState, Switch, SwitchState, TabletToolTipState, TouchSlot},
    desktop::{LayerMap, LayerSurface, WindowSurfaceType, find_popup_root_surface, layer_map_for_output, space::SpaceElement},
    input::{
        keyboard::{FilterResult, KeyboardHandle, KeyboardSource, Keysym, keysyms as xkb, repeat::KeyRepeat},
        pointer::{
            AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent, GesturePinchEndEvent,
            GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent,
            GrabStartData as PointerGrabStartData, MotionEvent, PointerHandle, RelativeMotionEvent,
        },
        tablet::{TabletSeatTrait, tool as tablet_tool},
        touch::{DownEvent, UpEvent},
    },
    reexports::{
        calloop::timer::{TimeoutAction, Timer},
        wayland_server::protocol::wl_pointer,
    },
    utils::{IsAlive, Logical, Monotonic, Point, Rectangle, SERIAL_COUNTER, Serial, Size, Time},
    wayland::{
        compositor::RegionAttributes,
        input_method::InputMethodSeat,
        keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitorSeat,
        pointer_constraints::{PointerConstraint, with_pointer_constraint},
        seat::WaylandFocus,
        virtual_keyboard::VirtualKeyboardDevice,
    },
};
use tracing::{error, info};
use xkbcommon::xkb::Keycode;

use crate::{
    backend::{
        Backend, DeviceCapabilities, KeyboardInputEvent, PointerInputEvent, SwitchInputEvent, TabletInputEvent, TabletPadButtonData,
        TabletPadRingData, TabletPadStripData, TabletToolAxisData, TabletToolButtonData, TabletToolProximityData, TabletToolTipData,
        TouchInputEvent, TranslatedInput,
    },
    core::{
        config::{IGNORED_MODIFIERS, ShortcutKey, WmShortcutAction},
        cycle::SwitchScope,
        edge::{EdgeResistanceState, ScreenEdge},
        focus::{KeyboardFocusTarget, PointerFocusTarget},
        handlers::xfwl4_compositor_ui::ActionLocation,
        placement::FillMode,
        scene::SceneVisitor,
        shell::{GrabTrigger, LayerSurfaceExt, ResizeEdge, SSD, TileMode, WindowElement},
        state::{Xfwl4Core, Xfwl4State},
        util::{BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, Direction, DoubleClickState, LaptopLidState, XkbStateGdkExt},
        workspaces::Workspace,
    },
};

pub struct InputState<BackendData: Backend + 'static> {
    pointer_window: Option<WindowElement>,
    pointer_window_needs_focus: bool,
    pointer_focus_dirty: bool,
    focus_timeout: Option<RegistrationToken>,
    raise_timeout: Option<RegistrationToken>,
    edge_resistance: EdgeResistanceState,
    easy_key_double_click_state: DoubleClickState,
    last_user_interaction: Time<Monotonic>,
    virtual_keyboard_keymap_active: bool,
    key_repeat: KeyRepeat<Xfwl4State<BackendData>>,
}

#[derive(Default)]
struct PointerConstraintState {
    locked: bool,
    confined: bool,
    confine_region: Option<RegionAttributes>,
}

/// Possible results of a keyboard action
#[derive(Debug)]
pub enum KeyAction {
    Quit,
    VtSwitch(i32),
    Run(OsString, Vec<OsString>),
    WmAction(WmShortcutAction),
    None,
}

/// Which shortcuts a key event is allowed to trigger
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortcutScope {
    /// All configured shortcuts are active.
    All,
    /// VT switching and the emergency quit only.
    ReservedOnly,
}

impl<BackendData: Backend + 'static> InputState<BackendData> {
    pub(in crate::core) fn new(loop_handle: LoopHandle<'static, Xfwl4State<BackendData>>) -> Self {
        Self {
            pointer_window: None,
            pointer_window_needs_focus: false,
            pointer_focus_dirty: false,
            focus_timeout: None,
            raise_timeout: None,
            edge_resistance: EdgeResistanceState::new(),
            easy_key_double_click_state: DoubleClickState::default(),
            last_user_interaction: Time::from(Duration::ZERO),
            virtual_keyboard_keymap_active: false,
            key_repeat: KeyRepeat::new(loop_handle),
        }
    }

    pub(in crate::core) fn drive_key_repeat(
        &mut self,
        keyboard: &KeyboardHandle<Xfwl4State<BackendData>>,
        keycode: Keycode,
        state: KeyState,
        time: InputTime,
    ) {
        let repeat_keyboard = keyboard.clone();
        self.key_repeat
            .key_event(keyboard, keycode, state, time, move |state, keycode, time| {
                repeat_keyboard.input_repeat::<(), _>(state, keycode, SERIAL_COUNTER.next_serial(), time, |_, _, _| {
                    FilterResult::<()>::Forward
                });
            });
    }

    pub(in crate::core) fn stop_key_repeat(&mut self) {
        self.key_repeat.stop();
    }

    pub(in crate::core) fn is_pointer_window(&self, window: &WindowElement) -> bool {
        self.pointer_window.as_ref() == Some(window)
    }

    // Whether the user has touched anything since `when`, which is a window's own last interaction
    // time; a window that has never been interacted with can never be the most recent one.
    #[cfg(feature = "xwayland")]
    pub(in crate::core) fn user_interacted_since(&self, when: Option<Time<Monotonic>>) -> bool {
        when.is_none_or(|when| when < self.last_user_interaction)
    }
}

struct HitTestContext<'a> {
    workspace: &'a Workspace,
    layer_map: &'a LayerMap,
    pos: Point<f64, Logical>,
    output_geo: Rectangle<i32, Logical>,
    output_scale: f64,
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

enum SceneKeyboardFocusTarget {
    Window(WindowElement),
    LayerSurface(LayerSurface),
    PreservePreviousFocus,
}

struct KeyboardFocusContext<'a> {
    hit_test_context: HitTestContext<'a>,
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
    fn focused_layer_surface_allows_logout(&self) -> bool {
        const MATCHING_NAMESPACES: &[&str] = &["desktop", "desktop-icons", "xfce4-panel"];

        self.core.current_keyboard_focus().is_some_and(
            |focus| matches!(focus, KeyboardFocusTarget::LayerSurface(surface) if MATCHING_NAMESPACES.contains(&surface.namespace())),
        )
    }

    pub(in crate::core) fn process_common_key_action(&mut self, action: KeyAction, serial: Serial) {
        let focused_window = || {
            self.core.current_keyboard_focus().and_then(|focus| match focus {
                KeyboardFocusTarget::Window(w) => self.core.workspace_manager.active_workspace().find_window(|elem| elem.0 == w),
                _ => None,
            })
        };

        match action {
            KeyAction::None => (),

            KeyAction::Quit => {
                info!("Quitting.");
                self.shutdown();
            }

            KeyAction::VtSwitch(num) => {
                self.backend.switch_vt(num);
            }

            KeyAction::Run(argv0, args) => {
                info!("Starting program: {}", argv0.display());
                let activation_token = self.core.create_compositor_activation_token().to_owned();
                if let Err(err) = self.spawn_subprocess(
                    Command::new(&argv0)
                        .args(args)
                        .env("DESKTOP_STARTUP_ID", activation_token.as_str())
                        .env("XDG_ACTIVATION_TOKEN", activation_token.as_str()),
                ) {
                    error!("Failed to start program {}: {err}", argv0.display());
                }
            }

            KeyAction::WmAction(WmShortcutAction::PopupMenu) => {
                if let Some(window) = focused_window() {
                    let seat = self.core.seat.clone();
                    let pointer_location = self.core.pointer.current_location().to_i32_round();
                    self.pop_up_window_menu(&window, &seat, serial, ActionLocation::Absolute(pointer_location));
                }
            }

            KeyAction::WmAction(WmShortcutAction::CloseWindow) => {
                if let Some(window) = focused_window() {
                    self.close_window(&window);
                } else if self.core.current_keyboard_focus().is_none() || self.focused_layer_surface_allows_logout() {
                    // Nothing at all is focused (not even layer-shell or popup surfaces), so
                    // consider that as "on the desktop" and trigger xfce4-session's logout dialog.
                    self.core.request_logout();
                }
            }

            KeyAction::WmAction(WmShortcutAction::MaximizeHoriz) => {
                if let Some(window) = focused_window() {
                    if !window.maximized_with_fill(FillMode::Horizontal) {
                        self.set_window_maximized(&window, FillMode::Horizontal, None);
                    } else {
                        self.set_window_unmaximized(&window, None);
                    }
                }
            }
            KeyAction::WmAction(WmShortcutAction::MaximizeVert) => {
                if let Some(window) = focused_window() {
                    if !window.maximized_with_fill(FillMode::Vertical) {
                        self.set_window_maximized(&window, FillMode::Vertical, None);
                    } else {
                        self.set_window_unmaximized(&window, None);
                    }
                }
            }
            KeyAction::WmAction(WmShortcutAction::MaximizeWindow) => {
                if let Some(window) = focused_window() {
                    if !window.maximized_with_fill(FillMode::Both) {
                        self.set_window_maximized(&window, FillMode::Both, None);
                    } else {
                        self.set_window_unmaximized(&window, None);
                    }
                }
            }

            KeyAction::WmAction(WmShortcutAction::FillWindow) => {
                if let Some(window) = focused_window() {
                    self.fill_window(&window, FillMode::Both);
                }
            }
            KeyAction::WmAction(WmShortcutAction::FillHoriz) => {
                if let Some(window) = focused_window() {
                    self.fill_window(&window, FillMode::Horizontal);
                }
            }
            KeyAction::WmAction(WmShortcutAction::FillVert) => {
                if let Some(window) = focused_window() {
                    self.fill_window(&window, FillMode::Vertical);
                }
            }

            KeyAction::WmAction(WmShortcutAction::TileDown) => {
                if let Some(window) = focused_window() {
                    self.toggle_window_tiled(&window, TileMode::Down);
                }
            }
            KeyAction::WmAction(WmShortcutAction::TileLeft) => {
                if let Some(window) = focused_window() {
                    self.toggle_window_tiled(&window, TileMode::Left);
                }
            }
            KeyAction::WmAction(WmShortcutAction::TileRight) => {
                if let Some(window) = focused_window() {
                    self.toggle_window_tiled(&window, TileMode::Right);
                }
            }
            KeyAction::WmAction(WmShortcutAction::TileUp) => {
                if let Some(window) = focused_window() {
                    self.toggle_window_tiled(&window, TileMode::Up);
                }
            }
            KeyAction::WmAction(WmShortcutAction::TileDownLeft) => {
                if let Some(window) = focused_window() {
                    self.toggle_window_tiled(&window, TileMode::DownLeft);
                }
            }
            KeyAction::WmAction(WmShortcutAction::TileDownRight) => {
                if let Some(window) = focused_window() {
                    self.toggle_window_tiled(&window, TileMode::DownRight);
                }
            }
            KeyAction::WmAction(WmShortcutAction::TileUpLeft) => {
                if let Some(window) = focused_window() {
                    self.toggle_window_tiled(&window, TileMode::UpLeft);
                }
            }
            KeyAction::WmAction(WmShortcutAction::TileUpRight) => {
                if let Some(window) = focused_window() {
                    self.toggle_window_tiled(&window, TileMode::UpRight);
                }
            }

            KeyAction::WmAction(WmShortcutAction::ShadeWindow) => {
                if let Some(window) = focused_window() {
                    self.set_window_shaded(&window, !window.shaded());
                }
            }

            KeyAction::WmAction(WmShortcutAction::PinWindow) => {
                if let Some(window) = focused_window() {
                    self.set_window_pinned(&window, !window.pinned());
                }
            }

            KeyAction::WmAction(WmShortcutAction::ToggleFullscreen) => {
                if let Some(window) = focused_window() {
                    let is_fullscreen = window.fullscreened();
                    if is_fullscreen {
                        self.set_window_unfullscreen(&window);
                    } else {
                        self.set_window_fullscreen(&window, None);
                    }
                }
            }

            KeyAction::WmAction(WmShortcutAction::HideWindow) => {
                if let Some(window) = focused_window() {
                    self.set_window_minimized(&window);
                }
            }

            KeyAction::WmAction(WmShortcutAction::Move) => {
                if let Some(window) = focused_window() {
                    let seat = self.core.seat.clone();
                    self.start_window_move(window, seat, serial, GrabTrigger::Keyboard);
                }
            }

            KeyAction::WmAction(WmShortcutAction::Resize) => {
                if let Some(window) = focused_window() {
                    let seat = self.core.seat.clone();
                    self.start_window_resize(window, seat, serial, ResizeEdge::BOTTOM_RIGHT, GrabTrigger::Keyboard);
                }
            }

            KeyAction::WmAction(WmShortcutAction::ToggleAbove) => {
                if let Some(window) = focused_window() {
                    if window.always_on_top() {
                        self.set_window_normal_stacking(&window);
                    } else {
                        self.set_window_always_on_top(&window);
                    }
                }
            }

            KeyAction::WmAction(WmShortcutAction::LowerWindow) => {
                if let Some(window) = focused_window() {
                    self.lower_window(&window, serial, None);
                }
            }

            KeyAction::WmAction(WmShortcutAction::RaiseWindow) => {
                if let Some(window) = focused_window() {
                    self.raise_window(&window, serial, true);
                }
            }

            KeyAction::WmAction(WmShortcutAction::RaiseLowerWindow) => {
                if let Some(window) = focused_window() {
                    let workspace = self.core.workspace_manager.active_workspace_mut();
                    let is_top = workspace.visible_windows().last().is_some_and(|last| last == &window);
                    if is_top {
                        self.lower_window(&window, serial, None);
                    } else {
                        self.raise_window(&window, serial, true);
                    }
                }
            }

            KeyAction::WmAction(WmShortcutAction::UpWorkspace) => {
                if let Some(index) = self
                    .core
                    .workspace_manager
                    .workspace_index_for_direction(Direction::Up, self.core.config.wrap_layout())
                {
                    self.set_active_workspace(index);
                }
            }
            KeyAction::WmAction(WmShortcutAction::DownWorkspace) => {
                if let Some(index) = self
                    .core
                    .workspace_manager
                    .workspace_index_for_direction(Direction::Down, self.core.config.wrap_layout())
                {
                    self.set_active_workspace(index);
                }
            }
            KeyAction::WmAction(WmShortcutAction::LeftWorkspace) => {
                if let Some(index) = self
                    .core
                    .workspace_manager
                    .workspace_index_for_direction(Direction::Left, self.core.config.wrap_layout())
                {
                    self.set_active_workspace(index);
                }
            }
            KeyAction::WmAction(WmShortcutAction::RightWorkspace) => {
                if let Some(index) = self
                    .core
                    .workspace_manager
                    .workspace_index_for_direction(Direction::Right, self.core.config.wrap_layout())
                {
                    self.set_active_workspace(index);
                }
            }
            KeyAction::WmAction(WmShortcutAction::NextWorkspace) => {
                if let Some(index) = self.core.workspace_manager.next_workspace_index(self.core.config.wrap_cycle()) {
                    self.set_active_workspace(index);
                }
            }
            KeyAction::WmAction(WmShortcutAction::PrevWorkspace) => {
                if let Some(index) = self.core.workspace_manager.prev_workspace_index(self.core.config.wrap_cycle()) {
                    self.set_active_workspace(index);
                }
            }
            KeyAction::WmAction(WmShortcutAction::Workspace1) => self.toggle_active_workspace(0),
            KeyAction::WmAction(WmShortcutAction::Workspace2) => self.toggle_active_workspace(1),
            KeyAction::WmAction(WmShortcutAction::Workspace3) => self.toggle_active_workspace(2),
            KeyAction::WmAction(WmShortcutAction::Workspace4) => self.toggle_active_workspace(3),
            KeyAction::WmAction(WmShortcutAction::Workspace5) => self.toggle_active_workspace(4),
            KeyAction::WmAction(WmShortcutAction::Workspace6) => self.toggle_active_workspace(5),
            KeyAction::WmAction(WmShortcutAction::Workspace7) => self.toggle_active_workspace(6),
            KeyAction::WmAction(WmShortcutAction::Workspace8) => self.toggle_active_workspace(7),
            KeyAction::WmAction(WmShortcutAction::Workspace9) => self.toggle_active_workspace(8),
            KeyAction::WmAction(WmShortcutAction::Workspace10) => self.toggle_active_workspace(9),
            KeyAction::WmAction(WmShortcutAction::Workspace11) => self.toggle_active_workspace(10),
            KeyAction::WmAction(WmShortcutAction::Workspace12) => self.toggle_active_workspace(11),
            KeyAction::WmAction(WmShortcutAction::AddWorkspace) => self.append_workspace(),
            KeyAction::WmAction(WmShortcutAction::AddAdjacentWorkspace) => {
                let cur_num = self.core.workspace_manager.active_workspace_index();
                self.insert_workspace(cur_num + 1);
            }
            KeyAction::WmAction(WmShortcutAction::DelWorkspace) => {
                let n_workspaces = self.core.workspace_manager.workspaces().len() as u32;
                self.remove_workspace(n_workspaces - 1);
            }
            KeyAction::WmAction(WmShortcutAction::DelActiveWorkspace) => {
                let cur_num = self.core.workspace_manager.active_workspace_index();
                self.remove_workspace(cur_num);
            }
            KeyAction::WmAction(WmShortcutAction::MoveUpWorkspace) => {
                if let Some(window) = focused_window()
                    && let Some(new_index) = self.move_window_to_workspace_in_direction(&window, Direction::Up)
                {
                    self.set_active_workspace(new_index);
                }
            }
            KeyAction::WmAction(WmShortcutAction::MoveDownWorkspace) => {
                if let Some(window) = focused_window()
                    && let Some(new_index) = self.move_window_to_workspace_in_direction(&window, Direction::Down)
                {
                    self.set_active_workspace(new_index);
                }
            }
            KeyAction::WmAction(WmShortcutAction::MoveLeftWorkspace) => {
                if let Some(window) = focused_window()
                    && let Some(new_index) = self.move_window_to_workspace_in_direction(&window, Direction::Left)
                {
                    self.set_active_workspace(new_index);
                }
            }
            KeyAction::WmAction(WmShortcutAction::MoveRightWorkspace) => {
                if let Some(window) = focused_window()
                    && let Some(new_index) = self.move_window_to_workspace_in_direction(&window, Direction::Right)
                {
                    self.set_active_workspace(new_index);
                }
            }
            KeyAction::WmAction(WmShortcutAction::MovePrevWorkspace) => {
                if let Some(window) = focused_window()
                    && let Some(new_index) = self.move_window_to_previous_workspace(&window)
                {
                    self.set_active_workspace(new_index);
                }
            }
            KeyAction::WmAction(WmShortcutAction::MoveNextWorkspace) => {
                if let Some(window) = focused_window()
                    && let Some(new_index) = self.move_window_to_next_workspace(&window)
                {
                    self.set_active_workspace(new_index);
                }
            }
            KeyAction::WmAction(WmShortcutAction::MoveWorkspace1) => {
                if let Some(window) = focused_window()
                    && self.move_window_to_workspace_index(&window, 0)
                {
                    self.set_active_workspace(0);
                }
            }
            KeyAction::WmAction(WmShortcutAction::MoveWorkspace2) => {
                if let Some(window) = focused_window()
                    && self.move_window_to_workspace_index(&window, 1)
                {
                    self.set_active_workspace(1);
                }
            }
            KeyAction::WmAction(WmShortcutAction::MoveWorkspace3) => {
                if let Some(window) = focused_window()
                    && self.move_window_to_workspace_index(&window, 2)
                {
                    self.set_active_workspace(2);
                }
            }
            KeyAction::WmAction(WmShortcutAction::MoveWorkspace4) => {
                if let Some(window) = focused_window()
                    && self.move_window_to_workspace_index(&window, 3)
                {
                    self.set_active_workspace(3);
                }
            }
            KeyAction::WmAction(WmShortcutAction::MoveWorkspace5) => {
                if let Some(window) = focused_window()
                    && self.move_window_to_workspace_index(&window, 4)
                {
                    self.set_active_workspace(4);
                }
            }
            KeyAction::WmAction(WmShortcutAction::MoveWorkspace6) => {
                if let Some(window) = focused_window()
                    && self.move_window_to_workspace_index(&window, 5)
                {
                    self.set_active_workspace(5);
                }
            }
            KeyAction::WmAction(WmShortcutAction::MoveWorkspace7) => {
                if let Some(window) = focused_window()
                    && self.move_window_to_workspace_index(&window, 6)
                {
                    self.set_active_workspace(6);
                }
            }
            KeyAction::WmAction(WmShortcutAction::MoveWorkspace8) => {
                if let Some(window) = focused_window()
                    && self.move_window_to_workspace_index(&window, 7)
                {
                    self.set_active_workspace(7);
                }
            }
            KeyAction::WmAction(WmShortcutAction::MoveWorkspace9) => {
                if let Some(window) = focused_window()
                    && self.move_window_to_workspace_index(&window, 8)
                {
                    self.set_active_workspace(8);
                }
            }
            KeyAction::WmAction(WmShortcutAction::MoveWorkspace10) => {
                if let Some(window) = focused_window()
                    && self.move_window_to_workspace_index(&window, 9)
                {
                    self.set_active_workspace(9);
                }
            }

            KeyAction::WmAction(WmShortcutAction::MoveWorkspace11) => {
                if let Some(window) = focused_window()
                    && self.move_window_to_workspace_index(&window, 10)
                {
                    self.set_active_workspace(10);
                }
            }
            KeyAction::WmAction(WmShortcutAction::MoveWorkspace12) => {
                if let Some(window) = focused_window()
                    && self.move_window_to_workspace_index(&window, 11)
                {
                    self.set_active_workspace(11);
                }
            }

            KeyAction::WmAction(WmShortcutAction::MoveToMonitorDown) => {
                if let Some(window) = focused_window() {
                    self.move_window_to_output_in_direction(&window, Direction::Down);
                }
            }
            KeyAction::WmAction(WmShortcutAction::MoveToMonitorLeft) => {
                if let Some(window) = focused_window() {
                    self.move_window_to_output_in_direction(&window, Direction::Left);
                }
            }
            KeyAction::WmAction(WmShortcutAction::MoveToMonitorRight) => {
                tracing::debug!("move to monitor right");
                if let Some(window) = focused_window() {
                    self.move_window_to_output_in_direction(&window, Direction::Right);
                }
            }
            KeyAction::WmAction(WmShortcutAction::MoveToMonitorUp) => {
                if let Some(window) = focused_window() {
                    self.move_window_to_output_in_direction(&window, Direction::Up);
                }
            }

            KeyAction::WmAction(WmShortcutAction::CycleWindows) => self.create_tabwin(false),
            KeyAction::WmAction(WmShortcutAction::CycleReverseWindows) => self.create_tabwin(true),

            KeyAction::WmAction(WmShortcutAction::ShowDesktop) => self.toggle_show_desktop(),

            KeyAction::WmAction(WmShortcutAction::SwitchApplication) => {
                if let Some(window) = focused_window() {
                    self.switch_to_window(&window, SwitchScope::DifferentApplication);
                }
            }
            KeyAction::WmAction(WmShortcutAction::SwitchWindow) => {
                if let Some(window) = focused_window() {
                    self.switch_to_window(&window, SwitchScope::SameApplication);
                }
            }

            KeyAction::WmAction(
                WmShortcutAction::Cancel | WmShortcutAction::Up | WmShortcutAction::Down | WmShortcutAction::Left | WmShortcutAction::Right,
            ) => {
                // I'm pretty sure we should never get here, as up/down/left/right/cancel are
                // explicitly ignored by the keyboard shortcut handler.  These are only used in
                // special circumstances like tabwin navigation and keyboard-interactive
                // move/resize.
                tracing::debug!("Got {action:?}, which is unexpected here");
            }
        }
    }

    // If the key is pressed and triggered a action we will not forward the key to the client.
    // Additionally add the key to the suppressed keys so that we can decide on a release if the
    // key should be forwarded to the client or not.
    pub(in crate::core) fn resolve_key_action(
        &mut self,
        state: KeyState,
        keycode: Keycode,
        keysym: Keysym,
        raw_keysym: Option<Keysym>,
        modifier_mask: ModifierType,
        scope: ShortcutScope,
    ) -> Option<KeyAction> {
        if state == KeyState::Pressed {
            let action = self
                .process_keyboard_shortcut(modifier_mask, keysym, scope)
                .or_else(|| raw_keysym.and_then(|rk| self.process_keyboard_shortcut(modifier_mask, rk, scope)));

            if action.is_some() {
                self.core.shortcuts_state.suppress_key(keysym);
            }

            if matches!(
                action,
                Some(KeyAction::WmAction(
                    WmShortcutAction::CycleWindows | WmShortcutAction::CycleReverseWindows
                ))
            ) {
                self.core.cycling_state.set_pending_cycle_key(keysym, keycode);
            }

            action
        } else if self.core.shortcuts_state.unsuppress_key(keysym) {
            Some(KeyAction::None)
        } else {
            None
        }
    }

    // An inhibitor only applies while its surface has the seat's keyboard focus, so a popup of an
    // inhibiting window keeps the inhibitor in effect via its root surface.
    pub(in crate::core) fn shortcuts_inhibited(&self) -> bool {
        self.core
            .current_keyboard_focus()
            .and_then(|focus| {
                let (surface, root) = match focus {
                    KeyboardFocusTarget::Window(window) => (window.wl_surface().map(|surface| surface.into_owned()), None),
                    KeyboardFocusTarget::LayerSurface(layer) => (Some(layer.wl_surface().clone()), None),
                    KeyboardFocusTarget::Popup(popup) => (Some(popup.wl_surface().clone()), find_popup_root_surface(&popup).ok()),
                    KeyboardFocusTarget::LockSurface(_) => (None, None),
                };

                surface
                    .and_then(|surface| self.core.seat.keyboard_shortcuts_inhibitor_for_surface(&surface))
                    .or_else(|| root.and_then(|root| self.core.seat.keyboard_shortcuts_inhibitor_for_surface(&root)))
            })
            .map(|inhibitor| inhibitor.is_active())
            .unwrap_or(false)
    }

    pub(in crate::core) fn on_keyboard_key(&mut self, keycode: u32, state: KeyState, time: InputTime, serial: Serial) -> KeyAction {
        self.restore_configured_keymap();
        self.on_keyboard_key_from_source(KeyboardSource::MAIN, keycode, state, time, serial)
    }

    pub(in crate::core) fn current_shortcut_scope(&self) -> ShortcutScope {
        if self.core.session_is_locked() || self.layer_surface_with_exclusive_focus().is_some() || self.shortcuts_inhibited() {
            ShortcutScope::ReservedOnly
        } else {
            ShortcutScope::All
        }
    }

    pub(in crate::core) fn on_keyboard_key_from_source(
        &mut self,
        source: KeyboardSource,
        keycode: u32,
        state: KeyState,
        time: InputTime,
        serial: Serial,
    ) -> KeyAction {
        let keycode = Keycode::new(keycode);
        let keyboard = self.core.seat.get_keyboard().unwrap();
        let scope = self.current_shortcut_scope();
        let session_locked = self.core.session_is_locked();
        if !session_locked {
            tracing::trace!(?keycode, ?state, "key");
        }

        if session_locked
            && keyboard
                .current_focus()
                .is_none_or(|focus| !self.core.session_lock_owns_focus_target(&focus))
        {
            let new_focus = self
                .core
                .workspace_manager
                .outputs()
                .find_map(|output| self.core.session_lock_wl_surface_for_output(output))
                .map(|surface| KeyboardFocusTarget::LockSurface(surface.clone()));
            self.update_focus_target(new_focus, serial, None);
        }

        let modifier_mask = keyboard.with_xkb_state(self, |ctx| {
            let xkb = ctx.xkb().lock().unwrap();
            // SAFETY: I won't hold this reference longer than the Xkb instance above.
            let state = unsafe { xkb.state() };

            state.gdk_modifier_mask()
        });

        if session_locked && keyboard.is_grabbed() {
            // This can happen if an IME re-grabs after the session becomes locked.  Smithay
            // doesn't let us intercept that in the associated protocol handler.  It would be nice
            // to support IMEs for password input while locked, but we have no way of knowing right
            // now if we can trust the application to be a real, trusted IME, or something that
            // wants to log keystrokes.
            keyboard.unset_grab(self);
        }

        let pressed_before = keyboard.pressed_keys().contains(&keycode);
        let intercepted = keyboard.input_from_source(source, self, keycode, state, serial, time, |data, modifiers, handle| {
            let keysym = handle.modified_sym();
            let raw_keysym = handle.raw_latin_sym_or_raw_current_sym();

            tracing::trace!(
                ?state,
                mods = ?modifiers,
                keysym = ::xkbcommon::xkb::keysym_get_name(keysym),
                "keysym"
            );

            data.resolve_key_action(state, keycode, keysym, raw_keysym, modifier_mask, scope)
                .map_or(FilterResult::Forward, FilterResult::Intercept)
        });
        let pressed_after = keyboard.pressed_keys().contains(&keycode);

        if intercepted.is_none() && pressed_before != pressed_after {
            self.core.input_state.drive_key_repeat(&keyboard, keycode, state, time);
        }

        let action = intercepted.unwrap_or(KeyAction::None);

        if matches!(action, KeyAction::None)
            && let Some(KeyboardFocusTarget::Window(window)) = self.core.current_keyboard_focus()
            && let Some(window) = self.core.workspace_manager.active_workspace().find_window(|elem| elem.0 == window)
        {
            self.core.update_last_user_interaction(&window);
        }

        action
    }

    pub(in crate::core) fn activate_virtual_keyboard_keymap(&mut self, device: &VirtualKeyboardDevice) {
        if let Some(keymap) = device.keymap()
            && let Some(keyboard) = self.core.seat.get_keyboard()
            && keyboard.keymap_file().id() != keymap.id()
        {
            match keyboard.set_keymap_from_keymap_file(self, keymap) {
                Ok(()) => self.core.input_state.virtual_keyboard_keymap_active = true,
                Err(err) => tracing::warn!("Failed to apply virtual keyboard keymap: {err}"),
            }
        }
    }

    pub(in crate::core) fn restore_configured_keymap(&mut self) {
        if self.core.input_state.virtual_keyboard_keymap_active {
            self.core.input_state.virtual_keyboard_keymap_active = false;
            self.apply_keyboard_layout(true);
        }
    }

    pub(in crate::core) fn on_pointer_motion_relative(
        &mut self,
        delta: Point<f64, Logical>,
        delta_unaccel: Point<f64, Logical>,
        time: InputTime,
    ) {
        if let Some(output_bbox) = self.output_bounding_box() {
            let pointer_location = self.core.pointer.current_location();
            let pointer = self.core.pointer.clone();
            let under = self.surface_under(pointer_location);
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
            let clamped = self.clamp_to_outputs(unclamped, &output_bbox);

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
                && let Some(edge) = self.core.input_state.edge_resistance.update(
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

    pub(in crate::core) fn on_pointer_motion_absolute(&mut self, position: Point<f64, Logical>, time: InputTime) {
        if let Some(bbox) = self.output_bounding_box() {
            let old_pos = self.core.pointer.current_location();
            let new_pos = self.clamp_to_outputs(
                Point::<f64, Logical>::new(
                    position.x * bbox.size.w as f64 + bbox.loc.x as f64,
                    position.y * bbox.size.h as f64 + bbox.loc.y as f64,
                ),
                &bbox,
            );
            let pointer = self.core.pointer.clone();
            let old_under = self.surface_under(old_pos);
            let constraints = check_pointer_constraints(&pointer, old_pos, &old_under);

            self.apply_pointer_motion(&pointer, new_pos, time, &old_under, &constraints);
        }
    }

    pub(in crate::core) fn on_pointer_button(&mut self, button: u32, state: ButtonState, time: InputTime) {
        let serial = SERIAL_COUNTER.next_serial();

        let location = self.core.pointer.current_location();
        let (target, window) = self
            .surface_under(location)
            .and_then(|(target, _)| self.window_for_pointer_focus_target(&target).map(|window| (target, window)))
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
                        || (self.core.config.raise_on_focus() && !self.window_has_keyboard_focus(window, None));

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
                && self.core.input_state.easy_key_double_click_state.clicked_for_window(
                    &self.core.ui_settings,
                    window,
                    location,
                    time.millis(),
                )
            {
                self.perform_double_click_action(window);
            }
        } else {
            self.core.input_state.easy_key_double_click_state.reset();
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
                state.gdk_modifier_mask()
            }) & !IGNORED_MODIFIERS;

            modifier_mask == easy_key.modifier_mask()
        } else {
            false
        }
    }

    pub(in crate::core) fn on_pointer_axis(&mut self, frame: AxisFrame) {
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

    pub(in crate::core) fn on_gesture_swipe_begin(&mut self, time: InputTime, fingers: u32) {
        let serial = SERIAL_COUNTER.next_serial();
        let pointer = self.core.pointer.clone();
        pointer.gesture_swipe_begin(self, &GestureSwipeBeginEvent { serial, time, fingers });
    }

    pub(in crate::core) fn on_gesture_swipe_update(&mut self, time: InputTime, delta: Point<f64, Logical>) {
        let pointer = self.core.pointer.clone();
        pointer.gesture_swipe_update(self, &GestureSwipeUpdateEvent { time, delta });
    }

    pub(in crate::core) fn on_gesture_swipe_end(&mut self, time: InputTime, cancelled: bool) {
        let serial = SERIAL_COUNTER.next_serial();
        let pointer = self.core.pointer.clone();
        pointer.gesture_swipe_end(self, &GestureSwipeEndEvent { serial, time, cancelled });
    }

    pub(in crate::core) fn on_gesture_pinch_begin(&mut self, time: InputTime, fingers: u32) {
        let serial = SERIAL_COUNTER.next_serial();
        let pointer = self.core.pointer.clone();
        pointer.gesture_pinch_begin(self, &GesturePinchBeginEvent { serial, time, fingers });
    }

    pub(in crate::core) fn on_gesture_pinch_update(&mut self, time: InputTime, delta: Point<f64, Logical>, scale: f64, rotation: f64) {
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

    pub(in crate::core) fn on_gesture_pinch_end(&mut self, time: InputTime, cancelled: bool) {
        let serial = SERIAL_COUNTER.next_serial();
        let pointer = self.core.pointer.clone();
        pointer.gesture_pinch_end(self, &GesturePinchEndEvent { serial, time, cancelled });
    }

    pub(in crate::core) fn on_gesture_hold_begin(&mut self, time: InputTime, fingers: u32) {
        let serial = SERIAL_COUNTER.next_serial();
        let pointer = self.core.pointer.clone();
        pointer.gesture_hold_begin(self, &GestureHoldBeginEvent { serial, time, fingers });
    }

    pub(in crate::core) fn on_gesture_hold_end(&mut self, time: InputTime, cancelled: bool) {
        let serial = SERIAL_COUNTER.next_serial();
        let pointer = self.core.pointer.clone();
        pointer.gesture_hold_end(self, &GestureHoldEndEvent { serial, time, cancelled });
    }

    pub(in crate::core) fn on_touch_down(
        &mut self,
        slot: TouchSlot,
        position: Point<f64, Logical>,
        assigned_monitor: Option<&str>,
        time: InputTime,
    ) {
        if let Some(handle) = self.core.seat.get_touch()
            && let Some(touch_location) = self.absolute_location_from_normalized(position, assigned_monitor)
        {
            let serial = SERIAL_COUNTER.next_serial();
            self.update_keyboard_focus(touch_location, serial);
            let under = self.surface_under(touch_location);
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
                    PointerFocusTarget::WlSurface(surface) => self.window_for_surface(&surface),
                    #[cfg(feature = "xwayland")]
                    PointerFocusTarget::X11Surface(surface) => self.core.x11_find_window_for_surface(&surface),
                    PointerFocusTarget::SSD(SSD(window)) => Some(window),
                }
            {
                self.core.update_last_user_interaction(&window);
            }
        }
    }

    pub(in crate::core) fn on_touch_up(&mut self, slot: TouchSlot, time: InputTime) {
        if let Some(handle) = self.core.seat.get_touch() {
            let serial = SERIAL_COUNTER.next_serial();
            handle.up(self, &UpEvent { slot, serial, time })
        }
    }

    pub(in crate::core) fn on_touch_motion(
        &mut self,
        slot: TouchSlot,
        position: Point<f64, Logical>,
        assigned_monitor: Option<&str>,
        time: InputTime,
    ) {
        if let Some(handle) = self.core.seat.get_touch()
            && let Some(touch_location) = self.absolute_location_from_normalized(position, assigned_monitor)
        {
            let under = self.surface_under(touch_location);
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

    pub(in crate::core) fn on_touch_frame(&mut self) {
        if let Some(handle) = self.core.seat.get_touch() {
            handle.frame(self);
        }
    }

    pub(in crate::core) fn on_touch_cancel(&mut self) {
        if let Some(handle) = self.core.seat.get_touch() {
            handle.cancel(self);
        }
    }

    pub(in crate::core) fn on_tablet_tool_proximity(&mut self, data: TabletToolProximityData) {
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

        if let Some(pointer_location) = self.absolute_location_from_normalized(position, None) {
            let under = self.surface_under(pointer_location);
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

    pub(in crate::core) fn on_tablet_tool_axis(&mut self, data: TabletToolAxisData) {
        let TabletToolAxisData {
            descriptor,
            position,
            axis,
            time,
        } = data;
        let tablet_seat = self.core.seat.tablet_seat();

        if let Some(pointer_location) = self.absolute_location_from_normalized(position, None) {
            let pointer = self.core.pointer.clone();
            let under = self.surface_under(pointer_location);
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

    pub(in crate::core) fn on_tablet_tool_tip(&mut self, data: TabletToolTipData) {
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

    pub(in crate::core) fn on_tablet_tool_button(&mut self, data: TabletToolButtonData) {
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

    pub(in crate::core) fn on_tablet_pad_button(&mut self, data: TabletPadButtonData) {
        tracing::trace!(?data, "tablet pad button");
        // TODO: smithay does not yet support wp_tablet_pad_v2
    }

    pub(in crate::core) fn on_tablet_pad_ring(&mut self, data: TabletPadRingData) {
        tracing::trace!(?data, "tablet pad ring");
        // TODO: smithay does not yet support wp_tablet_pad_v2
    }

    pub(in crate::core) fn on_tablet_pad_strip(&mut self, data: TabletPadStripData) {
        tracing::trace!(?data, "tablet pad strip");
        // TODO: smithay does not yet support wp_tablet_pad_v2
    }

    pub(in crate::core) fn on_switch(&mut self, switch: Switch, state: SwitchState) {
        if switch == Switch::Lid {
            self.core.update_laptop_lid_state(match state {
                SwitchState::On => LaptopLidState::Closed,
                SwitchState::Off => LaptopLidState::Open,
            });
        }
    }

    pub(in crate::core) fn on_device_added(&mut self, caps: DeviceCapabilities) {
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

    pub(in crate::core) fn on_device_removed(&mut self, caps: DeviceCapabilities) {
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

    pub(crate) fn dispatch_translated_input(&mut self, input: TranslatedInput) -> KeyAction {
        match &input {
            TranslatedInput::DeviceAdded(_) | TranslatedInput::DeviceRemoved(_) => {}
            _ => self.core.notify_activity(&self.core.seat.clone()),
        }

        match input {
            TranslatedInput::Keyboard(KeyboardInputEvent::Key { keycode, state, time }) => {
                let serial = SERIAL_COUNTER.next_serial();
                let action = self.on_keyboard_key(keycode, state, time, serial);
                self.process_common_key_action(action, serial);
                KeyAction::None
            }
            TranslatedInput::Pointer(PointerInputEvent::MotionRelative {
                delta,
                delta_unaccel,
                time,
            }) => {
                self.on_pointer_motion_relative(delta, delta_unaccel, time);
                KeyAction::None
            }
            TranslatedInput::Pointer(PointerInputEvent::MotionAbsolute { position, time }) => {
                self.on_pointer_motion_absolute(position, time);
                KeyAction::None
            }
            TranslatedInput::Pointer(PointerInputEvent::Button { button, state, time }) => {
                self.on_pointer_button(button, state, time);
                KeyAction::None
            }
            TranslatedInput::Pointer(PointerInputEvent::Axis { frame }) => {
                self.on_pointer_axis(frame);
                KeyAction::None
            }
            TranslatedInput::Pointer(PointerInputEvent::GestureSwipeBegin { time, fingers }) => {
                self.on_gesture_swipe_begin(time, fingers);
                KeyAction::None
            }
            TranslatedInput::Pointer(PointerInputEvent::GestureSwipeUpdate { time, delta }) => {
                self.on_gesture_swipe_update(time, delta);
                KeyAction::None
            }
            TranslatedInput::Pointer(PointerInputEvent::GestureSwipeEnd { time, cancelled }) => {
                self.on_gesture_swipe_end(time, cancelled);
                KeyAction::None
            }
            TranslatedInput::Pointer(PointerInputEvent::GesturePinchBegin { time, fingers }) => {
                self.on_gesture_pinch_begin(time, fingers);
                KeyAction::None
            }
            TranslatedInput::Pointer(PointerInputEvent::GesturePinchUpdate {
                time,
                delta,
                scale,
                rotation,
            }) => {
                self.on_gesture_pinch_update(time, delta, scale, rotation);
                KeyAction::None
            }
            TranslatedInput::Pointer(PointerInputEvent::GesturePinchEnd { time, cancelled }) => {
                self.on_gesture_pinch_end(time, cancelled);
                KeyAction::None
            }
            TranslatedInput::Pointer(PointerInputEvent::GestureHoldBegin { time, fingers }) => {
                self.on_gesture_hold_begin(time, fingers);
                KeyAction::None
            }
            TranslatedInput::Pointer(PointerInputEvent::GestureHoldEnd { time, cancelled }) => {
                self.on_gesture_hold_end(time, cancelled);
                KeyAction::None
            }
            TranslatedInput::Touch(TouchInputEvent::Down {
                slot,
                position,
                assigned_monitor,
                time,
            }) => {
                self.on_touch_down(slot, position, assigned_monitor.as_deref(), time);
                KeyAction::None
            }
            TranslatedInput::Touch(TouchInputEvent::Up { slot, time }) => {
                self.on_touch_up(slot, time);
                KeyAction::None
            }
            TranslatedInput::Touch(TouchInputEvent::Motion {
                slot,
                position,
                assigned_monitor,
                time,
            }) => {
                self.on_touch_motion(slot, position, assigned_monitor.as_deref(), time);
                KeyAction::None
            }
            TranslatedInput::Touch(TouchInputEvent::Frame) => {
                self.on_touch_frame();
                KeyAction::None
            }
            TranslatedInput::Touch(TouchInputEvent::Cancel) => {
                self.on_touch_cancel();
                KeyAction::None
            }
            TranslatedInput::Tablet(TabletInputEvent::ToolProximity(data)) => {
                self.on_tablet_tool_proximity(data);
                KeyAction::None
            }
            TranslatedInput::Tablet(TabletInputEvent::ToolAxis(data)) => {
                self.on_tablet_tool_axis(data);
                KeyAction::None
            }
            TranslatedInput::Tablet(TabletInputEvent::ToolTip(data)) => {
                self.on_tablet_tool_tip(data);
                KeyAction::None
            }
            TranslatedInput::Tablet(TabletInputEvent::ToolButton(data)) => {
                self.on_tablet_tool_button(data);
                KeyAction::None
            }
            TranslatedInput::Tablet(TabletInputEvent::PadButton(data)) => {
                self.on_tablet_pad_button(data);
                KeyAction::None
            }
            TranslatedInput::Tablet(TabletInputEvent::PadRing(data)) => {
                self.on_tablet_pad_ring(data);
                KeyAction::None
            }
            TranslatedInput::Tablet(TabletInputEvent::PadStrip(data)) => {
                self.on_tablet_pad_strip(data);
                KeyAction::None
            }
            TranslatedInput::Switch(SwitchInputEvent { switch, state }) => {
                self.on_switch(switch, state);
                KeyAction::None
            }
            TranslatedInput::DeviceAdded(caps) => {
                self.on_device_added(caps);
                KeyAction::None
            }
            TranslatedInput::DeviceRemoved(caps) => {
                self.on_device_removed(caps);
                KeyAction::None
            }
        }
    }

    pub(in crate::core) fn update_keyboard_focus(&mut self, location: Point<f64, Logical>, serial: Serial) {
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

    pub(in crate::core) fn surface_under(&self, pos: Point<f64, Logical>) -> Option<(PointerFocusTarget, Point<f64, Logical>)> {
        self.surface_under_for_workspace(pos, self.core.workspace_manager.active_workspace_index())
    }

    pub(in crate::core) fn surface_under_for_workspace(
        &self,
        pos: Point<f64, Logical>,
        workspace_num: u32,
    ) -> Option<(PointerFocusTarget, Point<f64, Logical>)> {
        let output_for_pos = || {
            self.core.workspace_manager.outputs().find(|o| {
                let geometry = self.core.workspace_manager.output_geometry(o).unwrap();
                geometry.contains(pos.to_i32_round())
            })
        };

        if self.core.session_is_locked() {
            output_for_pos()
                .and_then(|output| self.core.workspace_manager.output_geometry(output).map(|geom| (output, geom)))
                .and_then(|(output, geom)| {
                    self.core
                        .session_lock_wl_surface_for_output(output)
                        .map(|surface| (PointerFocusTarget::WlSurface(surface.clone()), geom.loc.to_f64()))
                })
        } else if let Some(workspace) = self.core.workspace_manager.workspaces().get(workspace_num as usize)
            && let Some(output) = output_for_pos()
            && let Some(output_geo) = self.core.workspace_manager.output_geometry(output)
        {
            let layer_map = layer_map_for_output(output);
            let mut hit_test_context = HitTestContext {
                workspace,
                layer_map: &layer_map,
                pos,
                output_geo,
                output_scale: output.current_scale().fractional_scale(),
            };
            hit_test_context.walk_scene(workspace, &layer_map, output, self.core.grab_state.active_popup_grab_root())
        } else {
            None
        }
    }

    pub(in crate::core) fn output_under_pointer(&self) -> Option<smithay::output::Output> {
        let pos = self.core.pointer.current_location().to_i32_round();
        self.core
            .workspace_manager
            .outputs()
            .find(|o| self.core.workspace_manager.output_geometry(o).unwrap().contains(pos))
            .cloned()
    }

    pub(crate) fn release_all_keys(&mut self) {
        self.core.input_state.stop_key_repeat();
        self.core.shortcuts_state.clear_suppressed_keys();
        let keyboard = self.core.seat.get_keyboard().unwrap();
        let time = self.core.now_input();
        for keycode in keyboard.pressed_keys() {
            keyboard.input(self, keycode, KeyState::Released, SERIAL_COUNTER.next_serial(), time, |_, _, _| {
                FilterResult::Forward::<bool>
            });
        }
    }

    fn absolute_location_from_normalized(
        &self,
        position: Point<f64, Logical>,
        assigned_monitor: Option<&str>,
    ) -> Option<Point<f64, Logical>> {
        let output = assigned_monitor
            .and_then(|edid_hash| self.core.outputs_config.enabled_output_for_edid_hash(edid_hash))
            .filter(|output| self.core.workspace_manager.output_geometry(output).is_some())
            .or_else(|| {
                self.core
                    .workspace_manager
                    .outputs()
                    .find(|output| output.name().starts_with("eDP"))
                    .or_else(|| self.core.workspace_manager.outputs().next())
                    .cloned()
            })?;
        let output_geometry = self.core.workspace_manager.output_geometry(&output)?;
        let transform = output.current_transform();
        let size = transform.invert().transform_size(output_geometry.size);
        let scaled = Point::<f64, Logical>::from((position.x * size.w as f64, position.y * size.h as f64));
        Some(transform.transform_point_in(scaled, &size.to_f64()) + output_geometry.loc.to_f64())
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

        if constraints.locked {
            pointer.frame(self);
        } else {
            let new_under = self.surface_under(new_pos);

            if constraints.confined && pointer_leaves_confinement(new_pos, old_under, &new_under, &constraints.confine_region) {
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
                    .and_then(|(target, _)| self.window_for_pointer_focus_target(target));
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
        if self.core.input_state.pointer_focus_dirty && !self.core.pointer.is_grabbed() {
            self.core.input_state.pointer_focus_dirty = false;

            let pointer = self.core.pointer.clone();
            let location = pointer.current_location();
            let under = self.surface_under(location);
            let constraints = check_pointer_constraints(&pointer, location, &under);

            if !constraints.locked {
                let time = self.core.now_input();
                self.warp_pointer(location, under.clone(), SERIAL_COUNTER.next_serial(), time);

                let pointer_window = under.as_ref().and_then(|(target, _)| self.window_for_pointer_focus_target(target));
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
        if self.core.input_state.pointer_window_needs_focus
            && self.core.input_state.focus_timeout.is_none()
            && !self.core.pointer.is_grabbed()
        {
            self.core.input_state.pointer_window_needs_focus = false;

            // Hovering a window a modal is blocking hands focus to the modal instead, so compare
            // against that rather than the hovered window, or every re-entry would re-fire.
            if let Some(window) = self.core.input_state.pointer_window.clone()
                && !self.core.config.click_to_focus()
                && !window.is_override_redirect()
                && window.accepts_focus()
                && !self.window_has_keyboard_focus(&window.modal_blocker().unwrap_or_else(|| window.clone()), None)
                && self.layer_surface_with_exclusive_focus().is_none()
            {
                let focus_delay = self.core.config.focus_delay();
                if focus_delay > 0 {
                    self.core.input_state.focus_timeout = self
                        .core
                        .loop_handle
                        .insert_source(
                            Timer::from_duration(Duration::from_millis(focus_delay as u64)),
                            move |_, _, state| {
                                state.core.input_state.focus_timeout = None;
                                if state.core.input_state.is_pointer_window(&window) {
                                    if state.core.pointer.is_grabbed() {
                                        state.core.input_state.pointer_window_needs_focus = true;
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
            self.core.input_state.raise_timeout = self
                .core
                .loop_handle
                .insert_source(
                    Timer::from_duration(Duration::from_millis(raise_delay as u64)),
                    move |_, _, state| {
                        state.core.input_state.raise_timeout = None;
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

    fn output_bounding_box(&self) -> Option<Rectangle<i32, Logical>> {
        self.core
            .workspace_manager
            .outputs()
            .filter_map(|o| self.core.workspace_manager.output_geometry(o))
            .reduce(|acc, geo| acc.merge(geo))
    }

    fn clamp_to_outputs(&self, pos: Point<f64, Logical>, bbox: &Rectangle<i32, Logical>) -> Point<f64, Logical> {
        let bbox_f64 = bbox.to_f64();
        let clamped_x = pos.x.clamp(bbox_f64.loc.x, bbox_f64.loc.x + bbox_f64.size.w - 1.0);
        let clamped_y = pos.y.clamp(bbox_f64.loc.y, bbox_f64.loc.y + bbox_f64.size.h - 1.0);

        // Find the nearest output to snap the pointer onto, avoiding gaps between outputs.
        let nearest_output_geo = self
            .core
            .workspace_manager
            .outputs()
            .filter_map(|o| self.core.workspace_manager.output_geometry(o))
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

    pub(in crate::core) fn resolve_configured_wm_shortcut_action(
        &self,
        modifier_mask: ModifierType,
        keysym: Keysym,
    ) -> Option<WmShortcutAction> {
        let modifier_mask = modifier_mask_for_keyboard_shortcuts(modifier_mask);
        let key = ShortcutKey::new(keysym, modifier_mask);
        self.core.shortcuts_state.wm_action_for(&key)
    }

    fn process_keyboard_shortcut(&self, modifier_mask: ModifierType, keysym: Keysym, scope: ShortcutScope) -> Option<KeyAction> {
        let modifier_mask = modifier_mask_for_keyboard_shortcuts(modifier_mask);

        if modifier_mask == (ModifierType::CONTROL_MASK | ModifierType::MOD1_MASK)
            && keysym == Keysym::BackSpace
            && !self.core.session_is_locked()
        {
            Some(KeyAction::Quit)
        } else if (xkb::KEY_XF86Switch_VT_1..=xkb::KEY_XF86Switch_VT_12).contains(&keysym.raw()) {
            Some(KeyAction::VtSwitch((keysym.raw() - xkb::KEY_XF86Switch_VT_1 + 1) as i32))
        } else if scope == ShortcutScope::ReservedOnly {
            None
        } else if self.core.seat.get_keyboard().is_some_and(|keyboard| !keyboard.is_grabbed()) {
            #[allow(clippy::manual_map)]
            if let Some(action) = self.resolve_configured_wm_shortcut_action(modifier_mask, keysym) {
                match action {
                    WmShortcutAction::Up
                    | WmShortcutAction::Down
                    | WmShortcutAction::Left
                    | WmShortcutAction::Right
                    | WmShortcutAction::Cancel => {
                        // These actions are only handled if the compositor is in a particular
                        // state, like the tabwin is up, or a keyboard-interactive resize or move
                        // is active.  In those cases, the relevant grab will handle them;
                        // otherwise, these keys need to be passed to the focused client.
                        None
                    }
                    _ => Some(KeyAction::WmAction(action)),
                }
            } else if let Some(command) = self
                .core
                .shortcuts_state
                .command_action_for(&ShortcutKey::new(keysym, modifier_mask))
            {
                Some(KeyAction::Run(command.argv0.clone(), command.args.clone()))
            } else {
                None
            }
        } else {
            // When a grab is active, we don't handle any other keybindings aside from Quit and the
            // VtSwitch bindings.  Any active grab is responsible for processing and triggering
            // keybindings if it wants to.
            None
        }
    }
}

impl<BackendData: Backend + 'static> Xfwl4Core<BackendData> {
    pub(in crate::core) fn update_last_user_interaction(&mut self, window: &WindowElement) {
        let now = self.now();
        window.props().last_user_interaction = Some(now);
        self.input_state.last_user_interaction = now;
    }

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

    // Arming `pointer_window_needs_focus` here is what lets focus-follows-mouse stay cheap: the
    // evaluation is retried on every motion event until it gets one attempt in without a pointer
    // grab holding it off, and this flag is the cheap gate that keeps the rest of the checks from
    // running once that has happened.
    pub(in crate::core) fn set_pointer_window(&mut self, window: Option<WindowElement>) {
        if self.input_state.pointer_window != window {
            self.input_state.pointer_window = window;
            self.input_state.pointer_window_needs_focus = true;
            self.cancel_focus_follows_mouse_timers();
        }
    }

    pub(in crate::core) fn set_pointer_focus_dirty(&mut self) {
        self.input_state.pointer_focus_dirty = true;
        // `refresh_pointer_focus()` retries on a later event loop iteration when the pointer is
        // grabbed, so there has to be one even if nothing else wakes the loop.
        self.wake_event_loop();
    }

    pub(in crate::core) fn cancel_focus_follows_mouse_timers(&mut self) {
        if let Some(token) = self.input_state.focus_timeout.take() {
            self.loop_handle.remove(token);
        }
        if let Some(token) = self.input_state.raise_timeout.take() {
            self.loop_handle.remove(token);
        }
    }
}

fn check_pointer_constraints<BackendData: Backend>(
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

fn pointer_leaves_confinement(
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

fn try_activate_pointer_constraint<BackendData: Backend>(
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

// We ignore lock modifiers when matching shortcuts, and MOD4 because
// gdk_modifier_mask() sets it alongside SUPER for the Logo key while a
// parsed shortcut only carries SUPER.
fn modifier_mask_for_keyboard_shortcuts(modifier_mask: ModifierType) -> ModifierType {
    modifier_mask & !(IGNORED_MODIFIERS | ModifierType::MOD4_MASK)
}
