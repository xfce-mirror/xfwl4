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

use std::{cell::RefCell, collections::HashMap, fmt, rc::Rc, str::FromStr};

use anyhow::anyhow;
use calloop::channel::{Channel, channel};
use xfce4_kbd_private::{ShortcutManualExt, ShortcutsProvider, ShortcutsProviderExt};

use crate::core::{config::keyboard_shortcuts::parse_accelerator, input::ShortcutKey};

#[derive(Debug)]
pub struct KeyboardShorctutsConfig<ActionType> {
    provider: ShortcutsProvider,
    shortcuts: HashMap<ShortcutKey, ActionType>,
}

pub enum ShortcutChange<ActionType> {
    Added(ShortcutKey, ActionType),
    Removed(ShortcutKey),
}

impl<ActionType> KeyboardShorctutsConfig<ActionType>
where
    ActionType: FromStr + Clone + PartialEq + 'static,
    <ActionType as FromStr>::Err: fmt::Display,
{
    pub fn new(provider_name: &str) -> (Channel<ShortcutChange<ActionType>>, Self) {
        let mut config = Self {
            provider: ShortcutsProvider::new(provider_name),
            shortcuts: HashMap::new(),
        };
        let keys_by_property = Rc::new(RefCell::new(HashMap::new()));

        let parse_accelerator_and_action = |accelerator: &str, action_name: &str| {
            if let Some(key) = parse_accelerator(accelerator) {
                if let Ok(action) = action_name.parse::<ActionType>() {
                    Ok((key, action))
                } else {
                    Err(anyhow!("Invalid shortcut action '{action_name}'"))
                }
            } else {
                Err(anyhow!("Invalid shortcut accelerator '{accelerator}' for action '{action_name}'"))
            }
        };

        for shortcut in config.provider.shortcuts() {
            match parse_accelerator_and_action(shortcut.shortcut(), shortcut.command()) {
                Ok((key, action)) => {
                    config.shortcuts.insert(key, action);
                    keys_by_property.borrow_mut().insert(shortcut.property_name().to_owned(), key);
                }
                Err(err) => tracing::info!("{err}"),
            }
        }

        let (tx, rx) = channel();

        config.provider.connect_shortcut_added({
            let tx = tx.clone();
            let keys_by_property = Rc::clone(&keys_by_property);
            move |provider, name| {
                if let Some(shortcut) = provider.shortcut(name) {
                    match parse_accelerator_and_action(shortcut.shortcut(), shortcut.command()) {
                        Ok((key, action)) => {
                            keys_by_property.borrow_mut().insert(name.to_owned(), key);
                            let _ = tx.send(ShortcutChange::Added(key, action));
                        }
                        Err(err) => tracing::info!("{err}"),
                    }
                }
            }
        });

        config.provider.connect_shortcut_removed({
            let keys_by_property = Rc::clone(&keys_by_property);
            move |_provider, name| {
                if let Some(key) = keys_by_property.borrow_mut().remove(name) {
                    let _ = tx.send(ShortcutChange::Removed(key));
                }
            }
        });

        (rx, config)
    }

    pub(in crate::core) fn set_action_for_shortcut(&mut self, key: ShortcutKey, action: ActionType) {
        self.shortcuts.insert(key, action);
    }

    pub(in crate::core) fn remove_shortcut(&mut self, key: &ShortcutKey) {
        self.shortcuts.remove(key);
    }

    pub fn find(&self, key: &ShortcutKey) -> Option<ActionType> {
        self.shortcuts.get(key).cloned()
    }

    pub fn find_by_action(&self, action: &ActionType) -> Option<ShortcutKey> {
        self.shortcuts
            .iter()
            .find_map(|(key, an_action)| (action == an_action).then_some(*key))
    }

    pub(in crate::core) fn keys(&self) -> impl Iterator<Item = ShortcutKey> + '_ {
        self.shortcuts.keys().copied()
    }
}
