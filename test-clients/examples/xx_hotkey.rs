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

//! Test client for the xx-hotkey-v1 protocol.
//!
//! Binds one or more global hotkeys and logs bound/denied/revoked/triggered/
//! released events:
//!
//! ```text
//! # Basic triggers and modifiers
//! cargo run -p test-clients --example xx_hotkey -- \
//!     --trigger ctrl+z --trigger ctrl+F1 --trigger alt+shift+F2
//!
//! # US + German: with ctrl held, current layout's keysym should win
//! cargo run -p test-clients --example xx_hotkey -- \
//!     --trigger ctrl+y --trigger ctrl+z
//!
//! # US + Russian: ctrl+Cyrillic_em should fire from US layout too
//! cargo run -p test-clients --example xx_hotkey -- \
//!     --trigger ctrl+m --trigger ctrl+Cyrillic_em
//! # With only Cyrillic_em bound, pressing M in US layout uses the RU fallback
//! cargo run -p test-clients --example xx_hotkey -- \
//!     --trigger ctrl+Cyrillic_em
//!
//! # Modifier-key taps and held re-arm behavior
//! cargo run -p test-clients --example xx_hotkey -- \
//!     --trigger Super_L --trigger ctrl+Super_L --trigger alt+shift+F1
//!
//! # Rejections and duplicates
//! cargo run -p test-clients --example xx_hotkey -- \
//!     --trigger a --trigger ctrl+KP_1 --trigger ctrl+dead_acute \
//!     --trigger ctrl+z --trigger ctrl+z
//!
//! # Reconfigure on first trigger / destroy while held
//! cargo run -p test-clients --example xx_hotkey -- \
//!     --trigger ctrl+z --recommit 0=ctrl+F1
//! cargo run -p test-clients --example xx_hotkey -- \
//!     --trigger ctrl+z --destroy-on-trigger 0
//!
//! # xdg-activation token testing
//! cargo run -p test-clients --example xx_hotkey -- \
//!     --trigger ctrl+z --activation fresh
//! cargo run -p test-clients --example xx_hotkey -- \
//!     --trigger ctrl+z --activation stale
//! ```
//!
//! To exercise conflict revocation, bind `--trigger ctrl+z`, then while the
//! client is running bind ctrl+z to an xfwm4 or commands shortcut through
//! xfconf; the client should print `revoked`.  Binding the same trigger from a
//! second client should print `denied` with `already_bound`.
//!
//! With `--activation`, the first trigger creates a small test window and
//! `[window] activated` state changes are logged; focus another window first so
//! activation is visible.
//! `fresh` uses each trigger's token immediately.  `stale` requests each token
//! from its trigger's serial, waits for the token to expire, then attempts
//! activation to exercise rejection.

use std::{collections::HashSet, str::FromStr, time::Duration};

use clap::{Parser, ValueEnum};
use smithay_client_toolkit::{
    error::GlobalError,
    globals::ProvidesBoundGlobal,
    reexports::{
        client::{
            Connection, Dispatch, Proxy, QueueHandle, WEnum,
            globals::{GlobalListContents, registry_queue_init},
            protocol::{wl_buffer, wl_compositor, wl_registry, wl_seat, wl_shm, wl_surface},
        },
        protocols::xdg::{
            activation::v1::client::{xdg_activation_token_v1, xdg_activation_v1},
            shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
        },
    },
    shm::raw::RawPool,
};
use xkbcommon::xkb::{KEYSYM_NO_FLAGS, Keysym, keysym_from_name};

mod proto {
    use smithay_client_toolkit::reexports::client::{self as wayland_client, protocol::wl_seat};

    pub mod __interfaces {
        use smithay_client_toolkit::reexports::client::{
            backend as wayland_backend,
            protocol::__interfaces::{WL_SEAT_INTERFACE, wl_seat_interface},
        };

        wayland_scanner::generate_interfaces!("../resources/xx-hotkey-v1.xml");
    }
    use self::__interfaces::*;

    wayland_scanner::generate_client_code!("../resources/xx-hotkey-v1.xml");
}

use proto::{
    xx_hotkey_manager_v1::{Modifiers, XxHotkeyManagerV1},
    xx_hotkey_v1::XxHotkeyV1,
};

#[derive(Clone, Parser)]
#[command(name = "xx-hotkey", about = "Test client for the xx-hotkey-v1 protocol")]
struct Cli {
    /// Trigger in [+modifier...]keysym form; may be repeated
    #[arg(long = "trigger", value_name = "TRIGGER", required = true)]
    triggers: Vec<TriggerSpec>,

    /// Advisory app_id to send via set_app_id
    #[arg(long)]
    app_id: Option<String>,

    /// On first triggered event for hotkey INDEX, recommit it with TRIGGER (INDEX=TRIGGER)
    #[arg(long = "recommit", value_name = "INDEX=TRIGGER")]
    recommits: Vec<RecommitSpec>,

    /// Destroy hotkey INDEX when it is first triggered
    #[arg(long = "destroy-on-trigger", value_name = "INDEX")]
    destroy_on_trigger: Vec<usize>,

    /// Test xdg-activation tokens using a fresh or stale trigger serial
    #[arg(long, value_enum, value_name = "MODE")]
    activation: Option<ActivationMode>,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum ActivationMode {
    Fresh,
    Stale,
}

const WINDOW_WIDTH: u32 = 200;
const WINDOW_HEIGHT: u32 = 120;
const STALE_TOKEN_DELAY: Duration = Duration::from_secs(6);

struct BoundShm(wl_shm::WlShm);

impl ProvidesBoundGlobal<wl_shm::WlShm, 1> for BoundShm {
    fn bound_global(&self) -> Result<wl_shm::WlShm, GlobalError> {
        Ok(self.0.clone())
    }
}

struct ActivationGlobals {
    compositor: wl_compositor::WlCompositor,
    xdg_wm_base: xdg_wm_base::XdgWmBase,
    shm: wl_shm::WlShm,
}

struct ActivationWindow {
    surface: wl_surface::WlSurface,
    xdg_surface: xdg_surface::XdgSurface,
    _toplevel: xdg_toplevel::XdgToplevel,
    _pool: RawPool,
    buffer: wl_buffer::WlBuffer,
    configured: bool,
    activated: bool,
}

#[derive(Clone, Copy)]
struct TokenRequest {
    index: usize,
    trigger_serial: u32,
}

#[derive(Clone)]
struct TriggerSpec {
    text: String,
    keysym: Keysym,
    modifiers: Modifiers,
}

impl FromStr for TriggerSpec {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut parts = s.split('+').collect::<Vec<_>>();
        let keysym_name = parts.pop().ok_or_else(|| "empty trigger".to_owned())?;
        if keysym_name.is_empty() {
            return Err("missing keysym".to_owned());
        }

        let modifiers = parts
            .iter()
            .try_fold(Modifiers::empty(), |mods, part| match part.to_ascii_lowercase().as_str() {
                "shift" => Ok(mods | Modifiers::Shift),
                "ctrl" | "control" | "ctl" => Ok(mods | Modifiers::Ctrl),
                "alt" | "mod1" => Ok(mods | Modifiers::Alt),
                "super" | "logo" | "mod4" => Ok(mods | Modifiers::Super),
                other => Err(format!("unknown modifier '{other}'")),
            })?;

        let keysym = keysym_from_name(keysym_name, KEYSYM_NO_FLAGS);
        if keysym == Keysym::NoSymbol {
            Err(format!("unknown keysym '{keysym_name}'"))
        } else {
            Ok(Self {
                text: s.to_owned(),
                keysym,
                modifiers,
            })
        }
    }
}

#[derive(Clone)]
struct RecommitSpec {
    index: usize,
    trigger: TriggerSpec,
}

impl FromStr for RecommitSpec {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (index, trigger) = s.split_once('=').ok_or_else(|| "expected INDEX=TRIGGER".to_owned())?;
        Ok(Self {
            index: index.parse().map_err(|err| format!("invalid hotkey index '{index}': {err}"))?,
            trigger: trigger.parse()?,
        })
    }
}

struct State {
    labels: Vec<String>,
    recommits: Vec<Option<TriggerSpec>>,
    destroy_on_trigger: HashSet<usize>,
    activation_mode: Option<ActivationMode>,
    activation_globals: Option<ActivationGlobals>,
    activation: Option<xdg_activation_v1::XdgActivationV1>,
    activation_window: Option<ActivationWindow>,
    seat: Option<wl_seat::WlSeat>,
}

impl State {
    fn label(&self, index: usize) -> &str {
        self.labels.get(index).map(String::as_str).unwrap_or("<unknown>")
    }

    fn ensure_activation_window(&mut self, qh: &QueueHandle<Self>) {
        if self.activation_window.is_none()
            && let Some(globals) = &self.activation_globals
        {
            self.activation_window = Some(create_activation_window(
                &globals.compositor,
                &globals.xdg_wm_base,
                &globals.shm,
                qh,
            ));
            println!("[window] created");
        }
    }

    fn request_activation_token(&self, qh: &QueueHandle<Self>, index: usize, trigger_serial: u32) {
        if let (Some(activation), Some(seat)) = (&self.activation, &self.seat) {
            let token = activation.get_activation_token(qh, TokenRequest { index, trigger_serial });
            token.set_serial(trigger_serial, seat);
            token.commit();
            println!("[{}] requested activation token for serial {trigger_serial}", self.label(index));
        } else {
            eprintln!("cannot request activation token: missing xdg_activation or seat");
        }
    }

    fn activate_with_token(&self, token: &str, token_serial: u32) {
        if let (Some(activation), Some(window)) = (&self.activation, &self.activation_window) {
            activation.activate(token.to_owned(), &window.surface);
            match self.activation_mode {
                Some(ActivationMode::Stale) => println!("[window] requested activation with stale token from serial {token_serial}"),
                _ => println!("[window] requested activation with token from serial {token_serial}"),
            }
        } else {
            eprintln!("cannot activate: missing xdg_activation or window");
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _state: &mut Self,
        _proxy: &wl_registry::WlRegistry,
        _event: wl_registry::Event,
        _data: &GlobalListContents,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XxHotkeyManagerV1, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &XxHotkeyManagerV1,
        _event: proto::xx_hotkey_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XxHotkeyV1, usize> for State {
    fn event(
        state: &mut Self,
        proxy: &XxHotkeyV1,
        event: proto::xx_hotkey_v1::Event,
        index: &usize,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        use proto::xx_hotkey_v1::Event;

        let index = *index;
        let label = state.label(index).to_owned();
        match event {
            Event::Bound => println!("[{label}] bound"),
            Event::Denied { reason, message } => {
                let reason = match reason {
                    WEnum::Value(reason) => format!("{reason:?}"),
                    WEnum::Unknown(raw) => format!("unknown({raw:#x})"),
                };
                println!("[{label}] denied: reason={reason} message={message:?}");
            }
            Event::Revoked { message } => {
                println!("[{label}] revoked: message={message:?}");
                proxy.destroy();
            }
            Event::Triggered { serial, time } => {
                println!("[{label}] triggered: serial={serial} time={time}");
                if state.activation_mode.is_some() {
                    state.ensure_activation_window(qh);
                    state.request_activation_token(qh, index, serial);
                }
                if state.destroy_on_trigger.remove(&index) {
                    proxy.destroy();
                    println!("[{label}] destroyed after trigger");
                } else if let Some(trigger) = state.recommits.get_mut(index).and_then(Option::take) {
                    println!("[{label}] recommitting as {}", trigger.text);
                    proxy.set_description(format!("xx_hotkey test: {}", trigger.text));
                    proxy.set_key_trigger(trigger.keysym.raw(), trigger.modifiers);
                    proxy.commit();
                }
            }
            Event::Released { serial, time } => println!("[{label}] released: serial={serial} time={time}"),
        }
    }
}

impl Dispatch<xdg_activation_token_v1::XdgActivationTokenV1, TokenRequest> for State {
    fn event(
        state: &mut Self,
        proxy: &xdg_activation_token_v1::XdgActivationTokenV1,
        event: <xdg_activation_token_v1::XdgActivationTokenV1 as Proxy>::Event,
        data: &TokenRequest,
        conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let xdg_activation_token_v1::Event::Done { token } = event {
            proxy.destroy();
            println!(
                "[{}] received activation token for serial {}",
                state.label(data.index),
                data.trigger_serial
            );
            if matches!(state.activation_mode, Some(ActivationMode::Stale)) {
                println!("[window] waiting {}s for token to become stale", STALE_TOKEN_DELAY.as_secs());
                std::thread::sleep(STALE_TOKEN_DELAY);
            }
            state.activate_with_token(&token, data.trigger_serial);
            let _ = conn.flush();
        }
    }
}

impl Dispatch<xdg_activation_v1::XdgActivationV1, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &xdg_activation_v1::XdgActivationV1,
        _event: <xdg_activation_v1::XdgActivationV1 as Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_compositor::WlCompositor, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &wl_compositor::WlCompositor,
        _event: <wl_compositor::WlCompositor as Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_surface::WlSurface, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &wl_surface::WlSurface,
        _event: <wl_surface::WlSurface as Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &wl_seat::WlSeat,
        _event: <wl_seat::WlSeat as Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_shm::WlShm, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &wl_shm::WlShm,
        _event: <wl_shm::WlShm as Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_buffer::WlBuffer, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &wl_buffer::WlBuffer,
        _event: <wl_buffer::WlBuffer as Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for State {
    fn event(
        _state: &mut Self,
        proxy: &xdg_wm_base::XdgWmBase,
        event: <xdg_wm_base::XdgWmBase as Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            proxy.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for State {
    fn event(
        state: &mut Self,
        proxy: &xdg_surface::XdgSurface,
        event: <xdg_surface::XdgSurface as Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event
            && let Some(window) = &mut state.activation_window
            && &window.xdg_surface == proxy
        {
            proxy.ack_configure(serial);
            if !window.configured {
                window.surface.attach(Some(&window.buffer), 0, 0);
                window.surface.damage_buffer(0, 0, WINDOW_WIDTH as i32, WINDOW_HEIGHT as i32);
                window.surface.commit();
                window.configured = true;
                println!("[window] configured");
            }
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for State {
    fn event(
        state: &mut Self,
        _proxy: &xdg_toplevel::XdgToplevel,
        event: <xdg_toplevel::XdgToplevel as Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            xdg_toplevel::Event::Configure { states, .. } => {
                if let Some(window) = &mut state.activation_window {
                    let activated = states
                        .chunks_exact(4)
                        .any(|chunk| u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) == 4);
                    if window.activated != activated {
                        window.activated = activated;
                        println!("[window] activated: {activated}");
                    }
                }
            }
            xdg_toplevel::Event::Close => std::process::exit(0),
            _ => (),
        }
    }
}

fn create_activation_window(
    compositor: &wl_compositor::WlCompositor,
    xdg_wm_base: &xdg_wm_base::XdgWmBase,
    shm: &wl_shm::WlShm,
    qh: &QueueHandle<State>,
) -> ActivationWindow {
    let surface = compositor.create_surface(qh, ());
    let xdg_surface = xdg_wm_base.get_xdg_surface(&surface, qh, ());
    let toplevel = xdg_surface.get_toplevel(qh, ());
    toplevel.set_title("xx-hotkey activation test".to_owned());
    toplevel.set_app_id("org.xfce.xfwl4.xx-hotkey-test".to_owned());
    toplevel.set_minimized();
    surface.commit();

    let size = (WINDOW_WIDTH * WINDOW_HEIGHT * 4) as usize;
    let mut pool = RawPool::new(size, &BoundShm(shm.clone())).expect("failed to create shm pool");
    for pixel in pool.mmap().as_chunks_mut::<4>().0 {
        pixel.copy_from_slice(&[0x20, 0x60, 0xc0, 0xff]);
    }
    let buffer = pool.create_buffer(
        0,
        WINDOW_WIDTH as i32,
        WINDOW_HEIGHT as i32,
        (WINDOW_WIDTH * 4) as i32,
        wl_shm::Format::Argb8888,
        (),
        qh,
    );

    ActivationWindow {
        surface,
        xdg_surface,
        _toplevel: toplevel,
        _pool: pool,
        buffer,
        configured: false,
        activated: false,
    }
}

fn main() {
    let cli = Cli::parse();
    let activation_mode = cli.activation;

    let conn = Connection::connect_to_env().expect("Failed to connect to Wayland");
    let (globals, mut queue) = registry_queue_init::<State>(&conn).expect("Failed to initialize registry");
    let qh = queue.handle();

    let manager: XxHotkeyManagerV1 = globals
        .bind(&qh, 1..=1, ())
        .expect("Compositor does not advertise xx_hotkey_manager_v1");

    if let Some(app_id) = cli.app_id {
        manager.set_app_id(app_id);
    }

    let (mut activation_globals, mut activation, mut seat) = (None, None, None);
    if activation_mode.is_some() {
        let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 1..=4, ()).expect("Compositor does not advertise wl_compositor");
        let xdg_wm_base: xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=1, ()).expect("Compositor does not advertise xdg_wm_base");
        let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).expect("Compositor does not advertise wl_shm");
        let seat_proxy: wl_seat::WlSeat = globals.bind(&qh, 1..=1, ()).expect("Compositor does not advertise wl_seat");
        let activation_proxy: xdg_activation_v1::XdgActivationV1 = globals
            .bind(&qh, 1..=1, ())
            .expect("Compositor does not advertise xdg_activation_v1");
        activation_globals = Some(ActivationGlobals {
            compositor,
            xdg_wm_base,
            shm,
        });
        seat = Some(seat_proxy);
        activation = Some(activation_proxy);
    }

    let mut labels = Vec::new();
    for (index, trigger) in cli.triggers.iter().enumerate() {
        let label = format!("{index} {}", trigger.text);
        println!(
            "[{label}] creating hotkey (keysym={}, modifiers={:?})",
            trigger.keysym.raw(),
            trigger.modifiers
        );
        labels.push(label);

        let hotkey = manager.create_hotkey(&qh, index);
        hotkey.set_description(format!("xx_hotkey test: {}", trigger.text));
        hotkey.set_key_trigger(trigger.keysym.raw(), trigger.modifiers);
        hotkey.commit();
    }

    let mut recommits = vec![None; cli.triggers.len()];
    for spec in cli.recommits {
        if spec.index < recommits.len() {
            recommits[spec.index] = Some(spec.trigger);
        } else {
            eprintln!("Ignoring recommit for out-of-range hotkey index {}", spec.index);
        }
    }

    let mut state = State {
        labels,
        recommits,
        destroy_on_trigger: cli.destroy_on_trigger.into_iter().collect(),
        activation_mode,
        activation_globals,
        activation,
        activation_window: None,
        seat,
    };

    queue.roundtrip(&mut state).expect("Roundtrip failed");

    if let Some(mode) = activation_mode {
        println!(
            "The activation test window will be created on the first trigger; focus another window first so activation changes are visible."
        );
        match mode {
            ActivationMode::Fresh => println!("Fresh mode: each trigger's token is used immediately."),
            ActivationMode::Stale => println!(
                "Stale mode: each trigger requests a token from its serial, waits {}s for expiry, then requests activation.",
                STALE_TOKEN_DELAY.as_secs()
            ),
        }
    }
    println!("Listening for global hotkey events; switch layouts and press triggers, or Ctrl-C to exit.");

    loop {
        queue.blocking_dispatch(&mut state).expect("Dispatch failed");
    }
}
