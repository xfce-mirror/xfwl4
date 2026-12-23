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

use std::{collections::HashSet, fmt, str::FromStr};

use calloop::{LoopHandle, channel};
use gtk::gdk::ModifierType;
use smithay::{
    backend::input::{Event, InputEvent, InputTime, KeyState, KeyboardKeyEvent},
    desktop::find_popup_root_surface,
    input::keyboard::{FilterResult, KeyboardHandle, KeyboardSource, Keysym, keysyms as xkb, repeat::KeyRepeat},
    reexports::wayland_server::DisplayHandle,
    utils::{SERIAL_COUNTER, Serial},
    wayland::{
        keyboard_shortcuts_inhibit::{
            KeyboardShortcutsInhibitHandler, KeyboardShortcutsInhibitState, KeyboardShortcutsInhibitor, KeyboardShortcutsInhibitorSeat,
        },
        seat::WaylandFocus,
        virtual_keyboard::{VirtualKeyboardBackend, VirtualKeyboardDevice, VirtualKeyboardHandler, VirtualKeyboardSpecialEvent},
    },
};
use xkbcommon::xkb::Keycode;

use crate::{
    backend::Backend,
    core::{
        config::{CommandShortcut, KeyboardShorctutsConfig, ShortcutChange, WmShortcutAction},
        focus::KeyboardFocusTarget,
        input::KeyAction,
        state::{Xfwl4Core, Xfwl4State},
        util::XkbStateGdkExt,
    },
};

/// Ignore caps lock (`LOCK_MASK`) and num lock (`MOD2_MASK`) when matching shortcuts.
///
/// We should also ignore scroll lock, but xkbcommon doesn't expose a name for it, and finding it
/// would require annoying runtime detection that would have to be redone whenever the keymap
/// changes.  Often scroll lock isn't mapped as a modifier (and it's uncommon to be use the key
/// anyway), so hopefully this is ok.
pub(in crate::core) const IGNORED_MODIFIERS: ModifierType =
    ModifierType::from_bits_truncate(ModifierType::LOCK_MASK.bits() | ModifierType::MOD2_MASK.bits());

pub(in crate::core) struct KeyboardState<BackendData: Backend + 'static> {
    key_repeat: KeyRepeat<Xfwl4State<BackendData>>,
    wm_shortcuts: KeyboardShorctutsConfig<WmShortcutAction>,
    command_shortcuts: KeyboardShorctutsConfig<CommandShortcut>,
    suppressed_keys: HashSet<Keysym>,
    keyboard_shortcuts_inhibit_state: KeyboardShortcutsInhibitState,
    virtual_keyboard_keymap_active: bool,
}

/// Which shortcuts a key event is allowed to trigger
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::core) enum ShortcutScope {
    /// All configured shortcuts are active.
    All,
    /// VT switching and the emergency quit only.
    ReservedOnly,
}

#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub struct ShortcutKey {
    pub(in crate::core) keysym: Keysym,
    pub(in crate::core) modifiers: ModifierType,
}

impl ShortcutKey {
    pub(in crate::core) const fn new(keysym: Keysym, modifiers: ModifierType) -> Self {
        Self { keysym, modifiers }
    }
}

impl From<ShortcutKey> for (Keysym, ModifierType) {
    fn from(value: ShortcutKey) -> Self {
        (value.keysym, value.modifiers)
    }
}

impl<BackendData: Backend + 'static> KeyboardState<BackendData> {
    pub(super) fn new(dh: &DisplayHandle, loop_handle: LoopHandle<'static, Xfwl4State<BackendData>>) -> Self {
        fn handle_shortcut_change<ActionType>(
            shortcuts: &mut KeyboardShorctutsConfig<ActionType>,
            event: channel::Event<ShortcutChange<ActionType>>,
        ) where
            ActionType: FromStr + Clone + PartialEq + 'static,
            <ActionType as FromStr>::Err: fmt::Display,
        {
            match event {
                channel::Event::Msg(ShortcutChange::Added(key, action)) => shortcuts.set_action_for_shortcut(key, action),
                channel::Event::Msg(ShortcutChange::Removed(key)) => shortcuts.remove_shortcut(&key),
                channel::Event::Closed => (),
            }
        }

        let (notifier, wm_shortcuts) = KeyboardShorctutsConfig::<WmShortcutAction>::new("xfwm4");
        loop_handle
            .insert_source(notifier, move |event, _, state| {
                handle_shortcut_change(&mut state.core.input_state.keyboard.wm_shortcuts, event);
            })
            .expect("failed to insert shortcuts config change source");

        let (notifier, command_shortcuts) = KeyboardShorctutsConfig::<CommandShortcut>::new("commands");
        loop_handle
            .insert_source(notifier, move |event, _, state| {
                handle_shortcut_change(&mut state.core.input_state.keyboard.command_shortcuts, event);
            })
            .expect("failed to insert shortcuts config change source");

        Self {
            key_repeat: KeyRepeat::new(loop_handle),
            wm_shortcuts,
            command_shortcuts,
            suppressed_keys: HashSet::new(),
            keyboard_shortcuts_inhibit_state: KeyboardShortcutsInhibitState::new::<Xfwl4State<BackendData>>(dh),
            virtual_keyboard_keymap_active: false,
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

    pub(in crate::core) fn wm_action_for(&self, key: &ShortcutKey) -> Option<WmShortcutAction> {
        self.wm_shortcuts.find(key)
    }

    pub(in crate::core) fn wm_shortcut_key_for(&self, action: WmShortcutAction) -> Option<ShortcutKey> {
        self.wm_shortcuts.find_by_action(&action)
    }

    fn command_action_for(&self, key: &ShortcutKey) -> Option<CommandShortcut> {
        self.command_shortcuts.find(key)
    }

    fn suppress_key(&mut self, keysym: Keysym) {
        self.suppressed_keys.insert(keysym);
    }

    pub(in crate::core) fn unsuppress_key(&mut self, keysym: Keysym) -> bool {
        self.suppressed_keys.remove(&keysym)
    }

    fn clear_suppressed_keys(&mut self) {
        self.suppressed_keys.clear();
    }
}

impl<BackendData: Backend> VirtualKeyboardHandler for Xfwl4State<BackendData> {
    fn process_virtual_keyboard_event(&mut self, event: InputEvent<VirtualKeyboardBackend>) {
        let allow_event = |device: &VirtualKeyboardDevice| {
            !self.core.session_is_locked() || device.client().is_some_and(|client| self.core.is_session_lock_client(&client.id()))
        };

        match event {
            InputEvent::DeviceAdded { device } | InputEvent::Special(VirtualKeyboardSpecialEvent::KeymapChanged { device }) => {
                if allow_event(&device) {
                    self.activate_virtual_keyboard_keymap(&device);
                }
            }

            InputEvent::Keyboard { event } => {
                let device = event.device();
                if allow_event(&device) {
                    self.activate_virtual_keyboard_keymap(&device);

                    let serial = SERIAL_COUNTER.next_serial();
                    let action =
                        self.on_keyboard_key_from_source(device.source(), event.key_code().into(), event.state(), event.time(), serial);
                    self.process_common_key_action(action, serial);
                }
            }

            InputEvent::Special(VirtualKeyboardSpecialEvent::Modifiers {
                device,
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
            }) => {
                if allow_event(&device) {
                    self.activate_virtual_keyboard_keymap(&device);

                    if let Some(keyboard) = self.core.seat.get_keyboard() {
                        keyboard.with_xkb_state(self, |mut context| {
                            context.set_modifier_mask(mods_depressed, mods_latched, mods_locked, group)
                        });
                    }
                }
            }

            InputEvent::DeviceRemoved { device } => {
                let seat_keymap_id = self.core.seat.get_keyboard().map(|keyboard| keyboard.keymap_file().id());
                if device.keymap().map(|keymap| keymap.id()) == seat_keymap_id {
                    self.restore_configured_keymap();
                }
            }

            _ => (),
        }
    }
}

impl<BackendData: Backend> KeyboardShortcutsInhibitHandler for Xfwl4State<BackendData> {
    fn keyboard_shortcuts_inhibit_state(&mut self) -> &mut KeyboardShortcutsInhibitState {
        &mut self.core.input_state.keyboard.keyboard_shortcuts_inhibit_state
    }

    fn new_inhibitor(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        // Just grant the wish for everyone
        inhibitor.activate();
    }
}

impl<BackendData: Backend + 'static> Xfwl4State<BackendData> {
    pub(super) fn on_keyboard_key(&mut self, keycode: u32, state: KeyState, time: InputTime, serial: Serial) -> KeyAction {
        self.restore_configured_keymap();
        self.on_keyboard_key_from_source(KeyboardSource::MAIN, keycode, state, time, serial)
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
        let scope = self.core.current_shortcut_scope();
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

            data.core
                .resolve_key_action(state, keycode, keysym, raw_keysym, modifier_mask, scope)
                .map_or(FilterResult::Forward, FilterResult::Intercept)
        });
        let pressed_after = keyboard.pressed_keys().contains(&keycode);

        if intercepted.is_none() && pressed_before != pressed_after {
            self.core.input_state.keyboard.drive_key_repeat(&keyboard, keycode, state, time);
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
                Ok(()) => self.core.input_state.keyboard.virtual_keyboard_keymap_active = true,
                Err(err) => tracing::warn!("Failed to apply virtual keyboard keymap: {err}"),
            }
        }
    }

    pub(in crate::core) fn restore_configured_keymap(&mut self) {
        if self.core.input_state.keyboard.virtual_keyboard_keymap_active {
            self.core.input_state.keyboard.virtual_keyboard_keymap_active = false;
            self.apply_keyboard_layout(true);
        }
    }

    pub(crate) fn release_all_keys(&mut self) {
        self.core.input_state.keyboard.stop_key_repeat();
        self.core.input_state.keyboard.clear_suppressed_keys();
        let keyboard = self.core.seat.get_keyboard().unwrap();
        let time = self.core.now_input();
        for keycode in keyboard.pressed_keys() {
            keyboard.input(self, keycode, KeyState::Released, SERIAL_COUNTER.next_serial(), time, |_, _, _| {
                FilterResult::Forward::<bool>
            });
        }
    }
}

impl<BackendData: Backend + 'static> Xfwl4Core<BackendData> {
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
                self.input_state.keyboard.suppress_key(keysym);
            }

            if matches!(
                action,
                Some(KeyAction::WmAction(
                    WmShortcutAction::CycleWindows | WmShortcutAction::CycleReverseWindows
                ))
            ) {
                self.cycling_state.set_pending_cycle_key(keysym, keycode);
            }

            action
        } else if self.input_state.keyboard.unsuppress_key(keysym) {
            Some(KeyAction::None)
        } else {
            None
        }
    }

    // An inhibitor only applies while its surface has the seat's keyboard focus, so a popup of an
    // inhibiting window keeps the inhibitor in effect via its root surface.
    fn shortcuts_inhibited(&self) -> bool {
        self.current_keyboard_focus()
            .and_then(|focus| {
                let (surface, root) = match focus {
                    KeyboardFocusTarget::Window(window) => (window.wl_surface().map(|surface| surface.into_owned()), None),
                    KeyboardFocusTarget::LayerSurface(layer) => (Some(layer.wl_surface().clone()), None),
                    KeyboardFocusTarget::Popup(popup) => (Some(popup.wl_surface().clone()), find_popup_root_surface(&popup).ok()),
                    KeyboardFocusTarget::LockSurface(_) => (None, None),
                };

                surface
                    .and_then(|surface| self.seat.keyboard_shortcuts_inhibitor_for_surface(&surface))
                    .or_else(|| root.and_then(|root| self.seat.keyboard_shortcuts_inhibitor_for_surface(&root)))
            })
            .map(|inhibitor| inhibitor.is_active())
            .unwrap_or(false)
    }

    pub(in crate::core) fn current_shortcut_scope(&self) -> ShortcutScope {
        if self.session_is_locked() || self.layer_surface_with_exclusive_focus().is_some() || self.shortcuts_inhibited() {
            ShortcutScope::ReservedOnly
        } else {
            ShortcutScope::All
        }
    }

    pub(in crate::core) fn resolve_configured_wm_shortcut_action(
        &self,
        modifier_mask: ModifierType,
        keysym: Keysym,
    ) -> Option<WmShortcutAction> {
        let modifier_mask = modifier_mask_for_keyboard_shortcuts(modifier_mask);
        let key = ShortcutKey::new(keysym, modifier_mask);
        self.input_state.keyboard.wm_action_for(&key)
    }

    fn process_keyboard_shortcut(&self, modifier_mask: ModifierType, keysym: Keysym, scope: ShortcutScope) -> Option<KeyAction> {
        let modifier_mask = modifier_mask_for_keyboard_shortcuts(modifier_mask);

        if modifier_mask == (ModifierType::CONTROL_MASK | ModifierType::MOD1_MASK)
            && keysym == Keysym::BackSpace
            && !self.session_is_locked()
        {
            Some(KeyAction::Quit)
        } else if (xkb::KEY_XF86Switch_VT_1..=xkb::KEY_XF86Switch_VT_12).contains(&keysym.raw()) {
            Some(KeyAction::VtSwitch((keysym.raw() - xkb::KEY_XF86Switch_VT_1 + 1) as i32))
        } else if scope == ShortcutScope::ReservedOnly {
            None
        } else if self.seat.get_keyboard().is_some_and(|keyboard| !keyboard.is_grabbed()) {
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
                .input_state
                .keyboard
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

// We ignore lock modifiers when matching shortcuts, and MOD4 because
// gdk_modifier_mask() sets it alongside SUPER for the Logo key while a
// parsed shortcut only carries SUPER.
fn modifier_mask_for_keyboard_shortcuts(modifier_mask: ModifierType) -> ModifierType {
    modifier_mask & !(IGNORED_MODIFIERS | ModifierType::MOD4_MASK)
}
