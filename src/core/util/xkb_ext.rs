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

use std::sync::LazyLock;

use xkbcommon::xkb;

use crate::core::input::ModifierMask;

pub(in crate::core) trait XkbStateModifierMaskExt {
    fn modifier_mask(&self) -> ModifierMask;
}

impl XkbStateModifierMaskExt for xkb::State {
    fn modifier_mask(&self) -> ModifierMask {
        static MAPPING: LazyLock<Vec<(&str, ModifierMask)>> = LazyLock::new(|| {
            vec![
                (xkb::MOD_NAME_SHIFT, ModifierMask::SHIFT),
                (xkb::MOD_NAME_CTRL, ModifierMask::CONTROL),
                (xkb::MOD_NAME_ALT, ModifierMask::MOD1),
                (xkb::MOD_NAME_NUM, ModifierMask::MOD2),
                ("Mod3", ModifierMask::MOD3),
                (xkb::MOD_NAME_LOGO, ModifierMask::SUPER),
                ("Mod5", ModifierMask::MOD5),
                ("Super", ModifierMask::SUPER),
                ("Hyper", ModifierMask::HYPER),
            ]
        });

        let mask = MAPPING.iter().fold(ModifierMask::empty(), |accum, (name, mask)| {
            if self.mod_name_is_active(name, xkb::STATE_MODS_EFFECTIVE) {
                accum | *mask
            } else {
                accum
            }
        });

        // GDK also doesn't add META if MOD1 is set, because GDK treats MOD1 as a synonym for Alt,
        // and does not expect it to be mapped to something else.
        if self.mod_name_is_active("Meta", xkb::STATE_MODS_EFFECTIVE) && !mask.contains(ModifierMask::MOD1) {
            mask | ModifierMask::META
        } else {
            mask
        }
    }
}
