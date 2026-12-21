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

use std::{collections::HashSet, ffi::OsString, fmt, str::FromStr};

use anyhow::anyhow;
use calloop::{LoopHandle, channel::Event};
use gtk::gdk::{self, ModifierType};
use xkbcommon::xkb::Keysym;

use crate::{
    backend::Backend,
    core::{
        config::{KeyboardShorctutsConfig, keyboard_shortcuts_config::ShortcutChange},
        placement::FillMode,
        shell::TileMode,
        state::Xfwl4State,
        util::Direction,
    },
};

/// Ignore caps lock (`LOCK_MASK`) and num lock (`MOD2_MASK`) when matching shortcuts.
///
/// We should also ignore scroll lock, but xkbcommon doesn't expose a name for it, and finding it
/// would require annoying runtime detection that would have to be redone whenever the keymap
/// changes.  Often scroll lock isn't mapped as a modifier (and it's uncommon to be use the key
/// anyway), so hopefully this is ok.
pub const IGNORED_MODIFIERS: ModifierType =
    ModifierType::from_bits_truncate(ModifierType::LOCK_MASK.bits() | ModifierType::MOD2_MASK.bits());

pub struct ShortcutsState {
    wm_shortcuts: KeyboardShorctutsConfig<WmShortcutAction>,
    command_shortcuts: KeyboardShorctutsConfig<CommandShortcut>,
    suppressed_keys: HashSet<Keysym>,
}

impl ShortcutsState {
    pub fn new<BackendData>(handle: LoopHandle<'_, Xfwl4State<BackendData>>) -> Self
    where
        BackendData: Backend + 'static,
    {
        fn handle_shortcut_change<ActionType>(shortcuts: &mut KeyboardShorctutsConfig<ActionType>, event: Event<ShortcutChange<ActionType>>)
        where
            ActionType: FromStr + Clone + PartialEq + 'static,
            <ActionType as FromStr>::Err: fmt::Display,
        {
            match event {
                Event::Msg(ShortcutChange::Added(key, action)) => shortcuts.set_action_for_shortcut(key, action),
                Event::Msg(ShortcutChange::Removed(key)) => shortcuts.remove_shortcut(&key),
                Event::Closed => (),
            }
        }

        let (notifier, wm_shortcuts) = KeyboardShorctutsConfig::<WmShortcutAction>::new("xfwm4");
        handle
            .insert_source(notifier, move |event, _, state| {
                handle_shortcut_change(&mut state.core.shortcuts_state.wm_shortcuts, event);
            })
            .expect("failed to insert shortcuts config change source");

        let (notifier, command_shortcuts) = KeyboardShorctutsConfig::<CommandShortcut>::new("commands");
        handle
            .insert_source(notifier, move |event, _, state| {
                handle_shortcut_change(&mut state.core.shortcuts_state.command_shortcuts, event);
            })
            .expect("failed to insert shortcuts config change source");

        Self {
            wm_shortcuts,
            command_shortcuts,
            suppressed_keys: HashSet::new(),
        }
    }

    pub fn wm_action_for(&self, key: &ShortcutKey) -> Option<WmShortcutAction> {
        self.wm_shortcuts.find(key)
    }

    pub fn wm_shortcut_key_for(&self, action: WmShortcutAction) -> Option<ShortcutKey> {
        self.wm_shortcuts.find_by_action(&action)
    }

    pub fn command_action_for(&self, key: &ShortcutKey) -> Option<CommandShortcut> {
        self.command_shortcuts.find(key)
    }

    pub fn suppress_key(&mut self, keysym: Keysym) {
        self.suppressed_keys.insert(keysym);
    }

    pub fn unsuppress_key(&mut self, keysym: Keysym) -> bool {
        self.suppressed_keys.remove(&keysym)
    }

    pub fn clear_suppressed_keys(&mut self) {
        self.suppressed_keys.clear();
    }
}

#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub struct ShortcutKey {
    pub keysym: Keysym,
    pub modifiers: gdk::ModifierType,
}

impl ShortcutKey {
    pub const fn new(keysym: Keysym, modifiers: gdk::ModifierType) -> Self {
        Self { keysym, modifiers }
    }
}

impl From<ShortcutKey> for (Keysym, gdk::ModifierType) {
    fn from(value: ShortcutKey) -> Self {
        (value.keysym, value.modifiers)
    }
}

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

pub(in crate::core) fn parse_accelerator(accelerator: &str) -> Option<ShortcutKey> {
    const MODIFIER_NAMES: &[(&str, ModifierType)] = &[
        ("release>", ModifierType::RELEASE_MASK),
        // GDK has GDK_CONTROL_MASK hard-coded for <Primary> the Wayland backend
        ("primary>", ModifierType::CONTROL_MASK),
        ("control>", ModifierType::CONTROL_MASK),
        ("shift>", ModifierType::SHIFT_MASK),
        ("shft>", ModifierType::SHIFT_MASK),
        ("ctrl>", ModifierType::CONTROL_MASK),
        ("ctl>", ModifierType::CONTROL_MASK),
        ("alt>", ModifierType::MOD1_MASK),
        ("meta>", ModifierType::META_MASK),
        ("hyper>", ModifierType::HYPER_MASK),
        ("super>", ModifierType::SUPER_MASK),
        ("mod1>", ModifierType::MOD1_MASK),
        ("mod2>", ModifierType::MOD2_MASK),
        ("mod3>", ModifierType::MOD3_MASK),
        ("mod4>", ModifierType::MOD4_MASK),
        ("mod5>", ModifierType::MOD5_MASK),
    ];

    fn test_and_strip_modifier(s: &str) -> Option<(ModifierType, &str)> {
        MODIFIER_NAMES.iter().find_map(|(suffix, mask)| {
            s.get(..suffix.len())
                .filter(|prefix| prefix.eq_ignore_ascii_case(suffix))
                .map(|_| (*mask, &s[suffix.len()..]))
        })
    }

    let mut s = accelerator;

    let mut modifiers = ModifierType::empty();
    while let Some(rest) = s.strip_prefix('<') {
        if let Some((found_mask, rest)) = test_and_strip_modifier(rest) {
            modifiers |= found_mask;
            s = rest;
        } else {
            s = rest.find('>').map_or("", |i| &rest[(i + 1)..]);
        }
    }

    let keysym = xkbcommon::xkb::keysym_from_name(s, xkbcommon::xkb::KEYSYM_NO_FLAGS);
    if keysym == Keysym::NoSymbol && modifiers == ModifierType::empty() {
        None
    } else {
        Some(ShortcutKey { keysym, modifiers })
    }
}

#[cfg(test)]
mod tests {
    use super::{ShortcutKey, parse_accelerator};
    use gtk::gdk::ModifierType;
    use xkbcommon::xkb::Keysym;

    const PRIMARY: ModifierType = ModifierType::CONTROL_MASK;

    fn parse(s: &str) -> Option<ShortcutKey> {
        parse_accelerator(s)
    }

    fn key(keysym: Keysym, modifiers: ModifierType) -> Option<ShortcutKey> {
        Some(ShortcutKey { keysym, modifiers })
    }

    #[test]
    fn bare_keys() {
        assert_eq!(parse("Down"), key(Keysym::Down, ModifierType::empty()));
        assert_eq!(parse("Escape"), key(Keysym::Escape, ModifierType::empty()));
        assert_eq!(parse("Left"), key(Keysym::Left, ModifierType::empty()));
        assert_eq!(parse("Right"), key(Keysym::Right, ModifierType::empty()));
        assert_eq!(parse("Up"), key(Keysym::Up, ModifierType::empty()));
        assert_eq!(parse("Print"), key(Keysym::Print, ModifierType::empty()));
        assert_eq!(parse("F9"), key(Keysym::F9, ModifierType::empty()));
    }

    #[test]
    fn single_modifier() {
        assert_eq!(parse("<Alt>F1"), key(Keysym::F1, ModifierType::MOD1_MASK));
        assert_eq!(parse("<Alt>space"), key(Keysym::space, ModifierType::MOD1_MASK));
        assert_eq!(parse("<Alt>grave"), key(Keysym::grave, ModifierType::MOD1_MASK));
        assert_eq!(parse("<Alt>Delete"), key(Keysym::Delete, ModifierType::MOD1_MASK));
        assert_eq!(parse("<Super>l"), key(Keysym::l, ModifierType::SUPER_MASK));
        assert_eq!(parse("<Super>d"), key(Keysym::d, ModifierType::SUPER_MASK));
        assert_eq!(parse("<Super>f"), key(Keysym::f, ModifierType::SUPER_MASK));
        assert_eq!(parse("<Shift>Print"), key(Keysym::Print, ModifierType::SHIFT_MASK));
        assert_eq!(parse("<Primary>Escape"), key(Keysym::Escape, PRIMARY));
    }

    #[test]
    fn two_modifiers() {
        assert_eq!(
            parse("<Primary><Alt>Delete"),
            key(Keysym::Delete, PRIMARY | ModifierType::MOD1_MASK)
        );
        assert_eq!(parse("<Primary><Alt>Left"), key(Keysym::Left, PRIMARY | ModifierType::MOD1_MASK));
        assert_eq!(parse("<Primary><Alt>Down"), key(Keysym::Down, PRIMARY | ModifierType::MOD1_MASK));
        assert_eq!(parse("<Primary><Alt>KP_1"), key(Keysym::KP_1, PRIMARY | ModifierType::MOD1_MASK));
        assert_eq!(
            parse("<Alt><Super>s"),
            key(Keysym::s, ModifierType::MOD1_MASK | ModifierType::SUPER_MASK)
        );
        assert_eq!(
            parse("<Primary><Shift>Escape"),
            key(Keysym::Escape, PRIMARY | ModifierType::SHIFT_MASK)
        );
        assert_eq!(
            parse("<Shift><Alt>Page_Down"),
            key(Keysym::Page_Down, ModifierType::SHIFT_MASK | ModifierType::MOD1_MASK)
        );
    }

    #[test]
    fn three_modifiers() {
        assert_eq!(
            parse("<Primary><Shift><Alt>Left"),
            key(Keysym::Left, PRIMARY | ModifierType::SHIFT_MASK | ModifierType::MOD1_MASK),
        );
        assert_eq!(
            parse("<Primary><Shift><Alt>Right"),
            key(Keysym::Right, PRIMARY | ModifierType::SHIFT_MASK | ModifierType::MOD1_MASK),
        );
    }

    #[test]
    fn xf86_keys() {
        assert_eq!(parse("XF86Mail"), key(Keysym::XF86_Mail, ModifierType::empty()));
        assert_eq!(parse("XF86Display"), key(Keysym::XF86_Display, ModifierType::empty()));
        assert_eq!(parse("XF86WWW"), key(Keysym::XF86_WWW, ModifierType::empty()));
    }

    #[test]
    fn modifier_aliases() {
        assert_eq!(parse("<Control>F1"), key(Keysym::F1, ModifierType::CONTROL_MASK));
        assert_eq!(parse("<Ctrl>F1"), key(Keysym::F1, ModifierType::CONTROL_MASK));
        assert_eq!(parse("<Ctl>F1"), key(Keysym::F1, ModifierType::CONTROL_MASK));
        assert_eq!(parse("<Primary>F1"), key(Keysym::F1, PRIMARY));
    }

    #[test]
    fn case_insensitive_modifiers() {
        assert_eq!(parse("<alt>F1"), key(Keysym::F1, ModifierType::MOD1_MASK));
        assert_eq!(parse("<ALT>F1"), key(Keysym::F1, ModifierType::MOD1_MASK));
        assert_eq!(parse("<SUPER>l"), key(Keysym::l, ModifierType::SUPER_MASK));
        assert_eq!(parse("<SHIFT>Print"), key(Keysym::Print, ModifierType::SHIFT_MASK));
    }

    #[test]
    fn mod_n_modifiers() {
        assert_eq!(parse("<Mod1>a"), key(Keysym::a, ModifierType::MOD1_MASK));
        assert_eq!(parse("<Mod2>a"), key(Keysym::a, ModifierType::MOD2_MASK));
        assert_eq!(parse("<Mod3>a"), key(Keysym::a, ModifierType::MOD3_MASK));
        assert_eq!(parse("<Mod4>a"), key(Keysym::a, ModifierType::MOD4_MASK));
        assert_eq!(parse("<Mod5>a"), key(Keysym::a, ModifierType::MOD5_MASK));
    }

    #[test]
    fn hex_keysym() {
        assert_eq!(parse("0xff0d"), key(Keysym::Return, ModifierType::empty()));
        assert_eq!(parse("0xff08"), key(Keysym::BackSpace, ModifierType::empty()));
        assert_eq!(parse("0xff1b"), key(Keysym::Escape, ModifierType::empty()));
        assert_eq!(parse("0xff09"), key(Keysym::Tab, ModifierType::empty()));
        assert_eq!(parse("0x0061"), key(Keysym::a, ModifierType::empty()));
        assert_eq!(parse("0x0020"), key(Keysym::space, ModifierType::empty()));
        assert_eq!(parse("0xFFE1"), key(Keysym::Shift_L, ModifierType::empty()));
        assert_eq!(parse("<Alt>0xff08"), key(Keysym::BackSpace, ModifierType::MOD1_MASK));
        assert_eq!(
            parse("<Primary><Alt>0xff0d"),
            key(Keysym::Return, PRIMARY | ModifierType::MOD1_MASK)
        );
        assert_eq!(parse("0x0000"), None);
    }

    #[test]
    fn keypad_keys() {
        assert_eq!(parse("<Super>KP_Down"), key(Keysym::KP_Down, ModifierType::SUPER_MASK));
        assert_eq!(parse("<Super>KP_Home"), key(Keysym::KP_Home, ModifierType::SUPER_MASK));
        assert_eq!(parse("<Super>KP_Left"), key(Keysym::KP_Left, ModifierType::SUPER_MASK));
        assert_eq!(parse("<Super>KP_Right"), key(Keysym::KP_Right, ModifierType::SUPER_MASK));
        assert_eq!(parse("<Super>KP_Up"), key(Keysym::KP_Up, ModifierType::SUPER_MASK));
        assert_eq!(parse("<Super>KP_Page_Up"), key(Keysym::KP_Page_Up, ModifierType::SUPER_MASK));
        assert_eq!(parse("<Super>KP_Next"), key(Keysym::KP_Next, ModifierType::SUPER_MASK));
        assert_eq!(parse("<Super>KP_End"), key(Keysym::KP_End, ModifierType::SUPER_MASK));
    }

    #[test]
    fn invalid_input() {
        assert_eq!(parse(""), None);
        assert_eq!(parse("not_a_real_key_name"), None);
    }

    #[test]
    fn unknown_tag_skipped() {
        assert_eq!(parse("<Bogus>F1"), key(Keysym::F1, ModifierType::empty()));
        assert_eq!(parse("<Bogus><Alt>F1"), key(Keysym::F1, ModifierType::MOD1_MASK));
    }

    #[test]
    fn modifiers_only() {
        let result = parse("<Alt>").unwrap();
        assert_eq!(result.modifiers, ModifierType::MOD1_MASK);
        assert_eq!(result.keysym, Keysym::NoSymbol);
    }

    #[test]
    fn super_tab() {
        assert_eq!(parse("<Super>Tab"), key(Keysym::Tab, ModifierType::SUPER_MASK));
    }
}
