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
    cell::{Cell, RefCell},
    collections::HashMap,
    fmt,
    rc::Rc,
};

use smithay::{
    backend::input::InputTime,
    input::{Seat, SeatHandler},
    reexports::wayland_server::{
        Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
        backend::{ClientId, GlobalId, protocol::WEnum},
        protocol::wl_seat::WlSeat,
    },
    utils::Serial,
    wayland::{Dispatch2, GlobalDispatch2},
};
use xkbcommon::xkb::Keysym;

use crate::protocols::{
    ClientFilter, GlobalData,
    xx_hotkey::proto::{
        xx_hotkey_manager_v1::{Modifiers, XxHotkeyManagerV1},
        xx_hotkey_v1::{DenyReason, XxHotkeyV1},
    },
};

const PROTO_VERSION: u32 = 1;

pub struct XxHotkeyState {
    _global: GlobalId,
    managers: HashMap<XxHotkeyManagerV1, XxHotkeyManager>,
    hotkeys: Rc<RefCell<HashMap<XxHotkeyV1, XxHotkey>>>,
}

pub trait XxHotkeyHandler
where
    Self: 'static,
{
    fn xx_hotkey_state(&mut self) -> &mut XxHotkeyState;

    /// The client would like to commit a new trigger for this hotkey.
    ///
    /// The compositor must drop all previous [`XxHotkeyCommitRequest`] instances for this hotkey
    /// before responding to this request using [`XxHotkeyCommitRequest::accept()`] or
    /// [`XxHotkeyCommitRequest::deny()`].
    ///
    /// If there is already a [`XxActiveHotkey`] instance active for this hotkey, the compositor
    /// should only drop it if it plans to accept the new commit request; otherwise, the old active
    /// hotkey remains active unless revoked by the compositor or destroyed by the client.
    fn hotkey_commit(&mut self, hotkey: XxHotkeyHandle, request: XxHotkeyCommitRequest);

    /// A hotkey instance has been destroyed.
    ///
    /// The compositor should drop any corresponding [`XxHotkeyCommitRequest`] instances and
    /// [`XxActiveHotkey`] instances without calling [`XxActiveHotkey::revoke()`], and should
    /// unbind any associated shortcuts.
    ///
    /// This may be called for handles not currently known to the compositor; in that case the
    /// compositor should just ignore them.
    fn hotkey_destroyed(&mut self, hotkey: XxHotkeyHandle);
}

pub struct XxHotkeyManagerData {
    filter: ClientFilter,
}

#[derive(Default, Debug, Clone, PartialEq)]
enum ClientAppId {
    #[default]
    Unset,
    Fixed(Option<String>),
}

struct XxHotkeyManager {
    app_id: Rc<RefCell<ClientAppId>>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub struct XxHotkeyHandle(XxHotkeyV1);

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum XxHotkeyTrigger {
    Key { modifiers: Modifiers, keysym: Keysym },
    Button { modifiers: Modifiers, button: u32 },
}

pub struct XxHotkeyCommitRequest {
    instance: XxHotkeyV1,
    app_id: Rc<RefCell<ClientAppId>>,
    state: HotkeyState,
    hotkeys: Rc<RefCell<HashMap<XxHotkeyV1, XxHotkey>>>,
    handled: Cell<bool>,
}

#[derive(Clone)]
pub struct XxActiveHotkey {
    instance: XxHotkeyV1,
    app_id: Rc<RefCell<ClientAppId>>,
    state: Rc<HotkeyState>,
    hotkeys: Rc<RefCell<HashMap<XxHotkeyV1, XxHotkey>>>,
}

struct XxHotkey {
    app_id: Rc<RefCell<ClientAppId>>,
    pending: PendingHotkeyState,
    committed: Option<HotkeyState>,
}

#[derive(Default, Clone)]
struct PendingHotkeyState {
    description: Option<String>,
    seat: Option<WlSeat>,
    trigger: Option<XxHotkeyTrigger>,
}

#[derive(Debug, Clone, PartialEq)]
struct HotkeyState {
    description: Option<String>,
    seat: Option<WlSeat>,
    trigger: XxHotkeyTrigger,
}

impl XxHotkeyState {
    pub fn new<H, F>(dh: &DisplayHandle, filter: F) -> Self
    where
        H: GlobalDispatch<XxHotkeyManagerV1, XxHotkeyManagerData> + 'static,
        F: for<'a> Fn(&'a Client) -> bool + Send + Sync + 'static,
    {
        let _global = dh.create_global::<H, XxHotkeyManagerV1, _>(PROTO_VERSION, XxHotkeyManagerData { filter: Box::new(filter) });
        Self {
            _global,
            managers: Default::default(),
            hotkeys: Default::default(),
        }
    }

    /// Call when a seat is destroyed.
    ///
    /// Returns a list of [`XxHotkeyHandle`] that have been revoked.  Corresponding
    /// [`XxActiveHotkey`] instances should be dropped, and the compositor should stop intercepting
    /// their hotkeys.
    ///
    /// Note that this will only revoke active hotkeys, not pending [`XxHotkeyCommitRequest`]
    /// instances.  The compositor is responsible for checking that the request has a valid seat
    /// before accepting it.
    pub fn seat_destroyed<D: SeatHandler>(&mut self, seat: &Seat<D>) -> Vec<XxHotkeyHandle> {
        let mut destroyed_handles = Vec::new();

        self.hotkeys.borrow_mut().retain(|instance, hotkey| {
            if hotkey.committed.as_ref().is_some_and(|committed_state| {
                committed_state
                    .seat
                    .as_ref()
                    .is_some_and(|wl_seat| !wl_seat.is_alive() || seat.owns(wl_seat))
            }) {
                instance.revoked("associated seat destroyed".to_owned());
                destroyed_handles.push(XxHotkeyHandle(instance.clone()));
                false
            } else {
                true
            }
        });

        destroyed_handles
    }
}

impl ClientAppId {
    fn app_id(&self) -> Option<String> {
        match self {
            Self::Fixed(Some(app_id)) => Some(app_id.clone()),
            Self::Fixed(None) | Self::Unset => None,
        }
    }
}

impl PendingHotkeyState {
    fn as_hotkey_state(&self) -> Option<HotkeyState> {
        self.trigger.map(|trigger| HotkeyState {
            description: self.description.clone(),
            seat: self.seat.clone(),
            trigger,
        })
    }
}

impl PartialEq<XxHotkeyCommitRequest> for XxHotkeyHandle {
    fn eq(&self, other: &XxHotkeyCommitRequest) -> bool {
        self.0 == other.instance
    }
}

impl PartialEq<XxActiveHotkey> for XxHotkeyHandle {
    fn eq(&self, other: &XxActiveHotkey) -> bool {
        self.0 == other.instance
    }
}

impl XxHotkeyCommitRequest {
    /// Returns the app ID associated with this request
    ///
    /// Note that the app ID might be spoofed if the request comes from an unsandboxed application.
    pub fn app_id(&self) -> Option<String> {
        self.app_id.borrow().app_id()
    }

    /// Returns the human-readable description of what this hotkey does
    pub fn description(&self) -> Option<&str> {
        self.state.description.as_deref()
    }

    /// Returns the seat (if any) that the hotkey should be restricted to
    ///
    /// The compositor should ensure that the seat is still valid when it is ready to accept the
    /// commit request.
    pub fn seat(&self) -> Option<&WlSeat> {
        self.state.seat.as_ref()
    }

    pub fn trigger(&self) -> XxHotkeyTrigger {
        self.state.trigger
    }

    /// Accepts a keybinding
    ///
    /// If the keybindings successfully binds, returns a [`XxActiveHotkey`] which can be used to
    /// track the hotkey, as well as revoke it later if necessary.
    ///
    /// If `None` is returned, assume the hotkey failed to bind, and do not intercept keypresses
    /// corresponding to this hotkey.
    pub fn accept(self) -> Option<XxActiveHotkey> {
        if !self.handled.replace(true) {
            if let Some(hotkey) = self.hotkeys.borrow_mut().get_mut(&self.instance) {
                hotkey.committed = Some(self.state.clone());
                self.instance.bound();

                Some(XxActiveHotkey {
                    instance: self.instance.clone(),
                    app_id: Rc::clone(&self.app_id),
                    state: Rc::new(self.state.clone()),
                    hotkeys: Rc::clone(&self.hotkeys),
                })
            } else {
                self.instance.denied(DenyReason::NotPermitted, "hotkey is inert".to_owned());
                None
            }
        } else {
            None
        }
    }

    /// Denies a keybinding
    ///
    /// If there was a previous active [`XxActiveHotkey`], that previous binding should remain
    /// active.
    pub fn deny(self, reason: DenyReason, message: &str) {
        if !self.handled.replace(true) {
            self.instance.denied(reason, message.to_owned());
        }
    }
}

impl PartialEq<XxHotkeyHandle> for XxHotkeyCommitRequest {
    fn eq(&self, other: &XxHotkeyHandle) -> bool {
        self.instance == other.0
    }
}

impl Drop for XxHotkeyCommitRequest {
    fn drop(&mut self) {
        if !self.handled.replace(true) {
            self.instance
                .denied(DenyReason::NotPermitted, "this hotkey commit is stale".to_owned());
        }
    }
}

impl XxActiveHotkey {
    /// Returns the app ID associated with this request
    ///
    /// Note that the app ID might be spoofed if the request comes from an unsandboxed application.
    pub fn app_id(&self) -> Option<String> {
        self.app_id.borrow().app_id()
    }

    /// Returns the human-readable description of what this hotkey does
    pub fn description(&self) -> Option<&str> {
        self.state.description.as_deref()
    }
    /// Returns the seat (if any) that the hotkey should be restricted to
    ///
    /// If the seat becomes invalid while the hotkey is active,
    /// [`XxHotkeyHandler::hotkey_destroyed()`] will be called for this hotkey.
    pub fn seat(&self) -> Option<&WlSeat> {
        self.state.seat.as_ref()
    }

    pub fn trigger(&self) -> XxHotkeyTrigger {
        self.state.trigger
    }

    /// Revokes an active hotkey binding
    pub fn revoke(self, message: &str) {
        self.hotkeys.borrow_mut().remove(&self.instance);
        self.instance.revoked(message.to_owned());
    }

    /// Should be called when the user activates the hotkey trigger
    pub fn triggered(&self, serial: Serial, time: InputTime) {
        self.instance.triggered(u32::from(serial), time.millis());
    }

    /// Should be called when the user releases the hotkey trigger
    pub fn released(&self, serial: Serial, time: InputTime) {
        self.instance.released(u32::from(serial), time.millis());
    }
}

impl fmt::Debug for XxActiveHotkey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("XxActiveHotkey")
            .field("app_id", &self.app_id.borrow())
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

impl PartialEq for XxActiveHotkey {
    fn eq(&self, other: &Self) -> bool {
        self.instance == other.instance
    }
}

impl PartialEq<XxHotkeyHandle> for XxActiveHotkey {
    fn eq(&self, other: &XxHotkeyHandle) -> bool {
        self.instance == other.0
    }
}

impl<H> GlobalDispatch2<XxHotkeyManagerV1, H> for XxHotkeyManagerData
where
    H: XxHotkeyHandler + Dispatch<XxHotkeyManagerV1, GlobalData>,
{
    fn bind(
        &self,
        state: &mut H,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<XxHotkeyManagerV1>,
        data_init: &mut DataInit<'_, H>,
    ) {
        let instance = data_init.init(resource, GlobalData);
        state.xx_hotkey_state().managers.insert(
            instance,
            XxHotkeyManager {
                app_id: Default::default(),
            },
        );
    }

    fn can_view(&self, client: &Client) -> bool {
        (self.filter)(client)
    }
}

impl<H> Dispatch2<XxHotkeyManagerV1, H> for GlobalData
where
    H: XxHotkeyHandler + Dispatch<XxHotkeyV1, GlobalData>,
{
    fn request(
        &self,
        state: &mut H,
        _client: &Client,
        resource: &XxHotkeyManagerV1,
        request: <XxHotkeyManagerV1 as smithay::reexports::wayland_server::Resource>::Request,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, H>,
    ) {
        use proto::xx_hotkey_manager_v1::{Error, Request};

        match request {
            Request::SetAppId { app_id } => {
                if app_id.is_empty() {
                    resource.post_error(Error::InvalidAppId, "app_id cannot be empty");
                } else if let Some(manager) = state.xx_hotkey_state().managers.get_mut(resource) {
                    if matches!(*manager.app_id.borrow(), ClientAppId::Fixed(Some(_))) {
                        resource.post_error(Error::InvalidAppId, "app_id has already been set");
                    } else if matches!(*manager.app_id.borrow(), ClientAppId::Fixed(None)) {
                        resource.post_error(Error::InvalidAppId, "app_id cannot be set after hotkeys have been committed");
                    } else {
                        manager.app_id.replace(ClientAppId::Fixed(Some(app_id)));
                    }
                }
            }

            Request::CreateHotkey { id } => {
                let instance = data_init.init(id, GlobalData);

                if let Some(manager) = state.xx_hotkey_state().managers.get(resource) {
                    let hotkey = XxHotkey {
                        app_id: Rc::clone(&manager.app_id),
                        pending: Default::default(),
                        committed: Default::default(),
                    };
                    state.xx_hotkey_state().hotkeys.borrow_mut().insert(instance, hotkey);
                }
            }

            Request::Destroy => (),
        }
    }

    fn destroyed(&self, state: &mut H, _client: ClientId, resource: &XxHotkeyManagerV1) {
        let _ = state.xx_hotkey_state().managers.remove(resource);
        // The spec says that the client can destroy the manager without destroying the hotkey
        // instances, and the hotkeys should survive that.
    }
}

impl<H> Dispatch2<XxHotkeyV1, H> for GlobalData
where
    H: XxHotkeyHandler,
{
    fn request(
        &self,
        state: &mut H,
        _client: &Client,
        resource: &XxHotkeyV1,
        request: <XxHotkeyV1 as Resource>::Request,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, H>,
    ) {
        use proto::xx_hotkey_v1::{Error, Request};

        match request {
            Request::SetDescription { description } => {
                if let Some(hotkey) = state.xx_hotkey_state().hotkeys.borrow_mut().get_mut(resource) {
                    hotkey.pending.description = Some(description);
                }
            }

            Request::SetSeat { seat } => {
                if let Some(hotkey) = state.xx_hotkey_state().hotkeys.borrow_mut().get_mut(resource) {
                    hotkey.pending.seat = seat;
                }
            }

            Request::SetKeyTrigger { keysym, modifiers } => match modifiers {
                WEnum::Value(modifiers) => {
                    let keysym = Keysym::new(keysym);
                    if keysym == Keysym::NoSymbol {
                        resource.post_error(Error::InvalidTrigger, "invalid hotkey trigger: NoSymbol");
                    } else if let Some(hotkey) = state.xx_hotkey_state().hotkeys.borrow_mut().get_mut(resource) {
                        hotkey.pending.trigger = Some(XxHotkeyTrigger::Key { modifiers, keysym });
                    }
                }
                WEnum::Unknown(n) => {
                    resource.post_error(Error::InvalidTrigger, format!("unknown or invalid modifiers: {n}"));
                }
            },

            Request::SetButtonTrigger { button, modifiers } => match modifiers {
                WEnum::Value(modifiers) => {
                    if let Some(hotkey) = state.xx_hotkey_state().hotkeys.borrow_mut().get_mut(resource) {
                        hotkey.pending.trigger = Some(XxHotkeyTrigger::Button { modifiers, button });
                    }
                }
                WEnum::Unknown(n) => {
                    resource.post_error(Error::InvalidTrigger, format!("unknown or invalid modifiers: {n}"));
                }
            },

            Request::Commit => {
                let hk_state = state.xx_hotkey_state();

                let request = if let Some(hotkey) = hk_state.hotkeys.borrow().get(resource) {
                    if *hotkey.app_id.borrow() == ClientAppId::Unset {
                        hotkey.app_id.replace(ClientAppId::Fixed(None));
                    }

                    if let Some(state) = hotkey.pending.as_hotkey_state() {
                        Some(XxHotkeyCommitRequest {
                            instance: resource.clone(),
                            app_id: Rc::clone(&hotkey.app_id),
                            state,
                            hotkeys: Rc::clone(&hk_state.hotkeys),
                            handled: Cell::new(false),
                        })
                    } else {
                        resource.post_error(Error::NoTrigger, "no trigger specified for hotkey");
                        None
                    }
                } else {
                    resource.denied(DenyReason::NotPermitted, "hotkey is inert".to_owned());
                    None
                };

                if let Some(request) = request {
                    state.hotkey_commit(XxHotkeyHandle(resource.clone()), request);
                }
            }

            Request::Destroy => (),
        }
    }

    fn destroyed(&self, state: &mut H, _client: ClientId, resource: &XxHotkeyV1) {
        let _ = state.xx_hotkey_state().hotkeys.borrow_mut().remove(resource);
        state.hotkey_destroyed(XxHotkeyHandle(resource.clone()));
    }
}

pub mod proto {
    use smithay::reexports::wayland_server::{self, protocol::wl_seat};

    pub mod __interfaces {
        use smithay::reexports::wayland_server::{
            backend as wayland_backend,
            protocol::__interfaces::{WL_SEAT_INTERFACE, wl_seat_interface},
        };

        wayland_scanner::generate_interfaces!("./resources/xx-hotkey-v1.xml");
    }
    use self::__interfaces::*;

    wayland_scanner::generate_server_code!("./resources/xx-hotkey-v1.xml");
}
