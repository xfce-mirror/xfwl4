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

use std::{collections::HashMap, fmt, marker::PhantomData, str::FromStr};

use calloop::{LoopHandle, channel};
use gettextrs::gettext;
use smithay::{
    backend::input::{Event, InputEvent, InputTime, KeyState, KeyboardKeyEvent},
    desktop::find_popup_root_surface,
    input::{
        Seat,
        keyboard::{
            FilterResult, KeyboardGrab, KeyboardHandle, KeyboardSource, Keysym, KeysymHandle, Layout, ModifiersState, Xkb, keysyms as xkb,
            repeat::KeyRepeat,
        },
    },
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
use xkbcommon::xkb::{Keycode, keysym_to_utf32};

use crate::{
    backend::Backend,
    core::{
        config::{CommandShortcut, KeyboardShorctutsConfig, ShortcutChange, WmShortcutAction},
        focus::KeyboardFocusTarget,
        state::{Xfwl4Core, Xfwl4State},
        util::{ClientExt, XkbStateModifierMaskExt},
    },
    protocols::xx_hotkey::{
        XxActiveHotkey, XxHotkeyCommitRequest, XxHotkeyHandle, XxHotkeyHandler, XxHotkeyState, XxHotkeyTrigger,
        proto::{xx_hotkey_manager_v1::Modifiers, xx_hotkey_v1::DenyReason},
    },
};

bitflags::bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub(in crate::core) struct ModifierMask: u16 {
        const SHIFT = 1 << 0;
        const CONTROL = 1 << 1;
        const MOD1 = 1 << 2;
        const MOD2 = 1 << 3;
        const MOD3 = 1 << 4;
        const MOD5 = 1 << 5;
        const SUPER = 1 << 6;
        const HYPER = 1 << 7;
        const META = 1 << 8;
    }
}

/// Ignore num lock (`MOD2`) when matching shortcuts.
///
/// We should also ignore scroll lock, but xkbcommon doesn't expose a name for it, and finding it
/// would require annoying runtime detection that would have to be redone whenever the keymap
/// changes.  Often scroll lock isn't mapped as a modifier (and it's uncommon to be use the key
/// anyway), so hopefully this is ok.
pub(in crate::core) const IGNORED_MODIFIERS: ModifierMask = ModifierMask::MOD2;

pub(in crate::core) struct KeyboardState<BackendData: Backend + 'static> {
    key_repeat: KeyRepeat<Xfwl4State<BackendData>>,
    wm_shortcuts: KeyboardShorctutsConfig<WmShortcutAction>,
    command_shortcuts: KeyboardShorctutsConfig<CommandShortcut>,
    client_shortcuts: HashMap<ShortcutKey, Vec<XxActiveHotkey>>,
    xx_hotkey_state: XxHotkeyState,
    pub(in crate::core) last_hotkey_trigger_serial: Option<Serial>,
    runtime: ShortcutRuntime,
    pressed_keys_by_source: HashMap<KeyboardSource, Vec<(Keycode, Keysym)>>,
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
    pub(in crate::core) modifiers: ModifierMask,
    _ignored: PhantomData<()>,
}

impl ShortcutKey {
    pub(in crate::core) fn new(keysym: Keysym, modifiers: ModifierMask) -> Self {
        Self {
            keysym,
            modifiers: shortcut_modifier_mask(modifiers),
            _ignored: PhantomData::<()>,
        }
    }

    /// Clients must include Alt, Ctrl, or Super unless the keysym has no Unicode mapping.
    fn is_acceptable_trigger(&self) -> bool {
        !is_reserved_quit_shortcut(self.modifiers, self.keysym)
            && !is_reserved_vt_switch_shortcut(self.keysym)
            && !self.keysym.is_keypad_key()
            && !is_dead_keysym(self.keysym)
            && (self
                .modifiers
                .intersects(ModifierMask::MOD1 | ModifierMask::CONTROL | ModifierMask::SUPER)
                || keysym_to_utf32(self.keysym) == 0)
    }
}

impl From<ShortcutKey> for (Keysym, ModifierMask) {
    fn from(value: ShortcutKey) -> Self {
        (value.keysym, value.modifiers)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(in crate::core) enum Binding {
    Quit,
    VtSwitch(i32),
    Wm(WmShortcutAction),
    Command(CommandShortcut),
    Client(XxActiveHotkey),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeldState {
    Armed,
    Disarmed,
    Dead,
}

#[derive(Debug, Clone)]
struct Held {
    keycode: Keycode,
    key: ShortcutKey,
    state: HeldState,
}

#[derive(Debug, Clone)]
struct TapCandidate {
    keycode: Keycode,
    key: ShortcutKey,
    binding: Binding,
}

#[derive(Debug, Default)]
struct ShortcutRuntime {
    held: Vec<Held>,
    tap: Option<TapCandidate>,
}

#[derive(Clone, Copy)]
pub(in crate::core) struct KeyContextState {
    pub raw_modifier_mask: ModifierMask,
    pub active_layout: Layout,
    pub modifiers: ModifiersState,
}

#[derive(Debug, Clone)]
pub(in crate::core) struct KeyContext {
    pub keycode: Keycode,
    pub keysym: Keysym,
    pub configured_candidates: Vec<Keysym>,
    pub level0_candidates: Vec<Keysym>,
    pub mask_before: ModifierMask,
    pub mask_after: ModifierMask,
    pub raw_modifier_mask_after: ModifierMask,
    pub active_layout_after: Layout,
    pub modifiers_before: ModifiersState,
    pub modifiers_after: ModifiersState,
    pub modifier_contributing: bool,
    pub pressed_keys: Vec<(Keycode, Keysym)>,
}

#[derive(Debug, Clone)]
pub(in crate::core) struct KeyResolution {
    pub forward: bool,
    pub action: Option<Binding>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyResolutionMode {
    Normal,
    Teardown,
}

enum ReservedShortcut {
    Execute(ShortcutKey, Binding),
    SuppressedQuit,
}

enum AppliedShortcutChange<ActionType> {
    Added(ShortcutKey, ActionType),
    Removed(ShortcutKey),
}

impl ShortcutRuntime {
    fn cancel_tap(&mut self) {
        self.tap = None;
    }

    fn set_tap(&mut self, keycode: Keycode, key: ShortcutKey, binding: Binding) {
        self.tap = Some(TapCandidate { keycode, key, binding });
    }

    fn take_tap(&mut self) -> Option<TapCandidate> {
        self.tap.take()
    }

    fn disarm_where(&mut self, mut matches: impl FnMut(&Held) -> bool) -> Option<ShortcutKey> {
        self.held.iter_mut().find_map(|held| {
            if held.state == HeldState::Armed && matches(held) {
                held.state = HeldState::Disarmed;
                Some(held.key)
            } else {
                None
            }
        })
    }

    fn disarm_armed(&mut self) -> Option<ShortcutKey> {
        self.disarm_where(|_| true)
    }

    fn push_held(&mut self, keycode: Keycode, key: ShortcutKey, state: HeldState) {
        self.held.push(Held { keycode, key, state });
    }

    fn take_held(&mut self, keycode: Keycode) -> Option<Held> {
        self.held
            .iter()
            .position(|held| held.keycode == keycode)
            .map(|index| self.held.remove(index))
    }

    fn disarm_armed_if_required_modifiers_lost(&mut self, mask_after: ModifierMask) -> Option<ShortcutKey> {
        self.disarm_where(|held| (mask_after & held.key.modifiers) != held.key.modifiers)
    }

    fn deaden_key(&mut self, key: &ShortcutKey) {
        for held in self.held.iter_mut().filter(|held| held.key == *key) {
            held.state = HeldState::Dead;
        }
        if self.tap.as_ref().is_some_and(|tap| tap.key == *key) {
            self.tap = None;
        }
    }

    fn clear_all(&mut self) {
        self.tap = None;
        self.held.clear();
    }
}

impl KeyResolution {
    fn none() -> Self {
        Self {
            forward: false,
            action: None,
        }
    }

    fn forwarded() -> Self {
        Self {
            forward: true,
            action: None,
        }
    }

    fn with_action(forward: bool, action: Binding) -> Self {
        Self {
            forward,
            action: Some(action),
        }
    }
}

impl<BackendData: Backend + 'static> KeyboardState<BackendData> {
    pub(super) fn new(dh: &DisplayHandle, loop_handle: LoopHandle<'static, Xfwl4State<BackendData>>) -> Self {
        let (notifier, wm_shortcuts) = KeyboardShorctutsConfig::<WmShortcutAction>::new("xfwm4");
        loop_handle
            .insert_source(notifier, move |event, _, state| {
                state.apply_configured_shortcut_change(
                    event,
                    |keyboard| &mut keyboard.wm_shortcuts,
                    |action| is_wm_shortcut_activatable(*action),
                );
            })
            .expect("failed to insert shortcuts config change source");

        let (notifier, command_shortcuts) = KeyboardShorctutsConfig::<CommandShortcut>::new("commands");
        loop_handle
            .insert_source(notifier, move |event, _, state| {
                state.apply_configured_shortcut_change(event, |keyboard| &mut keyboard.command_shortcuts, |_| true);
            })
            .expect("failed to insert shortcuts config change source");

        let xx_hotkey_state = XxHotkeyState::new::<Xfwl4State<BackendData>, _>(dh, |client| !client.has_security_context());

        Self {
            key_repeat: KeyRepeat::new(loop_handle),
            wm_shortcuts,
            command_shortcuts,
            client_shortcuts: HashMap::new(),
            xx_hotkey_state,
            last_hotkey_trigger_serial: None,
            runtime: ShortcutRuntime::default(),
            pressed_keys_by_source: HashMap::new(),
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

    pub(in crate::core) fn record_hotkey_trigger(&mut self, serial: Serial) {
        self.last_hotkey_trigger_serial = Some(serial);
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

    fn client_shortcut_for(&self, key: &ShortcutKey, seat: &Seat<Xfwl4State<BackendData>>) -> Option<&XxActiveHotkey> {
        self.client_shortcuts.get(key).and_then(|hotkeys| {
            hotkeys
                .iter()
                .find(|hotkey| hotkey.seat().is_some_and(|wl_seat| seat.owns(wl_seat)))
                .or_else(|| hotkeys.iter().find(|hotkey| hotkey.seat().is_none()))
        })
    }

    fn resolve(&self, context: &KeyContext, seat: &Seat<Xfwl4State<BackendData>>) -> Option<(ShortcutKey, Binding)> {
        resolve_configured_with(context, |key| self.wm_action_for(key), |key| self.command_action_for(key)).or_else(|| {
            context.level0_candidates.iter().find_map(|keysym| {
                let key = ShortcutKey::new(*keysym, context.mask_before);
                self.client_shortcut_for(&key, seat)
                    .map(|hotkey| (key, Binding::Client(hotkey.clone())))
            })
        })
    }

    fn resolve_key(&self, key: &ShortcutKey, seat: &Seat<Xfwl4State<BackendData>>) -> Option<Binding> {
        self.wm_action_for(key)
            .filter(|action| is_wm_shortcut_activatable(*action))
            .map(Binding::Wm)
            .or_else(|| self.command_action_for(key).map(Binding::Command))
            .or_else(|| self.client_shortcut_for(key, seat).cloned().map(Binding::Client))
    }

    fn binding_is_bound(&self, binding: &Binding, seat: &Seat<Xfwl4State<BackendData>>) -> bool {
        match binding {
            Binding::Quit | Binding::VtSwitch(_) => true,
            Binding::Wm(action) => self.wm_shortcuts.find_by_action(action).is_some(),
            Binding::Command(command) => self.command_shortcuts.find_by_action(command).is_some(),
            Binding::Client(hotkey) => self.client_shortcuts.values().any(|hotkeys| {
                hotkeys
                    .iter()
                    .any(|bound| bound == hotkey && bound.seat().is_none_or(|wl_seat| seat.owns(wl_seat)))
            }),
        }
    }

    fn activatable_configured_shortcut_keys(&self) -> Vec<ShortcutKey> {
        self.wm_shortcuts
            .keys()
            .filter(|key| self.wm_action_for(key).is_some_and(is_wm_shortcut_activatable))
            .chain(self.command_shortcuts.keys())
            .collect()
    }

    fn exact_configured_shortcut_bound(&self, key: &ShortcutKey) -> bool {
        self.wm_action_for(key).is_some_and(is_wm_shortcut_activatable) || self.command_action_for(key).is_some()
    }

    fn client_shortcut_bound(&self, key: &ShortcutKey, seat: Option<&Seat<Xfwl4State<BackendData>>>, handle: &XxHotkeyHandle) -> bool {
        self.client_shortcuts.get(key).is_some_and(|hotkeys| {
            hotkeys.iter().any(|hotkey| {
                *hotkey != *handle
                    && match (hotkey.seat(), seat) {
                        (None, _) | (_, None) => true,
                        (Some(wl_seat), Some(seat)) => seat.owns(wl_seat),
                    }
            })
        })
    }

    fn remove_client_shortcuts_where(&mut self, mut matches: impl FnMut(&XxActiveHotkey) -> bool) -> Vec<ShortcutKey> {
        let mut affected = Vec::new();
        self.client_shortcuts.retain(|key, hotkeys| {
            let before = hotkeys.len();
            hotkeys.retain(|hotkey| !matches(hotkey));
            if hotkeys.len() != before {
                affected.push(*key);
            }
            !hotkeys.is_empty()
        });
        affected
    }

    fn set_client_shortcut(&mut self, key: ShortcutKey, hotkey: XxActiveHotkey, handle: &XxHotkeyHandle) {
        let old_keys = self.remove_client_shortcuts_where(|hotkey| *hotkey == *handle);
        for old_key in old_keys {
            self.runtime.deaden_key(&old_key);
        }
        self.client_shortcuts.entry(key).or_default().push(hotkey);
    }

    fn revoke_matching_client_shortcuts(&mut self, key: &ShortcutKey) {
        if let Some(hotkeys) = self.client_shortcuts.remove(key) {
            self.runtime.deaden_key(key);
            for hotkey in hotkeys {
                hotkey.revoke(&gettext("Another function has bound this shortcut"));
            }
        }
    }

    pub(in crate::core) fn forget_global_shortcut(&mut self, handle: XxHotkeyHandle) {
        let affected = self.remove_client_shortcuts_where(|hotkey| *hotkey == handle);
        for key in affected {
            self.runtime.deaden_key(&key);
        }
    }

    #[expect(dead_code, reason = "the compositor has one permanent seat and no seat-destruction hook")]
    pub(in crate::core) fn seat_destroyed(&mut self, seat: &Seat<Xfwl4State<BackendData>>) {
        for handle in self.xx_hotkey_state.seat_destroyed(seat) {
            self.forget_global_shortcut(handle);
        }
    }
}

impl<BackendData: Backend + 'static> KeyboardState<BackendData> {
    fn track_key(&mut self, source: KeyboardSource, keycode: Keycode, state: KeyState, keysym: Option<Keysym>) {
        match state {
            KeyState::Pressed => {
                if let Some(keysym) = keysym.or_else(|| self.keysym_for_keycode(keycode)) {
                    self.press_key(source, keycode, keysym);
                }
            }
            KeyState::Released => self.release_key(source, keycode),
        }
    }

    fn press_key(&mut self, source: KeyboardSource, keycode: Keycode, keysym: Keysym) {
        let keys = self.pressed_keys_by_source.entry(source).or_default();
        if let Some((_, existing)) = keys.iter_mut().find(|(code, _)| *code == keycode) {
            *existing = keysym;
        } else {
            keys.push((keycode, keysym));
        }
    }

    fn release_key(&mut self, source: KeyboardSource, keycode: Keycode) {
        let empty = self.pressed_keys_by_source.get_mut(&source).is_some_and(|keys| {
            keys.retain(|(code, _)| *code != keycode);
            keys.is_empty()
        });
        if empty {
            self.pressed_keys_by_source.remove(&source);
        }
    }

    fn keysym_for_keycode(&self, keycode: Keycode) -> Option<Keysym> {
        self.pressed_keys_by_source
            .values()
            .find_map(|keys| keys.iter().find_map(|(code, keysym)| (*code == keycode).then_some(*keysym)))
    }

    pub(in crate::core) fn pressed_keys(&self) -> Vec<(Keycode, Keysym)> {
        self.pressed_keys_by_source.values().flat_map(|keys| keys.iter().copied()).collect()
    }

    fn held_keys_for_source(&self, source: KeyboardSource) -> Vec<Keycode> {
        self.pressed_keys_by_source
            .get(&source)
            .map(|keys| keys.iter().map(|(keycode, _)| *keycode).collect())
            .unwrap_or_default()
    }

    fn sources_with_held_keys(&self) -> Vec<KeyboardSource> {
        self.pressed_keys_by_source.keys().copied().collect()
    }

    fn rearm(
        &mut self,
        mask_after: ModifierMask,
        pressed_keys: &[(Keycode, Keysym)],
        activation_allowed: bool,
        seat: &Seat<Xfwl4State<BackendData>>,
    ) -> (Option<ShortcutKey>, Option<(Keycode, Binding)>) {
        let disarmed = self.runtime.disarm_armed();
        let selected = if activation_allowed {
            let selected = self
                .runtime
                .held
                .iter()
                .enumerate()
                .filter(|(_, held)| held.state == HeldState::Disarmed && held.key.modifiers == mask_after)
                .find_map(|(index, held)| {
                    let key = held.key;
                    if activation_precondition_holds(&key, held.keycode, pressed_keys) {
                        self.resolve_key(&key, seat).map(|binding| (index, held.keycode, binding))
                    } else {
                        None
                    }
                });
            selected.map(|(index, keycode, binding)| {
                if let Some(held) = self.runtime.held.get_mut(index) {
                    held.state = HeldState::Armed;
                }
                (keycode, binding)
            })
        } else {
            None
        };
        (disarmed, selected)
    }

    pub(in crate::core) fn forget_held_key(&mut self, keycode: Keycode) {
        let _ = self.runtime.take_held(keycode);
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
                if allow_event(&device) && device.client().is_some() {
                    self.activate_virtual_keyboard_keymap(&device);

                    let serial = SERIAL_COUNTER.next_serial();
                    let time = event.time();
                    let resolution =
                        self.on_keyboard_key_from_source(device.source(), event.key_code().into(), event.state(), time, serial);
                    if let Some(action) = resolution.action {
                        self.process_common_key_action(action, serial, time);
                    }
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
                        let modifier_mask_before = shortcut_modifier_mask(current_keyboard_modifier_and_layout(&keyboard, self).0);
                        keyboard.with_xkb_state(self, |mut context| {
                            context.set_modifier_mask(mods_depressed, mods_latched, mods_locked, group)
                        });
                        let modifier_mask_after = shortcut_modifier_mask(current_keyboard_modifier_and_layout(&keyboard, self).0);

                        if modifier_mask_before != modifier_mask_after {
                            let serial = SERIAL_COUNTER.next_serial();
                            let time = self.core.now_input();
                            let activation_allowed = self.core.shortcut_activation_allowed(self.core.current_shortcut_scope());
                            let pressed_keys = self.core.input_state.keyboard.pressed_keys();
                            if let Some(action) =
                                self.core
                                    .handle_modifier_mask_change(modifier_mask_after, &pressed_keys, activation_allowed, serial, time)
                            {
                                self.process_common_key_action(action, serial, time);
                            }
                        }
                    }
                }
            }

            InputEvent::DeviceRemoved { device } => {
                self.core.input_state.keyboard.stop_key_repeat();
                self.teardown_source_keys(device.source());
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
    pub(super) fn on_keyboard_key(&mut self, keycode: u32, state: KeyState, time: InputTime, serial: Serial) -> KeyResolution {
        self.restore_configured_keymap();
        self.on_keyboard_key_from_source(KeyboardSource::MAIN, keycode, state, time, serial)
    }

    fn on_keyboard_key_from_source(
        &mut self,
        source: KeyboardSource,
        keycode: u32,
        state: KeyState,
        time: InputTime,
        serial: Serial,
    ) -> KeyResolution {
        let resolution = self.process_key_event(source, keycode, state, time, serial, KeyResolutionMode::Normal);
        if resolution.action.is_none()
            && let Some(KeyboardFocusTarget::Window(window)) = self.core.current_keyboard_focus()
            && let Some(window) = self.core.workspace_manager.active_workspace().find_window(|elem| elem.0 == window)
        {
            self.core.update_last_user_interaction(&window);
        }
        resolution
    }

    fn process_key_event(
        &mut self,
        source: KeyboardSource,
        keycode: u32,
        state: KeyState,
        time: InputTime,
        serial: Serial,
        mode: KeyResolutionMode,
    ) -> KeyResolution {
        let keycode = Keycode::new(keycode);
        let keyboard = self.core.seat.get_keyboard().unwrap();
        let session_locked = self.core.session_is_locked();
        if matches!(mode, KeyResolutionMode::Normal) {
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

            if session_locked && keyboard.is_grabbed() {
                // This can happen if an IME re-grabs after the session becomes locked.  Smithay
                // doesn't let us intercept that in the associated protocol handler.  It would be nice
                // to support IMEs for password input while locked, but we have no way of knowing right
                // now if we can trust the application to be a real, trusted IME, or something that
                // wants to log keystrokes.
                keyboard.unset_grab(self);
            }
        }

        let scope = self.core.current_shortcut_scope();
        let (raw_modifier_mask, active_layout) = current_keyboard_modifier_and_layout(&keyboard, self);
        let state_before = KeyContextState {
            raw_modifier_mask,
            active_layout,
            modifiers: keyboard.modifier_state(),
        };

        let result = keyboard.input_intercept(source, self, keycode, state, |data, modifiers, handle| {
            let keysym = handle.modified_sym();
            data.core.input_state.keyboard.track_key(source, keycode, state, Some(keysym));
            let pressed_keys = data.core.input_state.keyboard.pressed_keys();
            let context = key_context_from_handle(&handle, keycode, state_before, *modifiers, pressed_keys);
            tracing::trace!(
                ?state,
                mods = ?modifiers,
                keysym = ::xkbcommon::xkb::keysym_get_name(context.keysym),
                "keysym"
            );
            match mode {
                KeyResolutionMode::Normal => data.core.resolve_key_action(state, &context, scope, serial, time),
                KeyResolutionMode::Teardown => data.core.resolve_key_action_teardown(state, &context, serial, time),
            }
        });

        match result {
            Some((resolution, mods_changed)) => {
                if resolution.forward {
                    keyboard.input_forward(self, keycode, state, serial, time, mods_changed);
                    if matches!(mode, KeyResolutionMode::Normal) {
                        self.core.input_state.keyboard.drive_key_repeat(&keyboard, keycode, state, time);
                    }
                }
                resolution
            }
            None => {
                self.core.input_state.keyboard.track_key(source, keycode, state, None);
                KeyResolution::none()
            }
        }
    }

    pub(super) fn cancel_shortcut_tap_candidate(&mut self) {
        self.core.input_state.keyboard.runtime.cancel_tap();
    }

    fn activate_virtual_keyboard_keymap(&mut self, device: &VirtualKeyboardDevice) {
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

    pub(super) fn teardown_source_keys(&mut self, source: KeyboardSource) {
        let time = self.core.now_input();
        for keycode in self.core.input_state.keyboard.held_keys_for_source(source) {
            let serial = SERIAL_COUNTER.next_serial();
            self.process_key_event(source, keycode.raw(), KeyState::Released, time, serial, KeyResolutionMode::Teardown);
        }
        if self.core.input_state.keyboard.sources_with_held_keys().is_empty() {
            self.core.input_state.keyboard.runtime.clear_all();
        }
    }

    pub(crate) fn release_all_keys(&mut self) {
        self.core.input_state.keyboard.stop_key_repeat();
        let sources = self.core.input_state.keyboard.sources_with_held_keys();
        if sources.is_empty() {
            self.core.input_state.keyboard.runtime.clear_all();
        } else {
            for source in sources {
                self.teardown_source_keys(source);
            }
        }
    }

    pub(in crate::core) fn install_keyboard_grab<G>(&mut self, grab: G, serial: Serial, time: InputTime) -> bool
    where
        G: KeyboardGrab<Self> + 'static,
    {
        if self.core.session_is_locked() {
            tracing::warn!("Refusing to install keyboard grab while session is locked");
            false
        } else if let Some(keyboard) = self.core.seat.get_keyboard() {
            if let Some(key) = self.core.input_state.keyboard.runtime.disarm_armed() {
                self.core.release_client_binding_for_key(&key, serial, time);
            }
            self.core.input_state.keyboard.runtime.cancel_tap();
            keyboard.set_grab(self, grab, serial);
            true
        } else {
            false
        }
    }

    fn apply_configured_shortcut_change<ActionType>(
        &mut self,
        event: channel::Event<ShortcutChange<ActionType>>,
        shortcuts: impl for<'a> FnOnce(&'a mut KeyboardState<BackendData>) -> &'a mut KeyboardShorctutsConfig<ActionType>,
        activatable: impl Fn(&ActionType) -> bool,
    ) where
        ActionType: FromStr + Clone + PartialEq + 'static,
        <ActionType as FromStr>::Err: fmt::Display,
    {
        let change = apply_shortcut_change(shortcuts(&mut self.core.input_state.keyboard), event);
        match change {
            Some(AppliedShortcutChange::Added(key, action)) if activatable(&action) => {
                self.core.input_state.keyboard.runtime.deaden_key(&key);
                self.revoke_conflicting_client_shortcuts_for_configured(&key);
            }
            Some(AppliedShortcutChange::Added(_, _)) => (),
            Some(AppliedShortcutChange::Removed(key)) => {
                let keyboard = &mut self.core.input_state.keyboard;
                if !keyboard.client_shortcuts.contains_key(&key) {
                    keyboard.runtime.deaden_key(&key);
                }
            }
            None => (),
        }
    }

    fn revoke_conflicting_client_shortcuts_for_configured(&mut self, configured_key: &ShortcutKey) {
        if self.core.input_state.keyboard.client_shortcuts.contains_key(configured_key) {
            self.core.input_state.keyboard.revoke_matching_client_shortcuts(configured_key);
        }

        let other_keys = self
            .core
            .input_state
            .keyboard
            .client_shortcuts
            .keys()
            .filter(|client_key| *client_key != configured_key)
            .copied()
            .collect::<Vec<_>>();
        if !other_keys.is_empty()
            && let Some(keyboard) = self.core.seat.get_keyboard()
        {
            let scanned = keyboard.with_xkb_state(self, |ctx| {
                let xkb = ctx.xkb().lock().unwrap();
                other_keys
                    .iter()
                    .filter(|client_key| configured_client_keys_conflict(&xkb, configured_key, client_key))
                    .copied()
                    .collect::<Vec<_>>()
            });
            for key in scanned {
                self.core.input_state.keyboard.revoke_matching_client_shortcuts(&key);
            }
        }
    }

    fn client_key_conflicts_with_configured_keymap(&mut self, client_key: &ShortcutKey) -> bool {
        let configured_keys = self.core.input_state.keyboard.activatable_configured_shortcut_keys();
        if configured_keys.is_empty() {
            false
        } else if let Some(keyboard) = self.core.seat.get_keyboard() {
            keyboard.with_xkb_state(self, |ctx| {
                let xkb = ctx.xkb().lock().unwrap();
                configured_keys
                    .iter()
                    .any(|configured_key| configured_client_keys_conflict(&xkb, configured_key, client_key))
            })
        } else {
            false
        }
    }
}

impl<BackendData: Backend + 'static> XxHotkeyHandler for Xfwl4State<BackendData> {
    fn xx_hotkey_state(&mut self) -> &mut XxHotkeyState {
        &mut self.core.input_state.keyboard.xx_hotkey_state
    }

    fn hotkey_commit(&mut self, hotkey: XxHotkeyHandle, request: XxHotkeyCommitRequest) {
        if let XxHotkeyTrigger::Key { modifiers, keysym } = request.trigger() {
            let key = ShortcutKey::new(keysym, modifiers_to_mask(modifiers));
            let seat = request.seat().map(Seat::<Xfwl4State<BackendData>>::from_resource);
            if !key.is_acceptable_trigger() {
                request.deny(
                    DenyReason::NotPermitted,
                    &gettext("The provided shortcut trigger is not an acceptable combination"),
                );
            } else if matches!(seat, Some(None)) {
                request.deny(
                    DenyReason::NotPermitted,
                    &gettext("The seat associated with this shortcut was removed"),
                );
            } else if self.core.input_state.keyboard.exact_configured_shortcut_bound(&key)
                || self
                    .core
                    .input_state
                    .keyboard
                    .client_shortcut_bound(&key, seat.as_ref().and_then(Option::as_ref), &hotkey)
                || self.client_key_conflicts_with_configured_keymap(&key)
            {
                request.deny(
                    DenyReason::AlreadyBound,
                    &gettext("The provided shortcut trigger is already bound to another action"),
                );
            } else if let Some(active_hotkey) = request.accept() {
                self.core.input_state.keyboard.set_client_shortcut(key, active_hotkey, &hotkey);
            }
        } else {
            request.deny(DenyReason::NotPermitted, &gettext("Button hotkeys are not supported"));
        }
    }

    fn hotkey_destroyed(&mut self, handle: XxHotkeyHandle) {
        self.core.input_state.keyboard.forget_global_shortcut(handle);
    }
}

impl<BackendData: Backend + 'static> Xfwl4Core<BackendData> {
    fn shortcut_activation_allowed(&self, scope: ShortcutScope) -> bool {
        scope == ShortcutScope::All && self.seat.get_keyboard().is_some_and(|keyboard| !keyboard.is_grabbed())
    }

    fn reserved_shortcut(&self, context: &KeyContext) -> Option<ReservedShortcut> {
        let modifier_mask = context.mask_before;
        let quit_key = context
            .configured_candidates
            .iter()
            .copied()
            .find(|keysym| is_reserved_quit_shortcut(modifier_mask, *keysym));
        if let Some(keysym) = quit_key {
            if self.session_is_locked() {
                Some(ReservedShortcut::SuppressedQuit)
            } else {
                Some(ReservedShortcut::Execute(ShortcutKey::new(keysym, modifier_mask), Binding::Quit))
            }
        } else {
            context
                .configured_candidates
                .iter()
                .copied()
                .find(|keysym| is_reserved_vt_switch_shortcut(*keysym))
                .map(|keysym| {
                    let action = Binding::VtSwitch((keysym.raw() - xkb::KEY_XF86Switch_VT_1 + 1) as i32);
                    ReservedShortcut::Execute(ShortcutKey::new(keysym, modifier_mask), action)
                })
        }
    }

    fn release_client_binding_for_key(&self, key: &ShortcutKey, serial: Serial, time: InputTime) {
        if let Some(Binding::Client(hotkey)) = self.input_state.keyboard.resolve_key(key, &self.seat) {
            hotkey.released(serial, time);
        }
    }

    fn revoke_conflicting_client_shortcuts_for_pressed(&mut self, context: &KeyContext) {
        let conflicting = self
            .input_state
            .keyboard
            .client_shortcuts
            .keys()
            .filter(|client_key| {
                shortcut_modifier_mask(client_key.modifiers) == context.mask_before
                    && context.level0_candidates.contains(&client_key.keysym)
            })
            .copied()
            .collect::<Vec<_>>();
        for key in conflicting {
            self.input_state.keyboard.revoke_matching_client_shortcuts(&key);
        }
    }

    fn action_for_binding(&mut self, binding: Binding, keycode: Keycode, tap: bool, serial: Serial, time: InputTime) -> Option<Binding> {
        if !tap
            && matches!(
                &binding,
                Binding::Wm(WmShortcutAction::CycleWindows | WmShortcutAction::CycleReverseWindows)
            )
        {
            self.cycling_state.set_pending_cycle_key(keycode);
            Some(binding)
        } else if tap && let Binding::Client(hotkey) = &binding {
            self.input_state.keyboard.record_hotkey_trigger(serial);
            hotkey.triggered(serial, time);
            hotkey.released(serial, time);
            None
        } else {
            Some(binding)
        }
    }

    pub(in crate::core) fn resolve_key_action(
        &mut self,
        state: KeyState,
        context: &KeyContext,
        scope: ShortcutScope,
        serial: Serial,
        time: InputTime,
    ) -> KeyResolution {
        let activation_allowed = self.shortcut_activation_allowed(scope);
        if state == KeyState::Pressed || !activation_allowed {
            self.input_state.keyboard.runtime.cancel_tap();
            if let Some(key) = self.input_state.keyboard.runtime.disarm_armed() {
                self.release_client_binding_for_key(&key, serial, time);
            }
        }

        match state {
            KeyState::Pressed => self.resolve_key_press(context, activation_allowed, serial, time),
            KeyState::Released => self.resolve_key_release(context, activation_allowed, serial, time),
        }
    }

    pub(in crate::core) fn resolve_key_action_teardown(
        &mut self,
        state: KeyState,
        context: &KeyContext,
        serial: Serial,
        time: InputTime,
    ) -> KeyResolution {
        match state {
            KeyState::Released => {
                self.input_state.keyboard.runtime.cancel_tap();
                if let Some(held) = self.input_state.keyboard.runtime.take_held(context.keycode) {
                    if held.state == HeldState::Armed {
                        self.release_client_binding_for_key(&held.key, serial, time);
                    }
                    KeyResolution::none()
                } else {
                    KeyResolution::forwarded()
                }
            }
            KeyState::Pressed => KeyResolution::forwarded(),
        }
    }

    fn resolve_key_press(&mut self, context: &KeyContext, activation_allowed: bool, serial: Serial, time: InputTime) -> KeyResolution {
        if let Some(reserved) = self.reserved_shortcut(context) {
            match reserved {
                ReservedShortcut::SuppressedQuit => KeyResolution::forwarded(),
                ReservedShortcut::Execute(key, binding) => {
                    self.input_state.keyboard.runtime.push_held(context.keycode, key, HeldState::Dead);
                    KeyResolution::with_action(false, binding)
                }
            }
        } else if activation_allowed {
            let matched = self
                .input_state
                .keyboard
                .resolve(context, &self.seat)
                .filter(|(key, _)| activation_precondition_holds(key, context.keycode, &context.pressed_keys));
            let action = if let Some((key, binding)) = matched {
                if matches!(binding, Binding::Wm(_) | Binding::Command(_)) {
                    self.revoke_conflicting_client_shortcuts_for_pressed(context);
                }
                if context.modifier_contributing {
                    self.input_state.keyboard.runtime.set_tap(context.keycode, key, binding);
                    None
                } else {
                    let action = self.action_for_binding(binding, context.keycode, false, serial, time);
                    self.input_state.keyboard.runtime.push_held(context.keycode, key, HeldState::Armed);
                    action
                }
            } else {
                None
            };

            if let Some(action) = action {
                KeyResolution::with_action(false, action)
            } else if context.mask_before != context.mask_after
                && let Some(binding) =
                    self.handle_modifier_mask_change(context.mask_after, &context.pressed_keys, activation_allowed, serial, time)
            {
                KeyResolution::with_action(true, binding)
            } else {
                KeyResolution::forwarded()
            }
        } else {
            KeyResolution::forwarded()
        }
    }

    fn resolve_key_release(&mut self, context: &KeyContext, activation_allowed: bool, serial: Serial, time: InputTime) -> KeyResolution {
        let candidate = self.input_state.keyboard.runtime.take_tap();
        let tap_fired = activation_allowed
            && candidate.as_ref().is_some_and(|candidate| {
                candidate.keycode == context.keycode && self.input_state.keyboard.binding_is_bound(&candidate.binding, &self.seat)
            });
        let tap_action = if tap_fired {
            candidate.and_then(|candidate| self.action_for_binding(candidate.binding, context.keycode, true, serial, time))
        } else {
            None
        };

        let held = self.input_state.keyboard.runtime.take_held(context.keycode);
        if let Some(held) = &held
            && held.state == HeldState::Armed
        {
            self.release_client_binding_for_key(&held.key, serial, time);
        }

        if held.is_some() {
            KeyResolution::none()
        } else {
            if let Some(key) = self
                .input_state
                .keyboard
                .runtime
                .disarm_armed_if_required_modifiers_lost(context.mask_after)
            {
                self.release_client_binding_for_key(&key, serial, time);
            }

            let action = if tap_fired {
                tap_action
            } else if context.mask_before != context.mask_after && activation_allowed {
                self.handle_modifier_mask_change(context.mask_after, &context.pressed_keys, activation_allowed, serial, time)
            } else {
                None
            };

            match action {
                Some(action) => KeyResolution::with_action(true, action),
                None => KeyResolution::forwarded(),
            }
        }
    }

    fn handle_modifier_mask_change(
        &mut self,
        mask_after: ModifierMask,
        pressed_keys: &[(Keycode, Keysym)],
        activation_allowed: bool,
        serial: Serial,
        time: InputTime,
    ) -> Option<Binding> {
        let (disarmed, selected) = self
            .input_state
            .keyboard
            .rearm(mask_after, pressed_keys, activation_allowed, &self.seat);
        if let Some(key) = disarmed {
            self.release_client_binding_for_key(&key, serial, time);
        }
        selected.and_then(|(keycode, binding)| self.action_for_binding(binding, keycode, false, serial, time))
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
        modifier_mask: ModifierMask,
        keysym: Keysym,
    ) -> Option<WmShortcutAction> {
        let key = ShortcutKey::new(keysym, modifier_mask);
        self.input_state.keyboard.wm_action_for(&key)
    }
}

fn shortcut_modifier_mask(mask: ModifierMask) -> ModifierMask {
    mask & !IGNORED_MODIFIERS
}

fn is_wm_shortcut_activatable(action: WmShortcutAction) -> bool {
    !matches!(
        action,
        WmShortcutAction::Cancel | WmShortcutAction::Down | WmShortcutAction::Left | WmShortcutAction::Right | WmShortcutAction::Up
    )
}

fn configured_candidate_keysyms_from_parts(modified_keysym: Keysym, raw_keysym: Option<Keysym>, level0_keysyms: &[Keysym]) -> Vec<Keysym> {
    let mut keysyms = Vec::new();
    let mut push = |keysym: Keysym| {
        if keysym != Keysym::NoSymbol && !keysyms.contains(&keysym) {
            keysyms.push(keysym);
        }
    };
    push(modified_keysym);
    if let Some(raw_keysym) = raw_keysym {
        push(raw_keysym);
    }
    for keysym in level0_keysyms {
        push(*keysym);
    }
    keysyms
}

fn keymap_level0_candidate_keysyms(xkb: &Xkb, keycode: Keycode, active_layout: Layout) -> Vec<Keysym> {
    std::iter::once(active_layout)
        .chain(xkb.layouts().filter(|layout| *layout != active_layout))
        .flat_map(|layout| xkb.raw_syms_for_key_in_layout(keycode, layout).iter().copied())
        .filter(|keysym| *keysym != Keysym::NoSymbol)
        .fold(Vec::new(), |mut keysyms, keysym| {
            if !keysyms.contains(&keysym) {
                keysyms.push(keysym);
            }
            keysyms
        })
}

pub(in crate::core) fn key_context_from_handle(
    handle: &KeysymHandle<'_>,
    keycode: Keycode,
    state_before: KeyContextState,
    modifiers_after: ModifiersState,
    pressed_keys: Vec<(Keycode, Keysym)>,
) -> KeyContext {
    let keysym = handle.modified_sym();
    let raw_keysym = handle.raw_latin_sym_or_raw_current_sym();
    let (modifier_mask_after, active_layout_after, level0_candidates) = {
        let xkb = handle.xkb().lock().unwrap();
        // SAFETY: The state is not used outside of this locked Xkb borrow.
        let state = unsafe { xkb.state() };
        let modifier_mask_after = state.modifier_mask();
        let active_layout_after = xkb.active_layout();
        let level0_candidates = keymap_level0_candidate_keysyms(&xkb, keycode, active_layout_after);
        (modifier_mask_after, active_layout_after, level0_candidates)
    };
    let configured_candidates = configured_candidate_keysyms_from_parts(keysym, raw_keysym, &level0_candidates);
    let modifier_contributing = keysym.is_modifier_key()
        || state_before.raw_modifier_mask != modifier_mask_after
        || state_before.active_layout != active_layout_after;
    KeyContext {
        keycode,
        keysym,
        configured_candidates,
        level0_candidates,
        mask_before: shortcut_modifier_mask(state_before.raw_modifier_mask),
        mask_after: shortcut_modifier_mask(modifier_mask_after),
        raw_modifier_mask_after: modifier_mask_after,
        active_layout_after,
        modifiers_before: state_before.modifiers,
        modifiers_after,
        modifier_contributing,
        pressed_keys,
    }
}

fn resolve_configured_with<Wm, Command>(context: &KeyContext, wm_lookup: Wm, command_lookup: Command) -> Option<(ShortcutKey, Binding)>
where
    Wm: Fn(&ShortcutKey) -> Option<WmShortcutAction>,
    Command: Fn(&ShortcutKey) -> Option<CommandShortcut>,
{
    let modifier_mask = context.mask_before;
    context
        .configured_candidates
        .iter()
        .find_map(|keysym| {
            let key = ShortcutKey::new(*keysym, modifier_mask);
            wm_lookup(&key)
                .filter(|action| is_wm_shortcut_activatable(*action))
                .map(|action| (key, Binding::Wm(action)))
        })
        .or_else(|| {
            context.configured_candidates.iter().find_map(|keysym| {
                let key = ShortcutKey::new(*keysym, modifier_mask);
                command_lookup(&key).map(|command| (key, Binding::Command(command)))
            })
        })
}

fn modifier_keysym_mask(keysym: Keysym) -> ModifierMask {
    match keysym {
        Keysym::Shift_L | Keysym::Shift_R => ModifierMask::SHIFT,
        Keysym::Control_L | Keysym::Control_R => ModifierMask::CONTROL,
        Keysym::Alt_L | Keysym::Alt_R => ModifierMask::MOD1,
        Keysym::Meta_L | Keysym::Meta_R => ModifierMask::META,
        Keysym::Super_L | Keysym::Super_R => ModifierMask::SUPER,
        Keysym::Hyper_L | Keysym::Hyper_R => ModifierMask::HYPER,
        Keysym::ISO_Level3_Shift | Keysym::Mode_switch => ModifierMask::MOD5,
        Keysym::ISO_Level5_Shift => ModifierMask::MOD3,
        Keysym::Num_Lock => ModifierMask::MOD2,
        _ => ModifierMask::empty(),
    }
}

fn activation_precondition_holds(shortcut: &ShortcutKey, trigger_keycode: Keycode, pressed_keys: &[(Keycode, Keysym)]) -> bool {
    let required_modifiers = shortcut_modifier_mask(shortcut.modifiers);
    pressed_keys.iter().all(|(keycode, keysym)| {
        *keycode == trigger_keycode || {
            let modifier_mask = modifier_keysym_mask(*keysym);
            !modifier_mask.is_empty() && (modifier_mask & required_modifiers) == modifier_mask
        }
    })
}

pub(in crate::core) fn current_keyboard_modifier_and_layout<BackendData: Backend + 'static>(
    keyboard: &KeyboardHandle<Xfwl4State<BackendData>>,
    data: &mut Xfwl4State<BackendData>,
) -> (ModifierMask, Layout) {
    keyboard.with_xkb_state(data, |ctx| {
        let xkb = ctx.xkb().lock().unwrap();
        // SAFETY: The state is not used outside of this locked Xkb borrow.
        let state = unsafe { xkb.state() };
        (state.modifier_mask(), xkb.active_layout())
    })
}

fn is_reserved_quit_shortcut(modifier_mask: ModifierMask, keysym: Keysym) -> bool {
    modifier_mask == (ModifierMask::CONTROL | ModifierMask::MOD1) && keysym == Keysym::BackSpace
}

fn is_reserved_vt_switch_shortcut(keysym: Keysym) -> bool {
    (xkb::KEY_XF86Switch_VT_1..=xkb::KEY_XF86Switch_VT_12).contains(&keysym.raw())
}

fn apply_shortcut_change<ActionType>(
    shortcuts: &mut KeyboardShorctutsConfig<ActionType>,
    event: channel::Event<ShortcutChange<ActionType>>,
) -> Option<AppliedShortcutChange<ActionType>>
where
    ActionType: FromStr + Clone + PartialEq + 'static,
    <ActionType as FromStr>::Err: fmt::Display,
{
    match event {
        channel::Event::Msg(ShortcutChange::Added(key, action)) => {
            shortcuts.set_action_for_shortcut(key, action.clone());
            Some(AppliedShortcutChange::Added(key, action))
        }
        channel::Event::Msg(ShortcutChange::Removed(key)) => {
            shortcuts.remove_shortcut(&key);
            Some(AppliedShortcutChange::Removed(key))
        }
        channel::Event::Closed => None,
    }
}

fn is_dead_keysym(keysym: Keysym) -> bool {
    (Keysym::dead_grave..=Keysym::dead_currency).contains(&keysym)
        || (Keysym::dead_a..=Keysym::dead_hamza).contains(&keysym)
        || (Keysym::dead_lowline..=Keysym::dead_longsolidusoverlay).contains(&keysym)
}

fn modifiers_to_mask(modifiers: Modifiers) -> ModifierMask {
    [
        (Modifiers::Shift, ModifierMask::SHIFT),
        (Modifiers::Ctrl, ModifierMask::CONTROL),
        (Modifiers::Alt, ModifierMask::MOD1),
        (Modifiers::Super, ModifierMask::SUPER),
    ]
    .iter()
    .fold(ModifierMask::empty(), |mask, (modifier, bit)| {
        if modifiers.contains(*modifier) { mask | *bit } else { mask }
    })
}

fn keymap_configured_candidate_keysyms(xkb: &Xkb, keycode: Keycode, active_layout: Layout, modifiers: ModifierMask) -> Vec<Keysym> {
    let level0_keysyms = keymap_level0_candidate_keysyms(xkb, keycode, active_layout);
    let keymap = unsafe { xkb.keymap() };
    let shift_level = if shortcut_modifier_mask(modifiers).contains(ModifierMask::SHIFT) {
        1
    } else {
        0
    };
    let level = if keymap.num_levels_for_key(keycode, active_layout.0) > shift_level {
        shift_level
    } else {
        0
    };
    let modified_keysym = keymap
        .key_get_syms_by_level(keycode, active_layout.0, level)
        .first()
        .copied()
        .unwrap_or(Keysym::NoSymbol);
    let raw_keysym = xkb.raw_syms_for_key_in_layout(keycode, active_layout).first().copied();
    configured_candidate_keysyms_from_parts(modified_keysym, raw_keysym, &level0_keysyms)
}

fn triggers_conflict_in_keycode_candidates(
    configured_key: &ShortcutKey,
    client_key: &ShortcutKey,
    candidates: impl IntoIterator<Item = (Vec<Keysym>, Vec<Keysym>)>,
) -> bool {
    if shortcut_modifier_mask(configured_key.modifiers) != shortcut_modifier_mask(client_key.modifiers) {
        false
    } else {
        candidates.into_iter().any(|(configured_keysyms, client_keysyms)| {
            configured_keysyms.contains(&configured_key.keysym) && client_keysyms.contains(&client_key.keysym)
        })
    }
}

fn configured_client_keys_conflict(xkb: &Xkb, configured_key: &ShortcutKey, client_key: &ShortcutKey) -> bool {
    if configured_key == client_key {
        true
    } else if shortcut_modifier_mask(configured_key.modifiers) != shortcut_modifier_mask(client_key.modifiers) {
        false
    } else {
        let keymap = unsafe { xkb.keymap() };
        let active_layout = xkb.active_layout();
        triggers_conflict_in_keycode_candidates(
            configured_key,
            client_key,
            (keymap.min_keycode().raw()..=keymap.max_keycode().raw()).map(|raw_keycode| {
                let keycode = Keycode::new(raw_keycode);
                (
                    keymap_configured_candidate_keysyms(xkb, keycode, active_layout, configured_key.modifiers),
                    keymap_level0_candidate_keysyms(xkb, keycode, active_layout),
                )
            }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Binding, CommandShortcut, HeldState, KeyContext, ModifierMask, ShortcutKey, ShortcutRuntime, WmShortcutAction,
        activation_precondition_holds, configured_candidate_keysyms_from_parts, resolve_configured_with,
        triggers_conflict_in_keycode_candidates,
    };
    use smithay::input::keyboard::{Layout, ModifiersState};
    use xkbcommon::xkb::{Keycode, Keysym};

    #[test]
    fn candidate_order_and_deduplication() {
        let candidates = configured_candidate_keysyms_from_parts(
            Keysym::d,
            Some(Keysym::d),
            &[Keysym::NoSymbol, Keysym::d, Keysym::Cyrillic_ve, Keysym::Cyrillic_ve],
        );
        assert_eq!(candidates, vec![Keysym::d, Keysym::Cyrillic_ve]);
    }

    #[test]
    fn resolver_family_major_and_nav_fallback() {
        let map = ModifierMask::MOD1;
        let context = KeyContext {
            keycode: Keycode::new(38),
            keysym: Keysym::d,
            configured_candidates: vec![Keysym::d, Keysym::Cyrillic_ve],
            level0_candidates: vec![Keysym::d, Keysym::Cyrillic_ve],
            mask_before: map,
            mask_after: map,
            raw_modifier_mask_after: map,
            active_layout_after: Layout(0),
            modifiers_before: ModifiersState::default(),
            modifiers_after: ModifiersState::default(),
            modifier_contributing: false,
            pressed_keys: Vec::new(),
        };
        let command_key = ShortcutKey::new(Keysym::d, map);
        let wm_key = ShortcutKey::new(Keysym::Cyrillic_ve, map);
        let command = CommandShortcut {
            argv0: "true".into(),
            args: Vec::new(),
        };
        let resolved = resolve_configured_with(
            &context,
            |key| (*key == wm_key).then_some(WmShortcutAction::CloseWindow),
            |key| (*key == command_key).then(|| command.clone()),
        );
        assert_eq!(resolved, Some((wm_key, Binding::Wm(WmShortcutAction::CloseWindow))));

        let nav_key = ShortcutKey::new(Keysym::d, map);
        let resolved = resolve_configured_with(
            &context,
            |key| (*key == nav_key).then_some(WmShortcutAction::Cancel),
            |key| (*key == nav_key).then(|| command.clone()),
        );
        assert_eq!(resolved, Some((nav_key, Binding::Command(command))));
    }

    #[test]
    fn activation_precondition_allows_only_modifiers_and_trigger() {
        let shortcut = ShortcutKey::new(Keysym::a, ModifierMask::CONTROL);
        let trigger = Keycode::new(38);
        let ctrl = Keycode::new(37);
        assert!(activation_precondition_holds(
            &shortcut,
            trigger,
            &[(ctrl, Keysym::Control_L), (trigger, Keysym::a)]
        ));
        assert!(!activation_precondition_holds(
            &shortcut,
            trigger,
            &[(ctrl, Keysym::Control_L), (trigger, Keysym::a), (Keycode::new(39), Keysym::b)]
        ));
        assert!(!activation_precondition_holds(
            &shortcut,
            trigger,
            &[(Keycode::new(66), Keysym::Caps_Lock), (trigger, Keysym::a)]
        ));
    }

    #[test]
    fn runtime_swallows_dead_held_and_selects_oldest_rearm() {
        let mut runtime = ShortcutRuntime::default();
        let key = ShortcutKey::new(Keysym::a, ModifierMask::CONTROL);
        runtime.push_held(Keycode::new(38), key, HeldState::Armed);
        assert!(runtime.take_held(Keycode::new(38)).is_some());

        let older = ShortcutKey::new(Keysym::b, ModifierMask::CONTROL);
        let newer = ShortcutKey::new(Keysym::c, ModifierMask::CONTROL);
        runtime.push_held(Keycode::new(39), older, HeldState::Disarmed);
        runtime.push_held(Keycode::new(40), newer, HeldState::Disarmed);
        runtime.deaden_key(&older);
        let candidates = runtime
            .held
            .iter()
            .filter(|held| held.state == HeldState::Disarmed && held.key.modifiers == ModifierMask::CONTROL)
            .collect::<Vec<_>>();
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].keycode, Keycode::new(40));

        runtime.set_tap(Keycode::new(41), newer, Binding::Wm(WmShortcutAction::ShadeWindow));
        runtime.deaden_key(&newer);
        assert!(runtime.take_tap().is_none());
    }

    #[test]
    fn runtime_disarms_only_when_required_modifiers_are_lost() {
        let mut runtime = ShortcutRuntime::default();
        let key = ShortcutKey::new(Keysym::a, ModifierMask::CONTROL | ModifierMask::SHIFT);
        runtime.push_held(Keycode::new(38), key, HeldState::Armed);
        assert!(
            runtime
                .disarm_armed_if_required_modifiers_lost(ModifierMask::CONTROL | ModifierMask::SHIFT)
                .is_none()
        );
        assert!(matches!(runtime.held[0].state, HeldState::Armed));
        assert!(runtime.disarm_armed_if_required_modifiers_lost(ModifierMask::SHIFT).is_some());
        assert!(matches!(runtime.held[0].state, HeldState::Disarmed));
    }

    #[test]
    fn modifier_keysym_triggers_are_acceptable() {
        assert!(ShortcutKey::new(Keysym::Super_L, ModifierMask::empty()).is_acceptable_trigger());
        assert!(ShortcutKey::new(Keysym::Shift_L, ModifierMask::CONTROL).is_acceptable_trigger());
        assert!(!ShortcutKey::new(Keysym::BackSpace, ModifierMask::CONTROL | ModifierMask::MOD1).is_acceptable_trigger());
    }

    #[test]
    fn candidate_matching_and_conflicts() {
        let keysyms = configured_candidate_keysyms_from_parts(
            Keysym::numbersign,
            Some(Keysym::_5),
            &[Keysym::NoSymbol, Keysym::_5, Keysym::d, Keysym::_5],
        );
        assert_eq!(keysyms, vec![Keysym::numbersign, Keysym::_5, Keysym::d]);

        let modifiers = ModifierMask::MOD1 | ModifierMask::SHIFT;
        let configured = ShortcutKey::new(Keysym::numbersign, modifiers);
        let client = ShortcutKey::new(Keysym::_5, modifiers);
        assert!(triggers_conflict_in_keycode_candidates(
            &configured,
            &client,
            vec![(vec![Keysym::numbersign, Keysym::_5], vec![Keysym::_5])]
        ));
        assert!(!triggers_conflict_in_keycode_candidates(
            &configured,
            &client,
            vec![(vec![Keysym::d], vec![Keysym::d])]
        ));
        assert!(!triggers_conflict_in_keycode_candidates(
            &configured,
            &ShortcutKey::new(Keysym::_5, ModifierMask::MOD1),
            vec![(vec![Keysym::numbersign, Keysym::_5], vec![Keysym::_5])]
        ));
    }

    #[test]
    fn runtime_tap_cancel_and_teardown_clear() {
        let mut runtime = ShortcutRuntime::default();
        let key = ShortcutKey::new(Keysym::Super_L, ModifierMask::SUPER);
        runtime.set_tap(Keycode::new(133), key, Binding::Wm(WmShortcutAction::PopupMenu));
        runtime.cancel_tap();
        assert!(runtime.take_tap().is_none());
        runtime.push_held(Keycode::new(38), key, HeldState::Armed);
        runtime.clear_all();
        assert!(runtime.take_held(Keycode::new(38)).is_none());
    }
}
