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
// along with this program. If not, see <https://www.gnu.org/licenses/>.

//! Interactive client for checking keyboard-focus and activation policy.
//!
//! The client reports keyboard enter/leave events, xdg-toplevel activated and
//! fullscreen state changes, and creates optional layer surfaces and popups for
//! exercising the scene ordering in xfwl4.

use std::time::Duration;

use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_dispatch2, delegate_registry,
    output::{OutputHandler, OutputState},
    reexports::{
        client::{
            Connection, QueueHandle,
            protocol::{wl_keyboard, wl_output, wl_pointer::WlPointer, wl_seat, wl_surface::WlSurface},
        },
        csd_frame::WindowState,
        protocols::xdg::shell::client::xdg_positioner,
    },
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        Capability, SeatHandler, SeatState,
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers},
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
    },
    shell::{
        WaylandSurface,
        wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure},
        xdg::{
            XdgPositioner, XdgShell, XdgSurface,
            popup::{Popup, PopupConfigure, PopupHandler},
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
        },
    },
    shm::{
        Shm, ShmHandler,
        slot::{Buffer, SlotPool},
    },
};
use test_clients::wayland::{apply_layer_surface_configure, apply_window_configure, init_event_loop, paint_solid};

const WINDOW_WIDTH: u32 = 420;
const WINDOW_HEIGHT: u32 = 260;
const PANEL_WIDTH: u32 = 320;
const PANEL_HEIGHT: u32 = 140;
const POPUP_WIDTH: u32 = 260;
const POPUP_HEIGHT: u32 = 160;
const POOL_SIZE: usize = 64 * 1024 * 1024;

struct WindowInfo {
    window: Window,
    label: &'static str,
    color: [u8; 4],
    buffer: Option<Buffer>,
    width: u32,
    height: u32,
    first_configure: bool,
    activated: bool,
    fullscreen: bool,
}

struct LayerInfo {
    layer_surface: LayerSurface,
    label: &'static str,
    color: [u8; 4],
    buffer: Option<Buffer>,
    width: u32,
    height: u32,
    first_configure: bool,
}

struct PopupInfo {
    popup: Popup,
    label: &'static str,
    color: [u8; 4],
    buffer: Option<Buffer>,
    width: u32,
    height: u32,
    first_configure: bool,
}

struct State {
    registry_state: RegistryState,
    output_state: OutputState,
    seat_state: SeatState,
    shm: Shm,
    pool: SlotPool,
    compositor: CompositorState,
    xdg_shell: XdgShell,
    windows: Vec<WindowInfo>,
    layers: Vec<LayerInfo>,
    popup: Option<PopupInfo>,
    pending_popup_grab: Option<(wl_seat::WlSeat, u32)>,
    seat: Option<wl_seat::WlSeat>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<WlPointer>,
    focused_surface: Option<WlSurface>,
}

impl State {
    fn surface_label(&self, surface: &WlSurface) -> &'static str {
        self.windows
            .iter()
            .find(|info| info.window.wl_surface() == surface)
            .map(|info| info.label)
            .or_else(|| {
                self.layers
                    .iter()
                    .find(|info| info.layer_surface.wl_surface() == surface)
                    .map(|info| info.label)
            })
            .or_else(|| {
                self.popup
                    .as_ref()
                    .filter(|info| info.popup.wl_surface() == surface)
                    .map(|info| info.label)
            })
            .unwrap_or("unknown surface")
    }

    fn focused_window_index(&self) -> Option<usize> {
        let focused = self.focused_surface.as_ref()?;
        self.windows.iter().position(|info| info.window.wl_surface() == focused)
    }

    fn draw_window(&mut self, surface: &WlSurface, qh: &QueueHandle<Self>) {
        if let Some(info) = self.windows.iter_mut().find(|info| info.window.wl_surface() == surface) {
            paint_solid(
                &mut self.pool,
                &mut info.buffer,
                info.window.wl_surface(),
                qh,
                info.width,
                info.height,
                info.color,
            );
            info.window.commit();
        }
    }

    fn draw_layer(&mut self, surface: &WlSurface, qh: &QueueHandle<Self>) {
        if let Some(info) = self.layers.iter_mut().find(|info| info.layer_surface.wl_surface() == surface) {
            paint_solid(
                &mut self.pool,
                &mut info.buffer,
                info.layer_surface.wl_surface(),
                qh,
                info.width,
                info.height,
                info.color,
            );
            info.layer_surface.commit();
        }
    }

    fn draw_popup(&mut self, qh: &QueueHandle<Self>) {
        if let Some(info) = &mut self.popup {
            paint_solid(
                &mut self.pool,
                &mut info.buffer,
                info.popup.wl_surface(),
                qh,
                info.width,
                info.height,
                info.color,
            );
            info.popup.wl_surface().commit();
        }
    }

    fn create_popup(&mut self, qh: &QueueHandle<Self>, serial: u32) {
        if self.focused_window_index() != Some(0) {
            eprintln!("focus window A before creating the popup");
            return;
        }

        self.create_popup_on(0, qh, serial);
    }

    fn create_popup_on_other_window(&mut self, qh: &QueueHandle<Self>, serial: u32) {
        let index = if self.focused_window_index() == Some(0) { 1 } else { 0 };
        self.create_popup_on(index, qh, serial);
    }

    fn create_popup_on(&mut self, index: usize, qh: &QueueHandle<Self>, serial: u32) {
        if self.popup.is_some() {
            eprintln!("popup is already open");
            return;
        }

        let Some(seat) = self.seat.clone() else {
            eprintln!("no seat available");
            return;
        };

        let window = &self.windows[index];
        let parent = window.window.xdg_surface();
        let label = window.label;
        let positioner = XdgPositioner::new(&self.xdg_shell).expect("failed to create positioner");
        positioner.set_size(POPUP_WIDTH as i32, POPUP_HEIGHT as i32);
        positioner.set_anchor_rect(40, 40, 1, 1);
        positioner.set_anchor(xdg_positioner::Anchor::BottomLeft);
        positioner.set_gravity(xdg_positioner::Gravity::BottomRight);

        match Popup::new(parent, &positioner, qh, &self.compositor, &self.xdg_shell) {
            Ok(popup) => {
                eprintln!("created popup on {label}; waiting for configure before grabbing");
                self.pending_popup_grab = Some((seat, serial));
                self.popup = Some(PopupInfo {
                    popup,
                    label: if index == 0 { "window A popup" } else { "window B popup" },
                    color: if index == 0 {
                        [0x00, 0xff, 0xff, 0xff]
                    } else {
                        [0xff, 0xff, 0x00, 0xff]
                    },
                    buffer: None,
                    width: POPUP_WIDTH,
                    height: POPUP_HEIGHT,
                    first_configure: true,
                });
            }
            Err(err) => eprintln!("failed to create popup: {err}"),
        }
    }

    fn create_layer_popup(&mut self, qh: &QueueHandle<Self>, serial: u32, focusable: bool) {
        if self.popup.is_some() {
            eprintln!("popup is already open");
            return;
        }

        let label = if focusable {
            "focusable Top panel"
        } else {
            "non-focusable Top panel"
        };
        let Some(index) = self.layers.iter().position(|info| info.label == label) else {
            eprintln!("start with --layers to create the {label} popup");
            return;
        };

        let layer_surface = self.layers[index].layer_surface.clone();
        if focusable && self.focused_surface.as_ref() != Some(layer_surface.wl_surface()) {
            eprintln!("focus the {label} before creating its popup");
            return;
        }

        let Some(seat) = self.seat.clone() else {
            eprintln!("no seat available");
            return;
        };

        let positioner = XdgPositioner::new(&self.xdg_shell).expect("failed to create positioner");
        positioner.set_size(POPUP_WIDTH as i32, POPUP_HEIGHT as i32);
        positioner.set_anchor_rect(20, 20, 1, 1);
        positioner.set_anchor(xdg_positioner::Anchor::BottomLeft);
        positioner.set_gravity(xdg_positioner::Gravity::BottomRight);

        let surface = self.compositor.create_surface(qh);
        match Popup::from_surface(None, &positioner, qh, surface, &self.xdg_shell) {
            Ok(popup) => {
                layer_surface.get_popup(popup.xdg_popup());
                popup.wl_surface().commit();
                eprintln!("created popup on the {label}; waiting for configure before grabbing");
                self.pending_popup_grab = Some((seat, serial));
                self.popup = Some(PopupInfo {
                    popup,
                    label: if focusable {
                        "focusable panel popup"
                    } else {
                        "non-focusable panel popup"
                    },
                    color: if focusable {
                        [0xff, 0x00, 0xff, 0xff]
                    } else {
                        [0xff, 0xff, 0x00, 0xff]
                    },
                    buffer: None,
                    width: POPUP_WIDTH,
                    height: POPUP_HEIGHT,
                    first_configure: true,
                });
            }
            Err(err) => eprintln!("failed to create layer popup: {err}"),
        }
    }

    fn toggle_fullscreen(&self) {
        let Some(index) = self.focused_window_index() else {
            eprintln!("focus a window before toggling fullscreen");
            return;
        };

        let info = &self.windows[index];
        if info.fullscreen {
            info.window.unset_fullscreen();
            eprintln!("unfullscreen requested for window {}", info.label);
        } else {
            info.window.set_fullscreen(None);
            eprintln!("fullscreen requested for window {}", info.label);
        }
    }
}

fn create_window(
    compositor: &CompositorState,
    xdg_shell: &XdgShell,
    qh: &QueueHandle<State>,
    label: &'static str,
    color: [u8; 4],
) -> WindowInfo {
    let surface = compositor.create_surface(qh);
    let window = xdg_shell.create_window(surface, WindowDecorations::RequestServer, qh);
    window.set_title(label);
    window.set_app_id("org.xfce.xfwl4.keyboard-focus-test");
    window.commit();

    WindowInfo {
        window,
        label,
        color,
        buffer: None,
        width: WINDOW_WIDTH,
        height: WINDOW_HEIGHT,
        first_configure: true,
        activated: false,
        fullscreen: false,
    }
}

struct LayerSpec {
    layer: Layer,
    anchor: Anchor,
    margin: (i32, i32, i32, i32),
    size: (u32, u32),
    keyboard_interactivity: KeyboardInteractivity,
    exclusive_zone: i32,
    label: &'static str,
    color: [u8; 4],
}

fn create_layer(compositor: &CompositorState, layer_shell: &LayerShell, qh: &QueueHandle<State>, spec: LayerSpec) -> LayerInfo {
    let surface = compositor.create_surface(qh);
    let layer_surface = layer_shell.create_layer_surface(qh, surface, spec.layer, Some(spec.label), None);
    layer_surface.set_anchor(spec.anchor);
    layer_surface.set_margin(spec.margin.0, spec.margin.1, spec.margin.2, spec.margin.3);
    layer_surface.set_size(spec.size.0, spec.size.1);
    layer_surface.set_keyboard_interactivity(spec.keyboard_interactivity);
    layer_surface.set_exclusive_zone(spec.exclusive_zone);
    layer_surface.commit();

    LayerInfo {
        layer_surface,
        label: spec.label,
        color: spec.color,
        buffer: None,
        width: spec.size.0.max(1),
        height: spec.size.1.max(1),
        first_configure: true,
    }
}

fn main() {
    let mut create_layers = false;
    let mut create_desktop = false;

    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--layers" => create_layers = true,
            "--desktop" => create_desktop = true,
            "--all" => {
                create_layers = true;
                create_desktop = true;
            }
            "--help" | "-h" => {
                eprintln!("Usage: keyboard_focus [--layers] [--desktop] [--all]");
                eprintln!();
                eprintln!("Creates two normal windows (A and B) and reports keyboard focus changes.");
                eprintln!("  --layers   create focusable/non-focusable Top panels and a non-focusable Overlay surface");
                eprintln!("  --desktop  create a non-focusable Background surface covering the output");
                return;
            }
            other => {
                eprintln!("error: unknown argument '{other}'");
                std::process::exit(2);
            }
        }
    }

    let (_conn, globals, qh, mut event_loop) = init_event_loop::<State>();

    let compositor = CompositorState::bind(&globals, &qh).unwrap();
    let shm = Shm::bind(&globals, &qh).unwrap();
    let xdg_shell = XdgShell::bind(&globals, &qh).unwrap();
    let layer_shell = LayerShell::bind(&globals, &qh).unwrap();
    let pool = SlotPool::new(POOL_SIZE, &shm).unwrap();

    // BGRA colors
    let window_a = create_window(&compositor, &xdg_shell, &qh, "window A", [0x00, 0x00, 0xcc, 0xff]);
    let window_b = create_window(&compositor, &xdg_shell, &qh, "window B", [0x00, 0xcc, 0x00, 0xff]);

    let mut layers = Vec::new();
    if create_layers {
        layers.push(create_layer(
            &compositor,
            &layer_shell,
            &qh,
            LayerSpec {
                layer: Layer::Top,
                anchor: Anchor::TOP | Anchor::LEFT,
                margin: (20, 0, 0, 20),
                size: (PANEL_WIDTH, PANEL_HEIGHT),
                keyboard_interactivity: KeyboardInteractivity::OnDemand,
                exclusive_zone: 0,
                label: "focusable Top panel",
                color: [0xcc, 0x88, 0x00, 0xff],
            },
        ));
        layers.push(create_layer(
            &compositor,
            &layer_shell,
            &qh,
            LayerSpec {
                layer: Layer::Top,
                anchor: Anchor::BOTTOM | Anchor::RIGHT,
                margin: (0, 20, 20, 0),
                size: (PANEL_WIDTH, PANEL_HEIGHT),
                keyboard_interactivity: KeyboardInteractivity::None,
                exclusive_zone: 0,
                label: "non-focusable Top panel",
                color: [0x00, 0x88, 0xcc, 0xff],
            },
        ));
    }

    if create_layers {
        layers.push(create_layer(
            &compositor,
            &layer_shell,
            &qh,
            LayerSpec {
                layer: Layer::Overlay,
                anchor: Anchor::TOP | Anchor::RIGHT,
                margin: (20, 20, 0, 0),
                size: (PANEL_WIDTH, PANEL_HEIGHT),
                keyboard_interactivity: KeyboardInteractivity::None,
                exclusive_zone: -1,
                label: "non-focusable Overlay surface",
                color: [0xff, 0xff, 0xff, 0xff],
            },
        ));
    }

    if create_desktop {
        layers.push(create_layer(
            &compositor,
            &layer_shell,
            &qh,
            LayerSpec {
                layer: Layer::Background,
                anchor: Anchor::all(),
                margin: (0, 0, 0, 0),
                size: (0, 0),
                keyboard_interactivity: KeyboardInteractivity::None,
                exclusive_zone: -1,
                label: "non-focusable Background surface",
                color: [0x30, 0x30, 0x30, 0xff],
            },
        ));
    }

    let mut state = State {
        registry_state: RegistryState::new(&globals),
        output_state: OutputState::new(&globals, &qh),
        seat_state: SeatState::new(&globals, &qh),
        shm,
        pool,
        compositor,
        xdg_shell,
        windows: vec![window_a, window_b],
        layers,
        popup: None,
        pending_popup_grab: None,
        seat: None,
        keyboard: None,
        pointer: None,
        focused_surface: None,
    };

    eprintln!("Window A is red, window B is green.");
    if create_layers {
        eprintln!("Focusable Top panel is blue; non-focusable Top panel is orange; Overlay surface is white.");
    }
    if create_desktop {
        eprintln!("Background surface is dark gray.");
    }
    eprintln!("Keyboard enter/leave and window activated/fullscreen changes are printed.");
    eprintln!();
    eprintln!("Controls:");
    eprintln!("  Click windows to focus them.");
    eprintln!("  Click the focusable Top panel to focus it.");
    eprintln!("  Click the non-focusable Top panel; keyboard focus should not move below it.");
    eprintln!("  p: create a grabbed popup on window A (focus window A first).");
    eprintln!("  r: create a grabbed popup on the other window; fullscreen the focused window first to test grab rejection.");
    if create_layers {
        eprintln!("  l: create a grabbed popup on the focusable Top panel (focus it first).");
        eprintln!("  n: create a grabbed popup on the non-focusable Top panel.");
    }
    eprintln!("  Click a popup itself to dismiss it.");
    eprintln!("  f: toggle fullscreen on the focused window.");
    eprintln!("  q: quit.");
    eprintln!();

    event_loop.run(Duration::from_millis(16), &mut state, |_state| {}).unwrap();
}

impl ProvidesRegistryState for State {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }

    registry_handlers![OutputState, SeatState];
}

impl CompositorHandler for State {
    fn frame(&mut self, _conn: &Connection, qh: &QueueHandle<Self>, surface: &WlSurface, _time: u32) {
        if self.windows.iter().any(|info| info.window.wl_surface() == surface) {
            self.draw_window(surface, qh);
        } else if self.layers.iter().any(|info| info.layer_surface.wl_surface() == surface) {
            self.draw_layer(surface, qh);
        } else if self.popup.as_ref().is_some_and(|info| info.popup.wl_surface() == surface) {
            self.draw_popup(qh);
        }
    }

    fn surface_enter(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _surface: &WlSurface, _output: &wl_output::WlOutput) {}

    fn surface_leave(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _surface: &WlSurface, _output: &wl_output::WlOutput) {}

    fn transform_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &WlSurface,
        _new_transform: wl_output::Transform,
    ) {
    }

    fn scale_factor_changed(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _surface: &WlSurface, _new_factor: i32) {}
}

impl OutputHandler for State {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _output: wl_output::WlOutput) {}

    fn update_output(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _output: wl_output::WlOutput) {}

    fn output_destroyed(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _output: wl_output::WlOutput) {}
}

impl ShmHandler for State {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl SeatHandler for State {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    fn new_seat(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, seat: wl_seat::WlSeat) {
        self.seat = Some(seat);
    }

    fn new_capability(&mut self, _conn: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = Some(self.seat_state.get_keyboard(qh, &seat, None).expect("failed to create keyboard"));
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            self.pointer = Some(self.seat_state.get_pointer(qh, &seat).expect("failed to create pointer"));
        }
        if matches!(capability, Capability::Keyboard | Capability::Pointer) {
            self.seat = Some(seat);
        }
    }

    fn remove_capability(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _seat: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Keyboard
            && let Some(keyboard) = self.keyboard.take()
        {
            keyboard.release();
        }
        if capability == Capability::Pointer
            && let Some(pointer) = self.pointer.take()
        {
            pointer.release();
        }
    }

    fn remove_seat(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _seat: wl_seat::WlSeat) {}
}

impl KeyboardHandler for State {
    fn enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        surface: &WlSurface,
        _serial: u32,
        _raw: &[u32],
        _keysyms: &[Keysym],
    ) {
        self.focused_surface = Some(surface.clone());
        eprintln!("keyboard enter: {}", self.surface_label(surface));
    }

    fn leave(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        surface: &WlSurface,
        _serial: u32,
    ) {
        if self.focused_surface.as_ref() == Some(surface) {
            self.focused_surface = None;
        }
        eprintln!("keyboard leave: {}", self.surface_label(surface));
    }

    fn press_key(&mut self, _conn: &Connection, qh: &QueueHandle<Self>, _keyboard: &wl_keyboard::WlKeyboard, serial: u32, event: KeyEvent) {
        eprintln!("key pressed: {:?}", event.keysym);
        match event.keysym {
            Keysym::p => self.create_popup(qh, serial),
            Keysym::r => self.create_popup_on_other_window(qh, serial),
            Keysym::l => self.create_layer_popup(qh, serial, true),
            Keysym::n => self.create_layer_popup(qh, serial, false),
            Keysym::f => self.toggle_fullscreen(),
            Keysym::q => std::process::exit(0),
            _ => {}
        }
    }

    fn repeat_key(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        _event: KeyEvent,
    ) {
    }

    fn release_key(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        _event: KeyEvent,
    ) {
    }

    fn update_modifiers(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        _modifiers: Modifiers,
        _raw_modifiers: RawModifiers,
        _layout: u32,
    ) {
    }
}

impl PointerHandler for State {
    fn pointer_frame(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _pointer: &WlPointer, events: &[PointerEvent]) {
        for event in events {
            if matches!(event.kind, PointerEventKind::Press { .. })
                && self.popup.as_ref().is_some_and(|info| info.popup.wl_surface() == &event.surface)
            {
                eprintln!("popup clicked; dismissing");
                self.popup = None;
                self.pending_popup_grab = None;
            }
        }
    }
}

impl WindowHandler for State {
    fn configure(&mut self, _conn: &Connection, qh: &QueueHandle<Self>, window: &Window, configure: WindowConfigure, _serial: u32) {
        let surface = window.wl_surface().clone();
        let Some(info) = self.windows.iter_mut().find(|info| info.window.wl_surface() == &surface) else {
            return;
        };

        let activated = configure.state.contains(WindowState::ACTIVATED);
        let fullscreen = configure.state.contains(WindowState::FULLSCREEN);
        if info.activated != activated || info.fullscreen != fullscreen {
            info.activated = activated;
            info.fullscreen = fullscreen;
            eprintln!("window {}: activated={activated} fullscreen={fullscreen}", info.label);
        }

        let (new_w, new_h, redraw) = apply_window_configure(
            &configure,
            info.first_configure,
            (info.width, info.height),
            (info.width, info.height),
        );
        if redraw {
            info.first_configure = false;
            info.buffer = None;
            info.width = new_w;
            info.height = new_h;
            self.draw_window(&surface, qh);
        } else {
            info.window.commit();
        }
    }

    fn request_close(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _window: &Window) {
        std::process::exit(0);
    }
}

impl LayerShellHandler for State {
    fn closed(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, layer: &LayerSurface) {
        eprintln!("layer closed: {}", self.surface_label(layer.wl_surface()));
        self.layers.retain(|info| info.layer_surface.wl_surface() != layer.wl_surface());
    }

    fn configure(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        let surface = layer.wl_surface().clone();
        let Some(info) = self.layers.iter_mut().find(|info| info.layer_surface.wl_surface() == &surface) else {
            return;
        };

        let (new_w, new_h, redraw) = apply_layer_surface_configure(&configure, info.first_configure, (info.width, info.height));
        if redraw {
            info.first_configure = false;
            info.buffer = None;
            info.width = new_w;
            info.height = new_h;
            self.draw_layer(&surface, qh);
        } else {
            info.layer_surface.commit();
        }
    }
}

impl PopupHandler for State {
    fn configure(&mut self, _conn: &Connection, qh: &QueueHandle<Self>, popup: &Popup, configure: PopupConfigure) {
        if let Some((seat, serial)) = self.pending_popup_grab.take() {
            popup.xdg_popup().grab(&seat, serial);
            eprintln!("requested popup grab");
        }

        let Some(info) = self.popup.as_mut() else {
            return;
        };
        if info.popup.wl_surface() != popup.wl_surface() {
            return;
        }

        let new_w = configure.width.max(1) as u32;
        let new_h = configure.height.max(1) as u32;
        if info.first_configure || new_w != info.width || new_h != info.height {
            info.first_configure = false;
            info.buffer = None;
            info.width = new_w;
            info.height = new_h;
            self.draw_popup(qh);
        } else {
            info.popup.wl_surface().commit();
        }
    }

    fn done(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, popup: &Popup) {
        if self
            .popup
            .as_ref()
            .is_some_and(|info| info.popup.wl_surface() == popup.wl_surface())
        {
            eprintln!("popup dismissed");
            self.popup = None;
            self.pending_popup_grab = None;
        }
    }
}

delegate_registry!(State);
delegate_dispatch2!(State);
