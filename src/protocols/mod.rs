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

use smithay::reexports::wayland_server::Client;

pub mod ext_workspace;
pub mod foreign_toplevel_management;
pub mod output_management;
pub mod wlr_gamma_control;
pub mod wlr_output_power_management;
pub mod wlr_screencopy;
pub mod xdg_session_management;
pub mod xfce_accessibility;
#[cfg(feature = "udev")]
pub mod xfce_input_device_list;
pub mod xfce_output;
pub mod xfwl4_compositor_ui;
pub mod xx_hotkey;

#[derive(Debug)]
pub struct GlobalData;

pub type ClientFilter = Box<dyn for<'c> Fn(&'c Client) -> bool + Send + Sync>;
