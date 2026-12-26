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
use gtk::gdk::ModifierType;
use smithay::{
    backend::input::{Event, InputEvent, InputTime, KeyState, KeyboardKeyEvent},
    desktop::find_popup_root_surface,
    input::keyboard::{
        FilterResult, KeyboardGrab, KeyboardHandle, KeyboardSource, Keysym, KeysymHandle, Layout, ModifiersState, Xkb, keysyms as xkb,
        repeat::KeyRepeat,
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
use xkbcommon::xkb::Keycode;

use crate::{
    backend::Backend,
    core::{
        config::{CommandShortcut, KeyboardShorctutsConfig, ShortcutChange, WmShortcutAction},
        focus::KeyboardFocusTarget,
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
    pub(in crate::core) modifiers: ModifierType,
    _ignored: PhantomData<()>,
}

impl ShortcutKey {
    pub(in crate::core) fn new(keysym: Keysym, modifiers: ModifierType) -> Self {
        Self {
            keysym,
            modifiers: shortcut_modifier_mask(modifiers),
            _ignored: PhantomData::<()>,
        }
    }
}

impl From<ShortcutKey> for (Keysym, ModifierType) {
    fn from(value: ShortcutKey) -> Self {
        (value.keysym, value.modifiers)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::core) enum Binding {
    Quit,
    VtSwitch(i32),
    Wm(WmShortcutAction),
    Command(CommandShortcut),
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
    pub raw_modifier_mask: ModifierType,
    pub active_layout: Layout,
    pub modifiers: ModifiersState,
}

#[derive(Debug, Clone)]
pub(in crate::core) struct KeyContext {
    pub keycode: Keycode,
    pub keysym: Keysym,
    pub configured_candidates: Vec<Keysym>,
    pub mask_before: ModifierType,
    pub mask_after: ModifierType,
    pub raw_modifier_mask_after: ModifierType,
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

    fn disarm_where(&mut self, mut matches: impl FnMut(&Held) -> bool) {
        for held in self.held.iter_mut() {
            if held.state == HeldState::Armed && matches(held) {
                held.state = HeldState::Disarmed;
            }
        }
    }

    fn disarm_armed(&mut self) {
        self.disarm_where(|_| true);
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

    fn disarm_armed_if_required_modifiers_lost(&mut self, mask_after: ModifierType) {
        self.disarm_where(|held| (mask_after & held.key.modifiers) != held.key.modifiers);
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
                let keyboard = &mut state.core.input_state.keyboard;
                apply_shortcut_change(&mut keyboard.wm_shortcuts, &mut keyboard.runtime, event);
            })
            .expect("failed to insert shortcuts config change source");

        let (notifier, command_shortcuts) = KeyboardShorctutsConfig::<CommandShortcut>::new("commands");
        loop_handle
            .insert_source(notifier, move |event, _, state| {
                let keyboard = &mut state.core.input_state.keyboard;
                apply_shortcut_change(&mut keyboard.command_shortcuts, &mut keyboard.runtime, event);
            })
            .expect("failed to insert shortcuts config change source");

        Self {
            key_repeat: KeyRepeat::new(loop_handle),
            wm_shortcuts,
            command_shortcuts,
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

    pub(in crate::core) fn wm_action_for(&self, key: &ShortcutKey) -> Option<WmShortcutAction> {
        self.wm_shortcuts.find(key)
    }

    pub(in crate::core) fn wm_shortcut_key_for(&self, action: WmShortcutAction) -> Option<ShortcutKey> {
        self.wm_shortcuts.find_by_action(&action)
    }

    fn command_action_for(&self, key: &ShortcutKey) -> Option<CommandShortcut> {
        self.command_shortcuts.find(key)
    }

    fn resolve(&self, context: &KeyContext) -> Option<(ShortcutKey, Binding)> {
        resolve_configured_with(context, |key| self.wm_action_for(key), |key| self.command_action_for(key))
    }

    fn resolve_key(&self, key: &ShortcutKey) -> Option<Binding> {
        self.wm_action_for(key)
            .filter(|action| is_wm_shortcut_activatable(*action))
            .map(Binding::Wm)
            .or_else(|| self.command_action_for(key).map(Binding::Command))
    }

    fn binding_is_bound(&self, binding: &Binding) -> bool {
        match binding {
            Binding::Quit | Binding::VtSwitch(_) => true,
            Binding::Wm(action) => self.wm_shortcuts.find_by_action(action).is_some(),
            Binding::Command(command) => self.command_shortcuts.find_by_action(command).is_some(),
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
        mask_after: ModifierType,
        pressed_keys: &[(Keycode, Keysym)],
        activation_allowed: bool,
    ) -> Option<(Keycode, Binding)> {
        self.runtime.disarm_armed();
        if activation_allowed {
            let selected = self
                .runtime
                .held
                .iter()
                .enumerate()
                .filter(|(_, held)| held.state == HeldState::Disarmed && held.key.modifiers == mask_after)
                .find_map(|(index, held)| {
                    let key = held.key;
                    if activation_precondition_holds(&key, held.keycode, pressed_keys) {
                        self.resolve_key(&key).map(|binding| (index, held.keycode, binding))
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
        }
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
                    let resolution =
                        self.on_keyboard_key_from_source(device.source(), event.key_code().into(), event.state(), event.time(), serial);
                    if let Some(action) = resolution.action {
                        self.process_common_key_action(action, serial);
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
                            let activation_allowed = self.core.shortcut_activation_allowed(self.core.current_shortcut_scope());
                            let pressed_keys = self.core.input_state.keyboard.pressed_keys();
                            if let Some(action) =
                                self.core
                                    .handle_modifier_mask_change(modifier_mask_after, &pressed_keys, activation_allowed)
                            {
                                self.process_common_key_action(action, serial);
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
                KeyResolutionMode::Normal => data.core.resolve_key_action(state, &context, scope),
                KeyResolutionMode::Teardown => data.core.resolve_key_action(state, &context, ShortcutScope::ReservedOnly),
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

    pub(in crate::core) fn install_keyboard_grab<G>(&mut self, grab: G, serial: Serial) -> bool
    where
        G: KeyboardGrab<Self> + 'static,
    {
        if self.core.session_is_locked() {
            tracing::warn!("Refusing to install keyboard grab while session is locked");
            false
        } else if let Some(keyboard) = self.core.seat.get_keyboard() {
            self.core.input_state.keyboard.runtime.disarm_armed();
            self.core.input_state.keyboard.runtime.cancel_tap();
            keyboard.set_grab(self, grab, serial);
            true
        } else {
            false
        }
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

    fn action_for_binding(&mut self, binding: Binding, keycode: Keycode, tap: bool) -> Binding {
        if !tap
            && matches!(
                &binding,
                Binding::Wm(WmShortcutAction::CycleWindows | WmShortcutAction::CycleReverseWindows)
            )
        {
            self.cycling_state.set_pending_cycle_key(keycode);
        }
        binding
    }

    pub(in crate::core) fn resolve_key_action(&mut self, state: KeyState, context: &KeyContext, scope: ShortcutScope) -> KeyResolution {
        let activation_allowed = self.shortcut_activation_allowed(scope);
        if state == KeyState::Pressed || !activation_allowed {
            self.input_state.keyboard.runtime.cancel_tap();
            self.input_state.keyboard.runtime.disarm_armed();
        }

        match state {
            KeyState::Pressed => self.resolve_key_press(context, activation_allowed),
            KeyState::Released => self.resolve_key_release(context, activation_allowed),
        }
    }

    fn resolve_key_press(&mut self, context: &KeyContext, activation_allowed: bool) -> KeyResolution {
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
                .resolve(context)
                .filter(|(key, _)| activation_precondition_holds(key, context.keycode, &context.pressed_keys));
            let action = if let Some((key, binding)) = matched {
                if context.modifier_contributing {
                    self.input_state.keyboard.runtime.set_tap(context.keycode, key, binding);
                    None
                } else {
                    let action = self.action_for_binding(binding, context.keycode, false);
                    self.input_state.keyboard.runtime.push_held(context.keycode, key, HeldState::Armed);
                    Some(action)
                }
            } else {
                None
            };

            if let Some(action) = action {
                KeyResolution::with_action(false, action)
            } else if context.mask_before != context.mask_after
                && let Some(binding) = self.handle_modifier_mask_change(context.mask_after, &context.pressed_keys, activation_allowed)
            {
                KeyResolution::with_action(true, binding)
            } else {
                KeyResolution::forwarded()
            }
        } else {
            KeyResolution::forwarded()
        }
    }

    fn resolve_key_release(&mut self, context: &KeyContext, activation_allowed: bool) -> KeyResolution {
        let candidate = self.input_state.keyboard.runtime.take_tap();
        let action = if activation_allowed
            && let Some(candidate) = candidate
            && candidate.keycode == context.keycode
            && self.input_state.keyboard.binding_is_bound(&candidate.binding)
        {
            Some(self.action_for_binding(candidate.binding, context.keycode, true))
        } else {
            None
        };

        let consumed = self.input_state.keyboard.runtime.take_held(context.keycode).is_some();
        if consumed {
            KeyResolution::none()
        } else {
            self.input_state
                .keyboard
                .runtime
                .disarm_armed_if_required_modifiers_lost(context.mask_after);

            let action = action.or_else(|| {
                if context.mask_before != context.mask_after && activation_allowed {
                    self.handle_modifier_mask_change(context.mask_after, &context.pressed_keys, activation_allowed)
                } else {
                    None
                }
            });

            match action {
                Some(action) => KeyResolution::with_action(true, action),
                None => KeyResolution::forwarded(),
            }
        }
    }

    fn handle_modifier_mask_change(
        &mut self,
        mask_after: ModifierType,
        pressed_keys: &[(Keycode, Keysym)],
        activation_allowed: bool,
    ) -> Option<Binding> {
        if let Some((keycode, binding)) = self.input_state.keyboard.rearm(mask_after, pressed_keys, activation_allowed) {
            Some(self.action_for_binding(binding, keycode, false))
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
        let key = ShortcutKey::new(keysym, modifier_mask);
        self.input_state.keyboard.wm_action_for(&key)
    }
}

fn shortcut_modifier_mask(mask: ModifierType) -> ModifierType {
    let mut mask = mask & !IGNORED_MODIFIERS;
    if mask.contains(ModifierType::MOD4_MASK) {
        mask.remove(ModifierType::MOD4_MASK);
        mask.insert(ModifierType::SUPER_MASK);
    }
    mask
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
        let modifier_mask_after = state.gdk_modifier_mask();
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

fn modifier_keysym_mask(keysym: Keysym) -> ModifierType {
    match keysym {
        Keysym::Shift_L | Keysym::Shift_R => ModifierType::SHIFT_MASK,
        Keysym::Control_L | Keysym::Control_R => ModifierType::CONTROL_MASK,
        Keysym::Alt_L | Keysym::Alt_R => ModifierType::MOD1_MASK,
        Keysym::Meta_L | Keysym::Meta_R => ModifierType::META_MASK,
        Keysym::Super_L | Keysym::Super_R => ModifierType::SUPER_MASK,
        Keysym::Hyper_L | Keysym::Hyper_R => ModifierType::HYPER_MASK,
        Keysym::ISO_Level3_Shift | Keysym::Mode_switch => ModifierType::MOD5_MASK,
        Keysym::ISO_Level5_Shift => ModifierType::MOD3_MASK,
        Keysym::Caps_Lock | Keysym::Shift_Lock => ModifierType::LOCK_MASK,
        Keysym::Num_Lock => ModifierType::MOD2_MASK,
        _ => ModifierType::empty(),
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
) -> (ModifierType, Layout) {
    keyboard.with_xkb_state(data, |ctx| {
        let xkb = ctx.xkb().lock().unwrap();
        // SAFETY: The state is not used outside of this locked Xkb borrow.
        let state = unsafe { xkb.state() };
        (state.gdk_modifier_mask(), xkb.active_layout())
    })
}

fn is_reserved_quit_shortcut(modifier_mask: ModifierType, keysym: Keysym) -> bool {
    modifier_mask == (ModifierType::CONTROL_MASK | ModifierType::MOD1_MASK) && keysym == Keysym::BackSpace
}

fn is_reserved_vt_switch_shortcut(keysym: Keysym) -> bool {
    (xkb::KEY_XF86Switch_VT_1..=xkb::KEY_XF86Switch_VT_12).contains(&keysym.raw())
}

fn apply_shortcut_change<ActionType>(
    shortcuts: &mut KeyboardShorctutsConfig<ActionType>,
    runtime: &mut ShortcutRuntime,
    event: channel::Event<ShortcutChange<ActionType>>,
) where
    ActionType: FromStr + Clone + PartialEq + 'static,
    <ActionType as FromStr>::Err: fmt::Display,
{
    match event {
        channel::Event::Msg(ShortcutChange::Added(key, action)) => {
            shortcuts.set_action_for_shortcut(key, action);
            runtime.deaden_key(&key);
        }
        channel::Event::Msg(ShortcutChange::Removed(key)) => {
            shortcuts.remove_shortcut(&key);
            runtime.deaden_key(&key);
        }
        channel::Event::Closed => (),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Binding, CommandShortcut, HeldState, KeyContext, ShortcutKey, ShortcutRuntime, WmShortcutAction, activation_precondition_holds,
        configured_candidate_keysyms_from_parts, resolve_configured_with,
    };
    use gtk::gdk::ModifierType;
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
        let map = ModifierType::MOD1_MASK;
        let context = KeyContext {
            keycode: Keycode::new(38),
            keysym: Keysym::d,
            configured_candidates: vec![Keysym::d, Keysym::Cyrillic_ve],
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
        let shortcut = ShortcutKey::new(Keysym::a, ModifierType::CONTROL_MASK);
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
        let key = ShortcutKey::new(Keysym::a, ModifierType::CONTROL_MASK);
        runtime.push_held(Keycode::new(38), key, HeldState::Armed);
        assert!(runtime.take_held(Keycode::new(38)).is_some());

        let older = ShortcutKey::new(Keysym::b, ModifierType::CONTROL_MASK);
        let newer = ShortcutKey::new(Keysym::c, ModifierType::CONTROL_MASK);
        runtime.push_held(Keycode::new(39), older, HeldState::Disarmed);
        runtime.push_held(Keycode::new(40), newer, HeldState::Disarmed);
        runtime.deaden_key(&older);
        let candidates = runtime
            .held
            .iter()
            .filter(|held| held.state == HeldState::Disarmed && held.key.modifiers == ModifierType::CONTROL_MASK)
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
        let key = ShortcutKey::new(Keysym::a, ModifierType::CONTROL_MASK | ModifierType::SHIFT_MASK);
        runtime.push_held(Keycode::new(38), key, HeldState::Armed);
        runtime.disarm_armed_if_required_modifiers_lost(ModifierType::CONTROL_MASK | ModifierType::SHIFT_MASK);
        assert!(matches!(runtime.held[0].state, HeldState::Armed));
        runtime.disarm_armed_if_required_modifiers_lost(ModifierType::SHIFT_MASK);
        assert!(matches!(runtime.held[0].state, HeldState::Disarmed));
    }

    #[test]
    fn runtime_tap_cancel_and_teardown_clear() {
        let mut runtime = ShortcutRuntime::default();
        let key = ShortcutKey::new(Keysym::Super_L, ModifierType::SUPER_MASK);
        runtime.set_tap(Keycode::new(133), key, Binding::Wm(WmShortcutAction::PopupMenu));
        runtime.cancel_tap();
        assert!(runtime.take_tap().is_none());
        runtime.push_held(Keycode::new(38), key, HeldState::Armed);
        runtime.clear_all();
        assert!(runtime.take_held(Keycode::new(38)).is_none());
    }
}
