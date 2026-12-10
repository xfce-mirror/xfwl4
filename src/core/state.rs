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
//
// Portions of this file are based on "anvil", an example compositor
// based on the smithay crate, and are licensed under the MIT license
// with the following terms:
//
// Copyright (C) Victor Berger <victor.berger@m4x.org>
// Copyright (C) Drakulix (Victoria Brekenfeld)
//
// Permission is hereby granted, free of charge, to any person obtaining a
// copy of this software and associated documentation files (the "Software"),
// to deal in the Software without restriction, including without limitation
// the rights to use, copy, modify, merge, publish, distribute, sublicense,
// and/or sell copies of the Software, and to permit persons to whom the
// Software is furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in
// all copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
// FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
// DEALINGS IN THE SOFTWARE.

use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    ffi::{OsStr, OsString},
    os::{fd::AsRawFd, unix::net::UnixStream},
    process::{Child, Command},
    rc::Rc,
    sync::Arc,
};

use anyhow::anyhow;
use calloop::EventSource;
use pango::prelude::FontMapExt;
use rustix::{io::FdFlags, process::Signal};
use smithay::{
    backend::{input::InputTime, renderer::Texture},
    input::{Seat, SeatState, keyboard::XkbConfig, pointer::PointerHandle},
    reexports::{
        calloop::{
            Interest, LoopHandle, LoopSignal, Mode, PostAction, RegistrationToken,
            channel::{self, Sender},
            generic::Generic,
            timer::{TimeoutAction, Timer},
        },
        rustix::process::Pid,
        wayland_server::{
            Client, Display, DisplayHandle,
            backend::{ClientData, ClientId, DisconnectReason},
        },
    },
    utils::{Clock, Monotonic, Time},
    wayland::{
        alpha_modifier::AlphaModifierState,
        commit_timing::CommitTimingManagerState,
        compositor::{CompositorClientState, CompositorState},
        cursor_shape::CursorShapeManagerState,
        fifo::FifoManagerState,
        fixes::FixesState,
        fractional_scale::FractionalScaleManagerState,
        idle_inhibit::IdleInhibitManagerState,
        idle_notify::IdleNotifierState,
        image_copy_capture::ImageCopyCaptureState,
        input_method::InputMethodManagerState,
        keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitState,
        output::OutputManagerState,
        pointer_constraints::PointerConstraintsState,
        pointer_gestures::PointerGesturesState,
        presentation::PresentationState,
        relative_pointer::RelativePointerManagerState,
        security_context::{SecurityContext, SecurityContextState},
        selection::{
            data_device::DataDeviceState, ext_data_control::DataControlState as ExtDataControlState,
            primary_selection::PrimarySelectionState, wlr_data_control::DataControlState as WlrDataControlState,
        },
        shell::{
            wlr_layer::WlrLayerShellState,
            xdg::{XdgShellState, dialog::XdgDialogState},
        },
        shm::ShmState,
        single_pixel_buffer::SinglePixelBufferState,
        socket::ListeningSocketSource,
        tablet_manager::TabletManagerState,
        text_input::TextInputManagerState,
        viewporter::ViewporterState,
        virtual_keyboard::VirtualKeyboardManagerState,
        xdg_activation::XdgActivationState,
        xdg_foreign::XdgForeignState,
        xdg_toplevel_icon::XdgToplevelIconManager,
    },
};
use tracing::{error, info, warn};

use crate::{
    backend::{Backend, BackendType},
    core::{
        config::{
            DEFAULT_KEY_REPEAT_DELAY, DEFAULT_KEY_REPEAT_RATE, KeyboardConfig, OutputsConfig, ShortcutsState, UiSettings, Xfwl4Config,
        },
        cursor::{CursorState, CursorTheme},
        cycle::CyclingState,
        drawing::decorations::{DecorBackgroundState, DecorButtonName, DecorButtonState, DecorationResources, DecorationTheme},
        handlers::{
            AccessibilityState, DecorationState, ExtImageCaptureSourceState, ExtSessionLockState, ForeignToplevelState, ProtocolDelegates,
            SessionState, xfwl4_compositor_ui::WindowMenuState,
        },
        input_handler::InputState,
        shell::{GrabState, ShellState, ssd::DecorationInput},
        util::{CalloopChildSource, ChildExited, ClientExt, FreedesktopIconsIconTheme, LaptopLidState, get_laptop_lid_state},
        workspaces::WorkspaceManager,
    },
    protocols::{
        output_management::OutputManagementState,
        wlr_screencopy::WlrScreencopyState,
        xfce_output::XfceOutputState,
        xfwl4_compositor_ui::{CompositorUiHandler, CompositorUiState},
    },
    ui::UI_PROCESS_WAYLAND_SOCKET_ENV_NAME,
    util::{icon::FALLBACK_ICON_NAME, icon_theme::IconTheme},
};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum WindowClient {
    Wayland(ClientId),
    X11(u32),
}

#[derive(Debug)]
pub(crate) struct ClientState {
    is_ui: bool,
    pub compositor_state: CompositorClientState,
    pub security_context: Option<SecurityContext>,
    disconnect_tx: Sender<ClientId>,
}

impl ClientState {
    pub fn new(is_ui: bool, client_disconnect_tx: Sender<ClientId>) -> Self {
        Self {
            is_ui,
            compositor_state: CompositorClientState::default(),
            security_context: None,
            disconnect_tx: client_disconnect_tx,
        }
    }

    pub fn with_security_context(client_disconnect_tx: Sender<ClientId>, security_context: SecurityContext) -> Self {
        Self {
            is_ui: false,
            compositor_state: CompositorClientState::default(),
            security_context: Some(security_context),
            disconnect_tx: client_disconnect_tx,
        }
    }
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}

    fn disconnected(&self, client_id: ClientId, _reason: DisconnectReason) {
        let _ = self.disconnect_tx.send(client_id);
    }
}

pub struct Xfwl4State<BackendData: Backend + 'static> {
    pub(crate) core: Xfwl4Core<BackendData>,
    pub(crate) backend: BackendData,
}

pub struct Xfwl4Core<BackendData: Backend + 'static> {
    is_running: bool,
    socket_name: Option<String>,
    pub(crate) display_handle: DisplayHandle,
    pub(in crate::core) loop_handle: LoopHandle<'static, Xfwl4State<BackendData>>,
    stop_signal: LoopSignal,
    clock: Clock<Monotonic>,
    subprocess_environment: HashMap<OsString, OsString>,
    session_app_pid: Option<Pid>,

    pub(in crate::core) config: Xfwl4Config,
    pub(in crate::core) outputs_config: OutputsConfig<BackendData>,
    pub(in crate::core) keyboard_config: KeyboardConfig,
    pub(in crate::core) decorations_resources: DecorationResources,
    pub(in crate::core) ui_settings: UiSettings,
    laptop_lid_state: Option<LaptopLidState>,
    clients_with_windows: HashSet<WindowClient>,
    client_disconnect_tx: Sender<ClientId>,

    pub(in crate::core) workspace_manager: WorkspaceManager<BackendData>,

    // Shared with everything that owns state the renderer reads, so each can mark itself when it
    // changes; drained once per event loop iteration by `refresh_and_flush_clients()`.
    render_dirty: Rc<Cell<bool>>,

    pub(in crate::core) input_state: InputState,
    pub(in crate::core) grab_state: GrabState<BackendData>,
    pub(in crate::core) seat: Seat<Xfwl4State<BackendData>>,
    pub(in crate::core) pointer: PointerHandle<Xfwl4State<BackendData>>,
    pub(in crate::core) cycling_state: CyclingState,
    window_id_counter: u32,
    pub(in crate::core) window_menu_state: WindowMenuState<BackendData>,

    pub(in crate::core) compositor_ui_state: CompositorUiState,
    pub(in crate::core) protocol_delegates: ProtocolDelegates<BackendData>,
    pub(in crate::core) shell_state: ShellState,
    pub(in crate::core) shortcuts_state: ShortcutsState,

    pub(in crate::core) cursor_state: CursorState,

    #[cfg(feature = "xwayland")]
    pub(in crate::core) xwayland_state: crate::core::x11_wm::XWaylandState,
}

impl<BackendData: Backend + 'static> Xfwl4State<BackendData> {
    pub fn new(
        display: Display<Xfwl4State<BackendData>>,
        handle: LoopHandle<'static, Xfwl4State<BackendData>>,
        stop_signal: LoopSignal,
        backend_data: BackendData,
        listen_on_socket: bool,
    ) -> Xfwl4State<BackendData> {
        let dh = display.handle();

        let clock = Clock::new();

        // init wayland clients
        let socket_name = if listen_on_socket {
            let source = ListeningSocketSource::new_auto().unwrap();
            let socket_name = source.socket_name().to_string_lossy().into_owned();
            handle
                .insert_source(source, |client_stream, _, state| {
                    if let Err(err) = state.core.display_handle.insert_client(
                        client_stream,
                        Arc::new(ClientState::new(false, state.core.client_disconnect_tx.clone())),
                    ) {
                        warn!("Failed to get credentials for new client: {err}");
                    }
                })
                .expect("Failed to init wayland socket source");
            info!(name = socket_name, "Listening on wayland socket");
            Some(socket_name)
        } else {
            None
        };
        handle
            .insert_source(Generic::new(display, Interest::READ, Mode::Level), |_, display, data| {
                profiling::scope!("dispatch_clients");
                // SAFETY: we don't drop the display
                unsafe {
                    display.get_mut().dispatch_clients(data)?;
                }
                Ok(PostAction::Continue)
            })
            .expect("Failed to init wayland server source");

        let (config, config_notifier) = Xfwl4Config::new(handle.clone()).expect("Failed to load initial config");
        handle
            .insert_source(config_notifier, |event, _, state| {
                if let channel::Event::Msg(property_name) = event {
                    if property_name == "theme" {
                        if let Err(err) = state.load_decoration_theme() {
                            tracing::warn!("Failed to load theme: {err}");
                        }
                    } else if state.core.config.is_decoration_setting(&property_name) {
                        state.update_window_decorations_properties();
                    } else if property_name == "cycle_tabwin_mode" || property_name == "cycle_preview" {
                        state.update_toplevel_icon_sizes();
                    } else if matches!(
                        property_name.as_str(),
                        "margin_bottom" | "margin_left" | "margin_right" | "margin_top"
                    ) {
                        state.reapply_anchored_layouts();
                    }

                    state.schedule_render();
                }
            })
            .expect("Failed to register xfconf xfwm4 source with event loop");

        // init globals
        let compositor_state = CompositorState::new::<Self>(&dh);
        let data_device_state = DataDeviceState::new::<Self>(&dh);
        let layer_shell_state = WlrLayerShellState::new::<Self>(&dh);
        let output_manager_state = OutputManagerState::new_with_xdg_output::<Self>(&dh);
        let primary_selection_state = PrimarySelectionState::new::<Self>(&dh);
        let wlr_data_control_state =
            WlrDataControlState::new::<Self, _>(&dh, Some(&primary_selection_state), |client| !client.has_security_context());
        let ext_data_control_state =
            ExtDataControlState::new::<Self, _>(&dh, Some(&primary_selection_state), |client| !client.has_security_context());
        let mut seat_state = SeatState::new();
        let shm_state = ShmState::new::<Self>(&dh, vec![]);
        let viewporter_state = ViewporterState::new::<Self>(&dh);
        let xdg_activation_state = XdgActivationState::new::<Self>(&dh);
        let decoration_state = DecorationState::new::<BackendData>(&dh, handle.clone());
        let xdg_shell_state = XdgShellState::new::<Self>(&dh);
        let xdg_dialog_state = XdgDialogState::new::<Self>(&dh);
        let xdg_toplevel_icon_manager = XdgToplevelIconManager::new::<Self>(&dh);
        let presentation_state = PresentationState::new::<Self>(&dh, clock.id() as u32);
        let fractional_scale_manager_state = FractionalScaleManagerState::new::<Self>(&dh);
        let xdg_foreign_state = XdgForeignState::new::<Self>(&dh);
        let single_pixel_buffer_state = SinglePixelBufferState::new::<Self>(&dh);
        let fifo_manager_state = FifoManagerState::new::<Self>(&dh);
        let commit_timing_manager_state = CommitTimingManagerState::new::<Self>(&dh);
        let cursor_shape_manager_state = CursorShapeManagerState::new::<Self>(&dh);
        TextInputManagerState::new::<Self>(&dh);
        InputMethodManagerState::new::<Self, _>(&dh, |client| !client.has_security_context());
        VirtualKeyboardManagerState::new::<Self, _>(&dh, |client| !client.has_security_context());
        // Expose global only if backend supports relative motion events
        if BackendData::HAS_RELATIVE_MOTION {
            RelativePointerManagerState::new::<Self>(&dh);
        }
        PointerConstraintsState::new::<Self>(&dh);
        if BackendData::HAS_GESTURES {
            PointerGesturesState::new::<Self>(&dh);
        }
        TabletManagerState::new::<Self>(&dh);
        SecurityContextState::new::<Self, _>(&dh, |client| !client.has_security_context());
        FixesState::new::<Self>(&dh);
        AlphaModifierState::new::<Self>(&dh);

        // init input
        let seat_name = backend_data.seat_name();
        let mut seat = seat_state.new_wl_seat(&dh, seat_name.clone());

        let pointer = seat.add_pointer();

        seat.add_keyboard(XkbConfig::default(), DEFAULT_KEY_REPEAT_DELAY, DEFAULT_KEY_REPEAT_RATE)
            .expect("Failed to initialize the keyboard");
        let keyboard_config = KeyboardConfig::new(handle.clone());

        let keyboard_shortcuts_inhibit_state = KeyboardShortcutsInhibitState::new::<Self>(&dh);

        let ext_idle_notifier_state = IdleNotifierState::new(&dh, handle.clone());
        IdleInhibitManagerState::new::<Self>(&dh);

        let ext_session_lock_state =
            ExtSessionLockState::new::<BackendData>(&dh, handle.clone()).expect("Failed to initialize session lock state");

        let foreign_toplevel_state = ForeignToplevelState::<BackendData>::new(&dh);

        let ext_image_capture_source_state = ExtImageCaptureSourceState::new::<BackendData>(&dh);
        let image_copy_capture_state = ImageCopyCaptureState::new_with_filter::<Self, _>(&dh, |client| !client.has_security_context());
        let wlr_screencopy_state = WlrScreencopyState::new::<Self, _>(&dh, |client| !client.has_security_context());

        let output_management_state = OutputManagementState::new::<Self, _>(&dh, |client| !client.has_security_context());
        let xfce_output_state = XfceOutputState::new::<Self, _>(&dh, |client| !client.has_security_context());
        let outputs_config = OutputsConfig::new(handle.clone(), output_management_state, xfce_output_state);

        #[cfg(feature = "xwayland")]
        let xwayland_shell_state = smithay::wayland::xwayland_shell::XWaylandShellState::new::<Self>(&dh.clone());

        #[cfg(feature = "xwayland")]
        smithay::wayland::xwayland_keyboard_grab::XWaylandKeyboardGrabState::new::<Self>(&dh.clone());

        let render_dirty = Rc::new(Cell::new(false));
        let workspace_manager = WorkspaceManager::new(&dh, &handle, Rc::clone(&render_dirty));

        let (cursor_theme, notifier) = CursorTheme::new(handle.clone());
        handle
            .insert_source(notifier, |_, _, state| {
                #[cfg(feature = "xwayland")]
                {
                    state.x11_update_scale();
                    state.x11_update_xrm_xcursor();
                }
                state.schedule_render();
            })
            .unwrap();
        let cursor_state = CursorState::new(cursor_theme, Rc::clone(&render_dirty));

        let accessibility_state = AccessibilityState::<BackendData>::new(&dh);

        let ui_settings = UiSettings::new(handle.clone());
        let icon_theme = FreedesktopIconsIconTheme::new(ui_settings.icon_theme_name());
        let font_options = {
            let mut options = gtk::cairo::FontOptions::new().expect("creating cairo FontOptions should not fail");
            options.set_hint_metrics(gtk::cairo::HintMetrics::On);
            options.set_hint_style(ui_settings.hint_style());
            options.set_subpixel_order(ui_settings.subpixel_order());
            options.set_antialias(ui_settings.antialias());
            options
        };
        let decorations_resources = DecorationResources::new(font_options, icon_theme);

        let laptop_lid_state = get_laptop_lid_state();

        let session_state = SessionState::new::<BackendData>(&dh, handle.clone()).expect("failed to initialize session state");

        let client_is_ui = |client: &Client| client.get_data::<ClientState>().is_some_and(|state| state.is_ui);
        let compositor_ui_state = CompositorUiState::new::<Self, _>(&dh, client_is_ui);

        let (client_disconnect_tx, client_disconnect_rx) = channel::channel::<ClientId>();
        handle
            .insert_source(client_disconnect_rx, |event, _, state| {
                if let channel::Event::Msg(client_id) = event {
                    state.core.clients_with_windows.remove(&WindowClient::Wayland(client_id.clone()));
                    if state
                        .core
                        .grab_state
                        .wireframe()
                        .is_some_and(|wireframe| wireframe.is_owned_by(&client_id))
                    {
                        state.core.grab_state.clear_wireframe();
                    }
                    state.core.remove_window_client(WindowClient::Wayland(client_id.clone()));

                    if state.core.protocol_delegates.client_disconnected(client_id) {
                        state.core.set_pointer_focus_dirty();
                        state.schedule_render();
                    }
                }
            })
            .expect("Failed to insert client disconnect source");

        let mut state = Xfwl4State {
            backend: backend_data,
            core: Xfwl4Core {
                is_running: true,
                display_handle: dh,
                socket_name,
                stop_signal,
                loop_handle: handle,
                clients_with_windows: HashSet::default(),
                client_disconnect_tx,
                config,
                outputs_config,
                workspace_manager,
                render_dirty: Rc::clone(&render_dirty),
                decorations_resources,
                ui_settings,
                laptop_lid_state,
                compositor_ui_state,
                window_id_counter: 0,
                cycling_state: CyclingState::default(),
                window_menu_state: WindowMenuState::default(),

                protocol_delegates: ProtocolDelegates::new(
                    accessibility_state,
                    commit_timing_manager_state,
                    cursor_shape_manager_state,
                    data_device_state,
                    decoration_state,
                    ext_data_control_state,
                    ext_idle_notifier_state,
                    ext_image_capture_source_state,
                    ext_session_lock_state,
                    fifo_manager_state,
                    foreign_toplevel_state,
                    fractional_scale_manager_state,
                    image_copy_capture_state,
                    keyboard_shortcuts_inhibit_state,
                    output_manager_state,
                    presentation_state,
                    primary_selection_state,
                    seat_state,
                    session_state,
                    shm_state,
                    single_pixel_buffer_state,
                    viewporter_state,
                    wlr_data_control_state,
                    wlr_screencopy_state,
                    xdg_activation_state,
                    xdg_foreign_state,
                    xdg_toplevel_icon_manager,
                ),
                shell_state: ShellState::new(
                    compositor_state,
                    layer_shell_state,
                    xdg_dialog_state,
                    xdg_shell_state,
                    #[cfg(feature = "xwayland")]
                    xwayland_shell_state,
                ),

                cursor_state,

                input_state: InputState::default(),
                grab_state: GrabState::new(Rc::clone(&render_dirty)),
                seat,
                pointer,
                keyboard_config,
                shortcuts_state: ShortcutsState::default(),
                clock,
                subprocess_environment: HashMap::new(),
                session_app_pid: None,

                #[cfg(feature = "xwayland")]
                xwayland_state: crate::core::x11_wm::XWaylandState::default(),
            },
        };

        if let Some(socket_name) = state.core.socket_name.clone() {
            state.core.register_subprocess_env("WAYLAND_DISPLAY", socket_name);
        }

        state
    }

    pub fn init(&mut self) -> anyhow::Result<()> {
        self.initialize_outputs();
        self.load_decoration_theme()?;

        // Force FreedesktopIconTheme and librsvg to do its init stuff so we don't take that hit
        // the first time we map a window with SSDs.
        if let Some(window_icon_size) = self
            .core
            .decorations_resources
            .decoration_theme()
            .and_then(|theme| theme.button_texture(DecorButtonName::Menu, DecorButtonState::Active, DecorBackgroundState::Active))
            .map(|tex| tex.width().min(tex.height()))
        {
            let icon_theme = self.core.decorations_resources.icon_theme();
            let _ = icon_theme.load_icon(FALLBACK_ICON_NAME, window_icon_size, 1.);
            let _ = icon_theme.load_icon(FALLBACK_ICON_NAME, window_icon_size, 2.);
        }

        // And force a first text rendering to do the global fontconfig init and load the default
        // font.
        if let Ok(surface) = cairo::ImageSurface::create(cairo::Format::ARgb32, 150, 40)
            && let Ok(cr) = cairo::Context::new(&surface)
        {
            let ctx = self.core.decorations_resources.font_map().create_context();
            pangocairo::functions::context_set_font_options(&ctx, Some(self.core.decorations_resources.font_options()));
            let layout = pango::Layout::new(&ctx);
            layout.set_font_description(Some(&pango::FontDescription::from_string(&self.core.config.title_font())));
            layout.set_text("pangocairo warmup");
            pangocairo::functions::show_layout(&cr, &layout);
            surface.flush();
        }

        Ok(())
    }

    pub fn socket_name(&self) -> Option<&str> {
        self.core.socket_name.as_deref()
    }

    pub fn backend_type(&self) -> BackendType {
        self.backend.backend_type()
    }

    pub fn spawn_subprocess(&self, command: &mut Command) -> std::io::Result<Child> {
        command.envs(self.core.subprocess_environment.iter()).spawn()
    }

    pub fn start_ui(&mut self) -> anyhow::Result<()> {
        let gtk_wayland_socket = UnixStream::pair()?;
        rustix::io::fcntl_setfd(&gtk_wayland_socket.0, FdFlags::CLOEXEC)?;
        rustix::io::fcntl_setfd(&gtk_wayland_socket.1, FdFlags::empty())?;

        let ui_wayland_socket = UnixStream::pair()?;
        rustix::io::fcntl_setfd(&ui_wayland_socket.0, FdFlags::CLOEXEC)?;
        rustix::io::fcntl_setfd(&ui_wayland_socket.1, FdFlags::empty())?;

        self.core.display_handle.insert_client(
            gtk_wayland_socket.0,
            Arc::new(ClientState::new(true, self.core.client_disconnect_tx.clone())),
        )?;
        self.core.display_handle.insert_client(
            ui_wayland_socket.0,
            Arc::new(ClientState::new(true, self.core.client_disconnect_tx.clone())),
        )?;

        let socket_env = [
            (
                OsStr::new("WAYLAND_SOCKET").to_os_string(),
                OsStr::new(&gtk_wayland_socket.1.as_raw_fd().to_string()).to_os_string(),
            ),
            (
                OsStr::new(UI_PROCESS_WAYLAND_SOCKET_ENV_NAME).to_os_string(),
                OsStr::new(&ui_wayland_socket.1.as_raw_fd().to_string()).to_os_string(),
            ),
        ];

        let child_env = self
            .core
            .subprocess_environment
            .iter()
            .chain(socket_env.iter().map(|(name, value)| (name, value)));

        let child = crate::ui::start(child_env)?;
        let _ = self.core.compositor_ui_state.reset();

        let source = CalloopChildSource::new(child)?;
        self.core
            .loop_handle
            .insert_source(source, |status, _, state| {
                if state.core.compositor_ui_state.reset() {
                    state.tabwin_destroyed();
                }
                state.core.window_menu_state.reset();

                let restart = match status {
                    ChildExited::Normal(0) => false,
                    ChildExited::Normal(code) => {
                        tracing::warn!("UI process exited with status {code}; restarting");
                        true
                    }
                    ChildExited::Signaled(signum) => {
                        tracing::warn!("UI process exited with signal {signum}; restarting");
                        true
                    }
                    ChildExited::Error(err) => {
                        tracing::warn!("UI process exited with error; restarting: {err}");
                        true
                    }
                };

                if restart && let Err(err) = state.start_ui() {
                    tracing::error!("Failed to restart UI process: {err}");
                }
            })
            .map_err(|err| anyhow!("Failed to insert UI child source: {err}"))?;

        Ok(())
    }

    pub fn start_session_application(&mut self, command: (OsString, Vec<OsString>)) -> anyhow::Result<()> {
        let child = self.spawn_subprocess(Command::new(&command.0).args(&command.1))?;
        self.core.session_app_pid = Some(Pid::from_child(&child));
        let source = CalloopChildSource::new(child)?;

        self.core
            .loop_handle
            .insert_source(source, move |status, _, state| {
                state.core.session_app_pid = None;

                match status {
                    ChildExited::Normal(0) => {
                        tracing::debug!("Session-controlling app quit normally; shutting down");
                        state.shutdown();
                    }
                    ChildExited::Normal(code) => tracing::warn!("Session app process exited with status {code}"),
                    ChildExited::Signaled(signum) => tracing::warn!("Session app process exited with signal {signum}"),
                    ChildExited::Error(err) => tracing::warn!("Session app process exited with error: {err}"),
                }
            })
            .map_err(|err| anyhow!("Failed to insert session app child source: {err}"))?;

        Ok(())
    }

    pub(in crate::core) fn load_decoration_theme(&mut self) -> anyhow::Result<DecorationTheme> {
        let theme_path = self.core.config.theme_path().ok_or_else(|| anyhow!("Unable to find theme path"))?;
        let renderer = self.backend.renderer(
            #[cfg(feature = "udev")]
            None,
        )?;
        let decoration_theme = DecorationTheme::load(renderer, theme_path, &self.core.config.resolved_theme_colors())?;
        self.core.decorations_resources.update_decoration_theme(decoration_theme.clone());

        self.update_window_decorations_theme(&decoration_theme);
        self.update_toplevel_icon_sizes();
        self.schedule_render();

        tracing::debug!("loaded decoration theme");

        Ok(decoration_theme)
    }

    fn update_toplevel_icon_sizes(&mut self) {
        const WANTED_ICON_SIZES: &[i32] = &[16, 32, 48, 64, 128, 256, 512];

        let output_scales = self
            .core
            .workspace_manager
            .outputs()
            .map(|output| output.current_scale().fractional_scale())
            .chain([1.])
            .collect::<Vec<_>>();

        let menu_button_sizes = self
            .core
            .decorations_resources
            .decoration_theme()
            .and_then(|theme| theme.button_texture(DecorButtonName::Menu, DecorButtonState::Active, DecorBackgroundState::Active))
            .map(|menu_button| menu_button.size().w.min(menu_button.size().h))
            .into_iter()
            .flat_map(|button_px| {
                output_scales
                    .iter()
                    .copied()
                    .map(move |scale| (button_px as f64 / scale).round() as i32)
            })
            .filter(|icon_size| *icon_size > 0);

        let mut icon_sizes = WANTED_ICON_SIZES.iter().copied().chain(menu_button_sizes).collect::<Vec<_>>();
        icon_sizes.sort_unstable();
        icon_sizes.dedup();

        self.core.replace_toplevel_icon_sizes(icon_sizes);
    }

    fn update_window_decorations_theme(&self, decoration_theme: &DecorationTheme) {
        for workspace in self.core.workspace_manager.workspaces() {
            for window in workspace.visible_windows() {
                if let Some(mut window_decorations) = window.decorations_mut() {
                    window_decorations.update(DecorationInput::Theme(decoration_theme.clone()));
                }
                #[cfg(feature = "xwayland")]
                self.x11_update_window_frame_extents(window);
            }
        }
    }

    pub(in crate::core) fn update_window_decorations_icon_theme(&self) {
        for workspace in self.core.workspace_manager.workspaces() {
            for window in workspace.visible_windows() {
                if let Some(mut window_decorations) = window.decorations_mut() {
                    window_decorations.update(DecorationInput::IconThemeReloaded);
                }
                #[cfg(feature = "xwayland")]
                self.x11_update_window_frame_extents(window);
            }
        }
    }

    pub(in crate::core) fn update_window_decorations_properties(&mut self) {
        for workspace in self.core.workspace_manager.workspaces() {
            for window in workspace.visible_windows() {
                if let Some(mut window_decorations) = window.decorations_mut() {
                    window_decorations.update(DecorationInput::ThemePropertiesReloaded);
                }
                #[cfg(feature = "xwayland")]
                self.x11_update_window_frame_extents(window);
            }
        }

        let outputs: Vec<_> = self.core.workspace_manager.outputs().cloned().collect();
        for output in &outputs {
            self.reapply_anchored_layouts_on_output(output);
        }
    }

    pub(in crate::core) fn update_window_decorations_font_options(&self) {
        for workspace in self.core.workspace_manager.workspaces() {
            for window in workspace.visible_windows() {
                if let Some(mut window_decorations) = window.decorations_mut() {
                    window_decorations.update(DecorationInput::FontOptions(self.core.decorations_resources.font_options().clone()));
                }
                #[cfg(feature = "xwayland")]
                self.x11_update_window_frame_extents(window);
            }
        }
    }

    pub fn refresh_and_flush_clients(&mut self) {
        profiling::scope!("refresh_and_flush_clients");
        self.core.workspace_manager.refresh_spaces();
        self.core.shell_state.popup_manager_mut().cleanup();
        let _ = self.core.grab_state.active_popup_grab_mut();
        self.refresh_pointer_focus();

        // Must stay after everything above that can mutate a workspace, and before the loop goes
        // back to sleep.
        if self.core.take_render_dirty() {
            self.schedule_render();
        }

        if let Err(err) = self.core.display_handle.flush_clients() {
            error!("Fatal error: Failed to flush Wayland clients: {err}");
            std::process::exit(1);
        }
    }

    pub fn shutdown(&mut self) {
        self.core.flush_session_store();
        self.core.is_running = false;
        self.core.compositor_ui_state.send_quit();
        self.core.stop_signal.stop();
        self.core.stop_signal.wakeup();

        if let Some(pid) = self.core.session_app_pid.take() {
            let _ = rustix::process::kill_process(pid, Signal::TERM);
        }
    }
}

impl<BackendData: Backend + 'static> Xfwl4Core<BackendData> {
    pub(in crate::core) fn next_window_id(&mut self) -> u32 {
        let id = self.window_id_counter;
        self.window_id_counter += 1;
        id
    }

    #[cfg(feature = "xwayland")]
    pub(in crate::core) fn is_running(&self) -> bool {
        self.is_running
    }

    pub fn register_subprocess_env<K: Into<OsString>, V: Into<OsString>>(&mut self, key: K, value: V) {
        self.subprocess_environment.insert(key.into(), value.into());
    }

    pub(crate) fn now(&self) -> Time<Monotonic> {
        self.clock.now()
    }

    pub(crate) fn now_input(&self) -> InputTime {
        InputTime::from_millis(self.clock.now().as_millis())
    }

    pub(in crate::core) fn render_dirty(&self) -> Rc<Cell<bool>> {
        Rc::clone(&self.render_dirty)
    }

    pub(in crate::core) fn take_render_dirty(&mut self) -> bool {
        self.render_dirty.replace(false)
    }

    pub(in crate::core) fn wake_event_loop(&self) {
        self.stop_signal.wakeup();
    }

    pub(in crate::core) fn update_laptop_lid_state(&mut self, state: LaptopLidState) {
        self.laptop_lid_state = Some(state);
    }

    pub(in crate::core) fn new_client_state_with_security_context(&self, security_context: SecurityContext) -> ClientState {
        ClientState::with_security_context(self.client_disconnect_tx.clone(), security_context)
    }

    pub(in crate::core) fn add_window_client(&mut self, window_client: WindowClient) -> bool {
        self.clients_with_windows.insert(window_client)
    }

    pub(in crate::core) fn remove_window_client(&mut self, window_client: WindowClient) {
        self.clients_with_windows.remove(&window_client);
    }

    pub(in crate::core) fn client_is_ui_process(&self, client: Option<Client>) -> bool {
        client.is_some_and(|client| client.get_data::<ClientState>().is_some_and(|state| state.is_ui))
    }

    pub(in crate::core) fn is_laptop_lid_open(&self) -> bool {
        self.laptop_lid_state.as_ref().is_some_and(|state| *state == LaptopLidState::Open)
    }

    pub(crate) fn register_source<S, F>(&self, source: S, mut callback: F) -> RegistrationToken
    where
        S: EventSource + 'static,
        F: FnMut(S::Event, &mut Xfwl4State<BackendData>) -> S::Ret + 'static,
    {
        self.loop_handle
            .insert_source(source, move |event, _, state| callback(event, state))
            .expect("Failed to register event source with event loop")
    }

    pub(crate) fn register_timer<F>(&self, timer: Timer, mut timer_fn: F) -> RegistrationToken
    where
        F: FnMut(&mut Xfwl4State<BackendData>) -> TimeoutAction + 'static,
    {
        self.loop_handle
            .insert_source(timer, move |_, _, state| timer_fn(state))
            .expect("Failed to register timer source with event loop")
    }

    pub(crate) fn unregister_source(&self, token: RegistrationToken) {
        self.loop_handle.remove(token);
    }
}

smithay::delegate_dispatch2!(@<BackendData: Backend + 'static> Xfwl4State<BackendData>);
