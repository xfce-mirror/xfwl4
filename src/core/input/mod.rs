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

use std::ffi::OsString;

use calloop::LoopHandle;
use smithay::{backend::input::InputTime, reexports::wayland_server::DisplayHandle};

use crate::{
    backend::Backend,
    core::{
        config::WmShortcutAction,
        input::{keyboard::KeyboardState, pointer::PointerState},
        shell::WindowElement,
        state::{Xfwl4Core, Xfwl4State},
    },
};

mod actions;
mod device;
mod focus;
mod input_handler;
mod input_method;
mod keyboard;
mod pointer;
mod pointer_constraints;
mod tablet;
mod touch;

pub(in crate::core) use keyboard::{IGNORED_MODIFIERS, ShortcutKey};

pub(in crate::core) struct InputState<BackendData: Backend + 'static> {
    pub(in crate::core) keyboard: KeyboardState<BackendData>,
    pub(in crate::core) pointer: PointerState,
    last_user_interaction: InputTime,
}

/// Possible results of a keyboard action
#[derive(Debug)]
pub(crate) enum KeyAction {
    Quit,
    VtSwitch(i32),
    Run(OsString, Vec<OsString>),
    WmAction(WmShortcutAction),
    None,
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
