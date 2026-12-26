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

use std::{
    cell::Cell,
    collections::HashMap,
    rc::Rc,
    time::{Duration, Instant},
};

use anyhow::anyhow;
use calloop::{LoopHandle, channel, futures::executor};
use gio::{BusType, Cancellable, DBusProxyFlags};
use smithay::{
    backend::input::InputTime,
    desktop::PopupManager,
    input::tablet::{TabletSeatTrait, tool::ProximityOutEvent},
    output::{Output, WeakOutput},
    reexports::{
        wayland_protocols::ext::session_lock::v1::server::ext_session_lock_v1::ExtSessionLockV1,
        wayland_server::{DisplayHandle, Resource, backend::ClientId, protocol::wl_output::WlOutput},
    },
    utils::{IsAlive, SERIAL_COUNTER},
    wayland::{
        compositor,
        seat::WaylandFocus,
        session_lock::{LockSurface, SessionLockHandler, SessionLockManagerState, SessionLocker},
    },
};

use crate::{
    backend::Backend,
    core::{drawing::session_lock::SessionLockRenderSource, focus::KeyboardFocusTarget, state::Xfwl4State, util::ClientExt},
    util::OutputExt,
};

#[gdbus_codegen_macros::generate(
    input_paths = ["resources/logind-dbus.xml"],
    kind = "clients",
    interface_prefix = "org.freedesktop.login1.",
)]
mod logind_api {}

use logind_api::{manager::ManagerProxy, session::SessionProxy};

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Default)]
enum LockState {
    #[default]
    Unlocked,
    Locking {
        locker: SessionLocker,
        client_id: ClientId,
        previous_focus: Option<KeyboardFocusTarget>,
        pending_outputs: Vec<WeakOutput>,
    },
    Locked {
        client_id: ClientId,
        previous_focus: Option<KeyboardFocusTarget>,
    },
    Orphaned {
        since: Instant,
        previous_focus: Option<KeyboardFocusTarget>,
    },
}

pub struct ExtSessionLockState {
    manager_state: SessionLockManagerState,
    state: LockState,
    lock_render_sources: HashMap<Output, SessionLockRenderSource>,
    logind_state: Option<LogindState>,
}

struct LogindState {
    session: SessionProxy,
    session_id: String,
}

impl ExtSessionLockState {
    pub fn new<BackendData: Backend + 'static>(
        dh: &DisplayHandle,
        handle: LoopHandle<'static, Xfwl4State<BackendData>>,
    ) -> anyhow::Result<Self> {
        Self::watch_logind_unlock(handle)?;

        Ok(Self {
            manager_state: SessionLockManagerState::new::<Xfwl4State<BackendData>, _>(dh, |client| !client.has_security_context()),
            state: LockState::default(),
            lock_render_sources: HashMap::new(),
            logind_state: None,
        })
    }

    pub fn is_lock_pending(&self) -> bool {
        matches!(self.state, LockState::Locking { .. })
    }

    pub fn is_locked(&self) -> bool {
        !matches!(self.state, LockState::Unlocked)
    }

    pub fn is_lock_client(&self, client_id: &ClientId) -> bool {
        matches!(
            &self.state,
            LockState::Locked { client_id: lock_client_id, .. } | LockState::Locking { client_id: lock_client_id, .. }
                if client_id == lock_client_id
        )
    }

    pub(super) fn lock_render_source_for_output(&self, output: &Output) -> Option<&SessionLockRenderSource> {
        if self.is_locked() {
            self.lock_render_sources.get(output)
        } else {
            None
        }
    }

    pub(super) fn lock_render_source_for_output_mut(&mut self, output: &Output) -> Option<&mut SessionLockRenderSource> {
        if self.is_locked() {
            if let LockState::Orphaned { .. } = &self.state
                && !self.lock_render_sources.contains_key(output)
            {
                self.lock_render_sources.insert(
                    output.clone(),
                    SessionLockRenderSource::new_orphaned(self.logind_state.as_ref().map(|state| state.session_id.clone())),
                );
            }

            self.lock_render_sources.get_mut(output)
        } else {
            None
        }
    }

    pub(super) fn invalidate_fallback_surfaces(&mut self) -> bool {
        if self.is_locked() {
            self.lock_render_sources
                .values_mut()
                .fold(false, |accum, source| source.invalidate_placeholder() | accum)
        } else {
            false
        }
    }

    pub(super) fn output_locked(&mut self, output: &Output) {
        if let LockState::Locking { pending_outputs, .. } = &mut self.state {
            pending_outputs.retain(|pending_output| pending_output != output && pending_output.is_alive());

            if pending_outputs.is_empty() {
                let fallback = LockState::Orphaned {
                    since: Instant::now(),
                    previous_focus: None,
                };
                if let LockState::Locking {
                    locker,
                    client_id,
                    previous_focus,
                    ..
                } = std::mem::replace(&mut self.state, fallback)
                {
                    self.state = LockState::Locked { client_id, previous_focus };
                    // This isn't 100% spec compliant: the spec wants me to not send `locked` to the
                    // client until blanked frames have hit each monitor, but we do it here when
                    // blanked frames have been merely submitted to the hardware.  Doing the latter is
                    // a bit more annoying, and I feel like it doesn't matter much.
                    locker.lock();
                } else {
                    tracing::warn!("BUG: Unable to get SessionLocker; screen is locked but can't notify locker client");
                }
            }
        }
    }

    pub(super) fn client_disconnected(&mut self, client_id: ClientId) -> bool {
        if let LockState::Locked {
            client_id: owner,
            previous_focus,
        }
        | LockState::Locking {
            client_id: owner,
            previous_focus,
            ..
        } = &mut self.state
            && client_id == *owner
        {
            tracing::warn!("Session lock client disconnected; keeping the session locked");
            self.state = LockState::Orphaned {
                since: Instant::now(),
                previous_focus: previous_focus.take(),
            };
            self.lock_render_sources.clear();
            true
        } else {
            false
        }
    }

    fn watch_logind_unlock<BackendData: Backend + 'static>(handle: LoopHandle<'static, Xfwl4State<BackendData>>) -> anyhow::Result<()> {
        let (executor, scheduler) = executor()?;

        let holder = Rc::new(Cell::new(None));
        let token = handle
            .insert_source(executor, {
                let holder = Rc::clone(&holder);
                move |result: anyhow::Result<(SessionProxy, String, channel::Channel<Instant>)>, _, state| {
                    if let Some(token) = holder.take() {
                        state.core.loop_handle.remove(token);

                        match result {
                            Ok((session, session_id, rx)) => {
                                if state
                                    .core
                                    .loop_handle
                                    .insert_source(rx, |event, _, state| {
                                        if let channel::Event::Msg(received_at) = event {
                                            state.recover_orphaned_lock(received_at);
                                        }
                                    })
                                    .is_ok()
                                {
                                    state.core.protocol_delegates.ext_session_lock_state.logind_state =
                                        Some(LogindState { session, session_id });
                                }
                            }
                            Err(err) => tracing::debug!(%err, "Logind lock recovery unavailable"),
                        }
                    }
                }
            })
            .map_err(|err| anyhow!("Unable to register logind executor: {err}"))?;
        holder.replace(Some(token));

        scheduler.schedule(Self::connect_logind())?;
        Ok(())
    }

    async fn connect_logind() -> anyhow::Result<(SessionProxy, String, channel::Channel<Instant>)> {
        const LOGIND_DBUS_NAME: &str = "org.freedesktop.login1";
        const LOGIND_MANAGER_PATH: &str = "/org/freedesktop/login1";

        let bus = gio::bus_get_future(BusType::System).await?;
        let manager = ManagerProxy::new_future(
            &bus,
            DBusProxyFlags::DO_NOT_AUTO_START | DBusProxyFlags::DO_NOT_LOAD_PROPERTIES | DBusProxyFlags::DO_NOT_CONNECT_SIGNALS,
            Some(LOGIND_DBUS_NAME),
            LOGIND_MANAGER_PATH,
            Some(Duration::from_millis(250)),
        )
        .await?;

        let path = manager.get_session_by_pid_future(std::process::id()).await?;
        let session = SessionProxy::new_future(
            &bus,
            DBusProxyFlags::DO_NOT_AUTO_START,
            Some(LOGIND_DBUS_NAME),
            path.as_str(),
            Some(Duration::from_millis(250)),
        )
        .await?;

        let session_id = session.id().ok_or_else(|| anyhow!("Unable to get session ID"))?;

        let (tx, rx) = channel::channel();
        session.connect_unlock(move |_| {
            let _ = tx.send(Instant::now());
        });
        Ok((session, session_id, rx))
    }
}

impl<BackendData: Backend + 'static> Xfwl4State<BackendData> {
    fn recover_orphaned_lock(&mut self, received_at: Instant) {
        let lock = &mut self.core.protocol_delegates.ext_session_lock_state;
        if let LockState::Orphaned { since, previous_focus } = &mut lock.state
            && received_at >= *since
        {
            let previous_focus = previous_focus.take();
            tracing::info!("Recovering orphaned session lock on request from logind");
            self.finish_session_unlock(previous_focus);
        }
    }

    fn finish_session_unlock(&mut self, previous_focus: Option<KeyboardFocusTarget>) {
        let lock = &mut self.core.protocol_delegates.ext_session_lock_state;
        lock.state = LockState::Unlocked;
        lock.lock_render_sources.clear();
        if let Some(logind) = &lock.logind_state {
            logind.session.set_locked_hint(false, Cancellable::NONE, |_| {});
        }

        if let Some(previous_focus) = previous_focus {
            self.focus_target(previous_focus, SERIAL_COUNTER.next_serial(), None);
        } else if self
            .core
            .current_keyboard_focus()
            .is_some_and(|focus| matches!(focus, KeyboardFocusTarget::LockSurface(_)))
        {
            self.update_focus_target(None, SERIAL_COUNTER.next_serial(), None);
        }

        self.core.set_pointer_focus_dirty();
        self.schedule_render();
    }
}

impl<BackendData: Backend + 'static> SessionLockHandler for Xfwl4State<BackendData> {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        &mut self.core.protocol_delegates.ext_session_lock_state.manager_state
    }

    fn lock(&mut self, confirmation: SessionLocker) {
        if !self.core.protocol_delegates.ext_session_lock_state.is_locked()
            && let Some(client_id) = confirmation.ext_session_lock().client().map(|client| client.id())
        {
            let previous_focus = self.core.current_keyboard_focus().filter(|focus| focus.alive());

            self.destroy_tabwin();

            if let Some(keyboard) = self.core.seat.get_keyboard() {
                keyboard.unset_grab(self);
            }
            if let Some(pointer) = self.core.seat.get_pointer() {
                pointer.unset_grab(self, SERIAL_COUNTER.next_serial(), self.core.now_input());
            }
            if let Some(touch) = self.core.seat.get_touch() {
                touch.unset_grab(self);
            }

            if let Some(popup_root) = self.core.grab_state.active_popup_grab_root()
                && let Some(surface) = popup_root.wl_surface()
            {
                for (popup, _) in PopupManager::popups_for_surface(&surface) {
                    let _ = PopupManager::dismiss_popup(&surface, &popup);
                }
            }
            self.core.grab_state.clear_active_popup_grab();

            self.release_all_keys();
            self.update_focus_target(None, SERIAL_COUNTER.next_serial(), None);
            self.restore_configured_keymap();

            self.core.set_pointer_focus_dirty();
            self.refresh_pointer_focus();

            let time = InputTime::now();
            let tools = self.core.seat.tablet_seat().get_tools();
            for tool in tools.values().filter(|tool| tool.current_tablet().is_some()) {
                tool.proximity_out(
                    self,
                    &ProximityOutEvent {
                        serial: SERIAL_COUNTER.next_serial(),
                        time,
                    },
                );
                tool.frame(self, time);
            }

            let pending_outputs = self
                .core
                .outputs_config
                .outputs()
                .into_iter()
                .map(|(_, output)| output.downgrade())
                .collect::<Vec<_>>();
            if !pending_outputs.is_empty() {
                self.core.protocol_delegates.ext_session_lock_state.state = LockState::Locking {
                    locker: confirmation,
                    client_id,
                    previous_focus,
                    pending_outputs,
                };
            } else {
                self.core.protocol_delegates.ext_session_lock_state.state = LockState::Locked { client_id, previous_focus };
                confirmation.lock();
            }

            if let Some(logind) = &self.core.protocol_delegates.ext_session_lock_state.logind_state {
                logind.session.set_locked_hint(true, Cancellable::NONE, |_| {});
            }

            self.schedule_render();
        }
    }

    fn new_surface(&mut self, surface: LockSurface, wl_output: WlOutput) {
        // We don't need to check on the locking client or ExtSessionLockV1 instance here, because
        // we always accept the first lock request we get, and (while locking or locked) drop the
        // rest immediately, which will cause smithay to stop sending us surfaces created by other
        // clients/instances.
        if matches!(
            self.core.protocol_delegates.ext_session_lock_state.state,
            LockState::Locking { .. } | LockState::Locked { .. }
        ) && let Some(output) = Output::from_resource(&wl_output)
        {
            let wl_surface = surface.wl_surface().clone();

            surface.with_pending_state(|state| {
                state.size = output.geometry().map(|geom| (geom.size.w as u32, geom.size.h as u32).into());
            });
            surface.send_configure();

            compositor::add_destruction_hook(surface.wl_surface(), |state: &mut Self, surf| {
                state
                    .core
                    .protocol_delegates
                    .ext_session_lock_state
                    .lock_render_sources
                    .retain(|_, source| !source.holds_wl_surface(surf));
            });
            self.core
                .protocol_delegates
                .ext_session_lock_state
                .lock_render_sources
                .insert(output.clone(), SessionLockRenderSource::new_lock_surface(surface));
            self.schedule_render_output(&output);

            if self
                .core
                .current_keyboard_focus()
                .filter(|focus| matches!(focus, KeyboardFocusTarget::LockSurface(_)))
                .is_none()
            {
                self.focus_target(KeyboardFocusTarget::LockSurface(wl_surface), SERIAL_COUNTER.next_serial(), None);
            }
        }
    }

    fn unlock(&mut self) {
        if let LockState::Locked { previous_focus, .. } = &self.core.protocol_delegates.ext_session_lock_state.state {
            self.finish_session_unlock(previous_focus.clone());
        }
    }

    fn lock_destroyed(&mut self, lock: &ExtSessionLockV1) {
        if let LockState::Locking {
            locker, previous_focus, ..
        } = &self.core.protocol_delegates.ext_session_lock_state.state
            && locker.ext_session_lock() == lock
        {
            self.finish_session_unlock(previous_focus.clone());
        }
    }
}
