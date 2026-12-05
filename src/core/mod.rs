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

pub mod config;
pub mod cursor;
mod cycle;
#[cfg(feature = "debug-rendering")]
pub mod debug;
pub mod drawing;
mod edge;
pub mod focus;
pub mod handlers;
pub mod input_handler;
mod placement;
pub mod render;
mod scene;
pub mod shell;
mod snap;
pub mod state;
pub mod util;
pub mod workspaces;
#[cfg(feature = "xwayland")]
pub(in crate::core) mod x11_wm;
