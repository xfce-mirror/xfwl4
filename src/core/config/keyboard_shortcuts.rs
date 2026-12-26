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

use std::{ffi::OsString, str::FromStr};

use anyhow::anyhow;
use xkbcommon::xkb::Keysym;

use crate::core::{
    input::{ModifierMask, ShortcutKey},
    placement::FillMode,
    shell::TileMode,
    util::Direction,
};

const LOWER_CASE_RANGES: &[(Keysym, Keysym, i32)] = &[
    (Keysym::A, Keysym::Z, 0x20),
    (Keysym::Agrave, Keysym::Odiaeresis, 0x20),
    (Keysym::Ooblique, Keysym::Thorn, 0x20),
    (Keysym::Lstroke, Keysym::Sacute, 0x10),
    (Keysym::Scaron, Keysym::Zacute, 0x10),
    (Keysym::Zcaron, Keysym::Zabovedot, 0x10),
    (Keysym::Racute, Keysym::Tcedilla, 0x20),
    (Keysym::Hstroke, Keysym::Hcircumflex, 0x10),
    (Keysym::Gbreve, Keysym::Jcircumflex, 0x10),
    (Keysym::Cabovedot, Keysym::Scircumflex, 0x20),
    (Keysym::Rcedilla, Keysym::Tslash, 0x10),
    (Keysym::Amacron, Keysym::Umacron, 0x20),
    (Keysym::Serbian_DJE, Keysym::Serbian_DZE, -0x10),
    (Keysym::Cyrillic_YU, Keysym::Cyrillic_HARDSIGN, -0x20),
    (Keysym::Greek_ALPHAaccent, Keysym::Greek_OMEGAaccent, 0x10),
    (Keysym::Greek_ALPHA, Keysym::Greek_OMEGA, 0x20),
];

const LOWER_CASE_SPECIALS: &[(Keysym, Keysym)] = &[(Keysym::Aogonek, Keysym::aogonek), (Keysym::ENG, Keysym::eng)];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SwitchWorkspace {
    Number(u32),
    Direction(Direction),
    Previous,
    Next,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WmShortcutAction {
    Cancel,
    Down,
    Left,
    Right,
    Up,
    AddWorkspace,
    AddAdjacentWorkspace,
    CloseWindow,
    CycleWindows,
    CycleReverseWindows,
    DelWorkspace,
    DelActiveWorkspace,
    FillWindow(FillMode),
    HideWindow,
    LowerWindow,
    Move,
    MaximizeWindow(FillMode),
    MoveWindowToMonitor(Direction),
    MoveWindowToWorkspace(SwitchWorkspace),
    NavigateToWorkspace(SwitchWorkspace),
    PinWindow,
    PopupMenu,
    RaiseWindow,
    RaiseLowerWindow,
    Resize,
    ShadeWindow,
    ShowDesktop,
    SwitchApplication,
    SwitchWindow,
    TileWindow(TileMode),
    ToggleAbove,
    ToggleFullscreen,
}

impl FromStr for WmShortcutAction {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "cancel_key" => Ok(Self::Cancel),
            "down_key" => Ok(Self::Down),
            "left_key" => Ok(Self::Left),
            "right_key" => Ok(Self::Right),
            "up_key" => Ok(Self::Up),
            "add_workspace_key" => Ok(Self::AddWorkspace),
            "add_adjacent_workspace_key" => Ok(Self::AddAdjacentWorkspace),
            "close_window_key" => Ok(Self::CloseWindow),
            "cycle_windows_key" => Ok(Self::CycleWindows),
            "cycle_reverse_windows_key" => Ok(Self::CycleReverseWindows),
            "del_workspace_key" => Ok(Self::DelWorkspace),
            "del_active_workspace_key" => Ok(Self::DelActiveWorkspace),
            "fill_horiz_key" => Ok(Self::FillWindow(FillMode::Horizontal)),
            "fill_vert_key" => Ok(Self::FillWindow(FillMode::Vertical)),
            "fill_window_key" => Ok(Self::FillWindow(FillMode::Both)),
            "hide_window_key" => Ok(Self::HideWindow),
            "lower_window_key" => Ok(Self::LowerWindow),
            "move_window_key" => Ok(Self::Move),
            "maximize_horiz_key" => Ok(Self::MaximizeWindow(FillMode::Horizontal)),
            "maximize_vert_key" => Ok(Self::MaximizeWindow(FillMode::Vertical)),
            "maximize_window_key" => Ok(Self::MaximizeWindow(FillMode::Both)),
            "move_window_to_monitor_down_key" => Ok(Self::MoveWindowToMonitor(Direction::Down)),
            "move_window_to_monitor_left_key" => Ok(Self::MoveWindowToMonitor(Direction::Left)),
            "move_window_to_monitor_right_key" => Ok(Self::MoveWindowToMonitor(Direction::Right)),
            "move_window_to_monitor_up_key" => Ok(Self::MoveWindowToMonitor(Direction::Up)),
            "move_window_workspace_1_key" => Ok(Self::MoveWindowToWorkspace(SwitchWorkspace::Number(0))),
            "move_window_workspace_2_key" => Ok(Self::MoveWindowToWorkspace(SwitchWorkspace::Number(1))),
            "move_window_workspace_3_key" => Ok(Self::MoveWindowToWorkspace(SwitchWorkspace::Number(2))),
            "move_window_workspace_4_key" => Ok(Self::MoveWindowToWorkspace(SwitchWorkspace::Number(3))),
            "move_window_workspace_5_key" => Ok(Self::MoveWindowToWorkspace(SwitchWorkspace::Number(4))),
            "move_window_workspace_6_key" => Ok(Self::MoveWindowToWorkspace(SwitchWorkspace::Number(5))),
            "move_window_workspace_7_key" => Ok(Self::MoveWindowToWorkspace(SwitchWorkspace::Number(6))),
            "move_window_workspace_8_key" => Ok(Self::MoveWindowToWorkspace(SwitchWorkspace::Number(7))),
            "move_window_workspace_9_key" => Ok(Self::MoveWindowToWorkspace(SwitchWorkspace::Number(8))),
            "move_window_workspace_10_key" => Ok(Self::MoveWindowToWorkspace(SwitchWorkspace::Number(9))),
            "move_window_workspace_11_key" => Ok(Self::MoveWindowToWorkspace(SwitchWorkspace::Number(10))),
            "move_window_workspace_12_key" => Ok(Self::MoveWindowToWorkspace(SwitchWorkspace::Number(11))),
            "move_window_down_workspace_key" => Ok(Self::MoveWindowToWorkspace(SwitchWorkspace::Direction(Direction::Down))),
            "move_window_left_workspace_key" => Ok(Self::MoveWindowToWorkspace(SwitchWorkspace::Direction(Direction::Left))),
            "move_window_right_workspace_key" => Ok(Self::MoveWindowToWorkspace(SwitchWorkspace::Direction(Direction::Right))),
            "move_window_up_workspace_key" => Ok(Self::MoveWindowToWorkspace(SwitchWorkspace::Direction(Direction::Up))),
            "move_window_prev_workspace_key" => Ok(Self::MoveWindowToWorkspace(SwitchWorkspace::Previous)),
            "move_window_next_workspace_key" => Ok(Self::MoveWindowToWorkspace(SwitchWorkspace::Next)),
            "popup_menu_key" => Ok(Self::PopupMenu),
            "raise_window_key" => Ok(Self::RaiseWindow),
            "raiselower_window_key" => Ok(Self::RaiseLowerWindow),
            "resize_window_key" => Ok(Self::Resize),
            "shade_window_key" => Ok(Self::ShadeWindow),
            "show_desktop_key" => Ok(Self::ShowDesktop),
            "stick_window_key" => Ok(Self::PinWindow),
            "switch_application_key" => Ok(Self::SwitchApplication),
            "switch_window_key" => Ok(Self::SwitchWindow),
            "tile_down_key" => Ok(Self::TileWindow(TileMode::Down)),
            "tile_left_key" => Ok(Self::TileWindow(TileMode::Left)),
            "tile_right_key" => Ok(Self::TileWindow(TileMode::Right)),
            "tile_up_key" => Ok(Self::TileWindow(TileMode::Up)),
            "tile_down_left_key" => Ok(Self::TileWindow(TileMode::DownLeft)),
            "tile_down_right_key" => Ok(Self::TileWindow(TileMode::DownRight)),
            "tile_up_left_key" => Ok(Self::TileWindow(TileMode::UpLeft)),
            "tile_up_right_key" => Ok(Self::TileWindow(TileMode::UpRight)),
            "above_key" => Ok(Self::ToggleAbove),
            "fullscreen_key" => Ok(Self::ToggleFullscreen),
            "workspace_1_key" => Ok(Self::NavigateToWorkspace(SwitchWorkspace::Number(0))),
            "workspace_2_key" => Ok(Self::NavigateToWorkspace(SwitchWorkspace::Number(1))),
            "workspace_3_key" => Ok(Self::NavigateToWorkspace(SwitchWorkspace::Number(2))),
            "workspace_4_key" => Ok(Self::NavigateToWorkspace(SwitchWorkspace::Number(3))),
            "workspace_5_key" => Ok(Self::NavigateToWorkspace(SwitchWorkspace::Number(4))),
            "workspace_6_key" => Ok(Self::NavigateToWorkspace(SwitchWorkspace::Number(5))),
            "workspace_7_key" => Ok(Self::NavigateToWorkspace(SwitchWorkspace::Number(6))),
            "workspace_8_key" => Ok(Self::NavigateToWorkspace(SwitchWorkspace::Number(7))),
            "workspace_9_key" => Ok(Self::NavigateToWorkspace(SwitchWorkspace::Number(8))),
            "workspace_10_key" => Ok(Self::NavigateToWorkspace(SwitchWorkspace::Number(9))),
            "workspace_11_key" => Ok(Self::NavigateToWorkspace(SwitchWorkspace::Number(10))),
            "workspace_12_key" => Ok(Self::NavigateToWorkspace(SwitchWorkspace::Number(11))),
            "down_workspace_key" => Ok(Self::NavigateToWorkspace(SwitchWorkspace::Direction(Direction::Down))),
            "left_workspace_key" => Ok(Self::NavigateToWorkspace(SwitchWorkspace::Direction(Direction::Left))),
            "right_workspace_key" => Ok(Self::NavigateToWorkspace(SwitchWorkspace::Direction(Direction::Right))),
            "up_workspace_key" => Ok(Self::NavigateToWorkspace(SwitchWorkspace::Direction(Direction::Up))),
            "prev_workspace_key" => Ok(Self::NavigateToWorkspace(SwitchWorkspace::Previous)),
            "next_workspace_key" => Ok(Self::NavigateToWorkspace(SwitchWorkspace::Next)),
            unknown => Err(anyhow!("unknown keyboard shortcut name: {unknown}")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandShortcut {
    pub argv0: OsString,
    pub args: Vec<OsString>,
}

impl FromStr for CommandShortcut {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        glib::shell_parse_argv(s)
            .map_err(|err| anyhow!("failed to parse command line '{s}': {err}"))
            .and_then(|argv| {
                let mut iter = argv.into_iter();
                if let Some(argv0) = iter.next() {
                    Ok(Self {
                        argv0,
                        args: iter.collect(),
                    })
                } else {
                    Err(anyhow!("Command is empty"))
                }
            })
    }
}

fn keysym_to_lower(keysym: Keysym) -> Keysym {
    let raw = keysym.raw();
    if (raw & 0xff00_0000) == 0x0100_0000 {
        char::from_u32(raw & 0x00ff_ffff)
            .and_then(|c| c.to_lowercase().next())
            .map_or(keysym, Keysym::from_char)
    } else {
        LOWER_CASE_SPECIALS
            .iter()
            .find_map(|(from, to)| (*from == keysym).then_some(*to))
            .or_else(|| {
                LOWER_CASE_RANGES
                    .iter()
                    .find_map(|(from, to, offset)| (keysym >= *from && keysym <= *to).then(|| Keysym::new((raw as i32 + offset) as u32)))
            })
            .unwrap_or(keysym)
    }
}

pub(in crate::core) fn parse_accelerator(accelerator: &str) -> Option<ShortcutKey> {
    const MODIFIER_NAMES: &[(&str, ModifierMask)] = &[
        ("release>", ModifierMask::empty()),
        // GDK has GDK_CONTROL_MASK hard-coded for <Primary> the Wayland backend
        ("primary>", ModifierMask::CONTROL),
        ("control>", ModifierMask::CONTROL),
        ("shift>", ModifierMask::SHIFT),
        ("shft>", ModifierMask::SHIFT),
        ("ctrl>", ModifierMask::CONTROL),
        ("ctl>", ModifierMask::CONTROL),
        ("alt>", ModifierMask::MOD1),
        ("meta>", ModifierMask::META),
        ("hyper>", ModifierMask::HYPER),
        ("super>", ModifierMask::SUPER),
        ("mod1>", ModifierMask::MOD1),
        ("mod2>", ModifierMask::MOD2),
        ("mod3>", ModifierMask::MOD3),
        ("mod4>", ModifierMask::SUPER),
        ("mod5>", ModifierMask::MOD5),
    ];

    fn test_and_strip_modifier(s: &str) -> Option<(ModifierMask, &str)> {
        MODIFIER_NAMES.iter().find_map(|(suffix, mask)| {
            s.get(..suffix.len())
                .filter(|prefix| prefix.eq_ignore_ascii_case(suffix))
                .map(|_| (*mask, &s[suffix.len()..]))
        })
    }

    let mut s = accelerator;

    let mut modifiers = ModifierMask::empty();
    while let Some(rest) = s.strip_prefix('<') {
        if let Some((found_mask, rest)) = test_and_strip_modifier(rest) {
            modifiers |= found_mask;
            s = rest;
        } else {
            s = rest.find('>').map_or("", |i| &rest[(i + 1)..]);
        }
    }

    let keysym = xkbcommon::xkb::keysym_from_name(s, xkbcommon::xkb::KEYSYM_NO_FLAGS);
    let keysym = if modifiers.contains(ModifierMask::SHIFT) {
        keysym
    } else {
        keysym_to_lower(keysym)
    };
    if keysym == Keysym::NoSymbol && modifiers.is_empty() {
        None
    } else {
        Some(ShortcutKey::new(keysym, modifiers))
    }
}

#[cfg(test)]
mod tests {
    use super::parse_accelerator;
    use crate::core::input::{ModifierMask, ShortcutKey};
    use xkbcommon::xkb::Keysym;

    const PRIMARY: ModifierMask = ModifierMask::CONTROL;

    fn parse(s: &str) -> Option<ShortcutKey> {
        parse_accelerator(s)
    }

    fn key(keysym: Keysym, modifiers: ModifierMask) -> Option<ShortcutKey> {
        Some(ShortcutKey::new(keysym, modifiers))
    }

    #[test]
    fn bare_keys() {
        assert_eq!(parse("Down"), key(Keysym::Down, ModifierMask::empty()));
        assert_eq!(parse("Escape"), key(Keysym::Escape, ModifierMask::empty()));
        assert_eq!(parse("Left"), key(Keysym::Left, ModifierMask::empty()));
        assert_eq!(parse("Right"), key(Keysym::Right, ModifierMask::empty()));
        assert_eq!(parse("Up"), key(Keysym::Up, ModifierMask::empty()));
        assert_eq!(parse("Print"), key(Keysym::Print, ModifierMask::empty()));
        assert_eq!(parse("F9"), key(Keysym::F9, ModifierMask::empty()));
    }

    #[test]
    fn single_modifier() {
        assert_eq!(parse("<Alt>F1"), key(Keysym::F1, ModifierMask::MOD1));
        assert_eq!(parse("<Alt>space"), key(Keysym::space, ModifierMask::MOD1));
        assert_eq!(parse("<Alt>grave"), key(Keysym::grave, ModifierMask::MOD1));
        assert_eq!(parse("<Alt>Delete"), key(Keysym::Delete, ModifierMask::MOD1));
        assert_eq!(parse("<Super>l"), key(Keysym::l, ModifierMask::SUPER));
        assert_eq!(parse("<Super>d"), key(Keysym::d, ModifierMask::SUPER));
        assert_eq!(parse("<Super>f"), key(Keysym::f, ModifierMask::SUPER));
        assert_eq!(parse("<Shift>Print"), key(Keysym::Print, ModifierMask::SHIFT));
        assert_eq!(parse("<Primary>Escape"), key(Keysym::Escape, PRIMARY));
    }

    #[test]
    fn two_modifiers() {
        assert_eq!(parse("<Primary><Alt>Delete"), key(Keysym::Delete, PRIMARY | ModifierMask::MOD1));
        assert_eq!(parse("<Primary><Alt>Left"), key(Keysym::Left, PRIMARY | ModifierMask::MOD1));
        assert_eq!(parse("<Primary><Alt>Down"), key(Keysym::Down, PRIMARY | ModifierMask::MOD1));
        assert_eq!(parse("<Primary><Alt>KP_1"), key(Keysym::KP_1, PRIMARY | ModifierMask::MOD1));
        assert_eq!(parse("<Alt><Super>s"), key(Keysym::s, ModifierMask::MOD1 | ModifierMask::SUPER));
        assert_eq!(parse("<Primary><Shift>Escape"), key(Keysym::Escape, PRIMARY | ModifierMask::SHIFT));
        assert_eq!(
            parse("<Shift><Alt>Page_Down"),
            key(Keysym::Page_Down, ModifierMask::SHIFT | ModifierMask::MOD1)
        );
    }

    #[test]
    fn three_modifiers() {
        assert_eq!(
            parse("<Primary><Shift><Alt>Left"),
            key(Keysym::Left, PRIMARY | ModifierMask::SHIFT | ModifierMask::MOD1),
        );
        assert_eq!(
            parse("<Primary><Shift><Alt>Right"),
            key(Keysym::Right, PRIMARY | ModifierMask::SHIFT | ModifierMask::MOD1),
        );
    }

    #[test]
    fn xf86_keys() {
        assert_eq!(parse("XF86Mail"), key(Keysym::XF86_Mail, ModifierMask::empty()));
        assert_eq!(parse("XF86Display"), key(Keysym::XF86_Display, ModifierMask::empty()));
        assert_eq!(parse("XF86WWW"), key(Keysym::XF86_WWW, ModifierMask::empty()));
    }

    #[test]
    fn modifier_aliases() {
        assert_eq!(parse("<Control>F1"), key(Keysym::F1, ModifierMask::CONTROL));
        assert_eq!(parse("<Ctrl>F1"), key(Keysym::F1, ModifierMask::CONTROL));
        assert_eq!(parse("<Ctl>F1"), key(Keysym::F1, ModifierMask::CONTROL));
        assert_eq!(parse("<Primary>F1"), key(Keysym::F1, PRIMARY));
    }

    #[test]
    fn case_insensitive_modifiers() {
        assert_eq!(parse("<alt>F1"), key(Keysym::F1, ModifierMask::MOD1));
        assert_eq!(parse("<ALT>F1"), key(Keysym::F1, ModifierMask::MOD1));
        assert_eq!(parse("<SUPER>l"), key(Keysym::l, ModifierMask::SUPER));
        assert_eq!(parse("<SHIFT>Print"), key(Keysym::Print, ModifierMask::SHIFT));
    }

    #[test]
    fn mod_n_modifiers() {
        assert_eq!(parse("<Mod1>a"), key(Keysym::a, ModifierMask::MOD1));
        assert_eq!(parse("<Mod2>a"), key(Keysym::a, ModifierMask::empty()));
        assert_eq!(parse("<Mod3>a"), key(Keysym::a, ModifierMask::MOD3));
        assert_eq!(parse("<Mod4>a"), key(Keysym::a, ModifierMask::SUPER));
        assert_eq!(parse("<Mod5>a"), key(Keysym::a, ModifierMask::MOD5));
    }

    #[test]
    fn hex_keysym() {
        assert_eq!(parse("0xff0d"), key(Keysym::Return, ModifierMask::empty()));
        assert_eq!(parse("0xff08"), key(Keysym::BackSpace, ModifierMask::empty()));
        assert_eq!(parse("0xff1b"), key(Keysym::Escape, ModifierMask::empty()));
        assert_eq!(parse("0xff09"), key(Keysym::Tab, ModifierMask::empty()));
        assert_eq!(parse("0x0061"), key(Keysym::a, ModifierMask::empty()));
        assert_eq!(parse("0x0020"), key(Keysym::space, ModifierMask::empty()));
        assert_eq!(parse("0xFFE1"), key(Keysym::Shift_L, ModifierMask::empty()));
        assert_eq!(parse("<Alt>0xff08"), key(Keysym::BackSpace, ModifierMask::MOD1));
        assert_eq!(parse("<Primary><Alt>0xff0d"), key(Keysym::Return, PRIMARY | ModifierMask::MOD1));
        assert_eq!(parse("0x0000"), None);
    }

    #[test]
    fn keypad_keys() {
        assert_eq!(parse("<Super>KP_Down"), key(Keysym::KP_Down, ModifierMask::SUPER));
        assert_eq!(parse("<Super>KP_Home"), key(Keysym::KP_Home, ModifierMask::SUPER));
        assert_eq!(parse("<Super>KP_Left"), key(Keysym::KP_Left, ModifierMask::SUPER));
        assert_eq!(parse("<Super>KP_Right"), key(Keysym::KP_Right, ModifierMask::SUPER));
        assert_eq!(parse("<Super>KP_Up"), key(Keysym::KP_Up, ModifierMask::SUPER));
        assert_eq!(parse("<Super>KP_Page_Up"), key(Keysym::KP_Page_Up, ModifierMask::SUPER));
        assert_eq!(parse("<Super>KP_Next"), key(Keysym::KP_Next, ModifierMask::SUPER));
        assert_eq!(parse("<Super>KP_End"), key(Keysym::KP_End, ModifierMask::SUPER));
    }

    #[test]
    fn invalid_input() {
        assert_eq!(parse(""), None);
        assert_eq!(parse("not_a_real_key_name"), None);
    }

    #[test]
    fn unknown_tags_skipped() {
        assert_eq!(parse("<Bogus>F1"), key(Keysym::F1, ModifierMask::empty()));
        assert_eq!(parse("<Bogus><Alt>F1"), key(Keysym::F1, ModifierMask::MOD1));
    }

    #[test]
    fn release_tag_discarded() {
        assert_eq!(parse("<release>F1"), key(Keysym::F1, ModifierMask::empty()));
    }

    #[test]
    fn keysym_case_folding() {
        assert_eq!(parse("<Ctrl>A"), key(Keysym::a, ModifierMask::CONTROL));
        assert_eq!(parse("Agrave"), key(Keysym::agrave, ModifierMask::empty()));
        assert_eq!(parse("<Ctrl>Aogonek"), key(Keysym::aogonek, ModifierMask::CONTROL));
        assert_eq!(parse("Lstroke"), key(Keysym::lstroke, ModifierMask::empty()));
        assert_eq!(parse("Racute"), key(Keysym::racute, ModifierMask::empty()));
        assert_eq!(parse("Cyrillic_YU"), key(Keysym::Cyrillic_yu, ModifierMask::empty()));
        assert_eq!(parse("Serbian_DJE"), key(Keysym::Serbian_dje, ModifierMask::empty()));
        assert_eq!(parse("0x01000041"), key(Keysym::a, ModifierMask::empty()));
        assert_eq!(parse("0x01000410"), key(Keysym::Cyrillic_a, ModifierMask::empty()));
        assert_eq!(parse("<Shift>A"), key(Keysym::A, ModifierMask::SHIFT));
    }

    #[test]
    fn modifiers_only() {
        let result = parse("<Alt>").unwrap();
        assert_eq!(result.modifiers, ModifierMask::MOD1);
        assert_eq!(result.keysym, Keysym::NoSymbol);
    }

    #[test]
    fn super_tab() {
        assert_eq!(parse("<Super>Tab"), key(Keysym::Tab, ModifierMask::SUPER));
    }

    #[test]
    fn mod4_and_super_normalize_to_same_key() {
        assert_eq!(parse("<Mod4>a"), parse("<Super>a"));
        assert_eq!(parse("<Mod2>a"), key(Keysym::a, ModifierMask::empty()));
    }
}
