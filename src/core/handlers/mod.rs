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

use std::collections::HashSet;

use crate::{
    backend::Backend,
    core::{
        drawing::session_lock::SessionLockRenderSource,
        shell::{WindowElement, WindowState},
        state::{Xfwl4Core, Xfwl4State},
    },
    protocols::{
        foreign_toplevel_management::{
            ToplevelHandleData, ToplevelId,
            wlr_foreign_toplevel_management::WlrForeignToplevelHandler,
            xfce_foreign_toplevel_management::{
                IconSize, XfceForeignToplevelHandler, proto::xfce_foreign_toplevel_handle_v1::XfceForeignToplevelHandleV1,
            },
        },
        wlr_screencopy::WlrScreencopyState,
    },
};

use smithay::{
    input::{Seat, SeatState},
    output::Output,
    reexports::{
        wayland_protocols_wlr::foreign_toplevel::v1::server::zwlr_foreign_toplevel_handle_v1::ZwlrForeignToplevelHandleV1,
        wayland_server::{
            Client, Dispatch,
            backend::ClientId,
            protocol::{wl_output::WlOutput, wl_shm, wl_surface::WlSurface},
        },
    },
    utils::Rectangle,
    wayland::{
        commit_timing::CommitTimingManagerState,
        cursor_shape::CursorShapeManagerState,
        fifo::FifoManagerState,
        fractional_scale::FractionalScaleManagerState,
        idle_notify::IdleNotifierState,
        image_copy_capture::ImageCopyCaptureState,
        keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitState,
        output::OutputManagerState,
        presentation::PresentationState,
        selection::{
            data_device::DataDeviceState, ext_data_control::DataControlState as ExtDataControlState,
            primary_selection::PrimarySelectionState, wlr_data_control::DataControlState as WlrDataControlState,
        },
        shell::xdg::ToplevelSurface,
        shm::ShmState,
        single_pixel_buffer::SinglePixelBufferState,
        viewporter::ViewporterState,
        xdg_activation::XdgActivationState,
        xdg_foreign::{XdgForeignHandle, XdgForeignState},
        xdg_toplevel_icon::XdgToplevelIconManager,
    },
};

pub mod data_device;
mod decoration;
mod ext_idle_notify;
mod ext_session_lock;
mod foreign_toplevel;
mod fractional_scale;
mod image_capture_source;
mod image_copy_capture;
mod input;
mod output;
mod seat;
mod security_context;
mod shm;
mod wlr_screencopy;
mod wp_idle_inhibit;
mod xdg_activation;
mod xdg_foreign;
mod xdg_session_management;
mod xdg_toplevel_icon;
mod xfce_accessibility;
pub mod xfwl4_compositor_ui;

pub(super) use decoration::DecorationState;
pub(super) use ext_session_lock::ExtSessionLockState;
pub(crate) use foreign_toplevel::ForeignToplevelState;
pub(super) use image_capture_source::ExtImageCaptureSourceState;
pub(super) use xdg_session_management::{SessionState, ToplevelRestoreState};
pub(super) use xfce_accessibility::AccessibilityState;

#[derive(Default)]
pub struct ToplevelChangedInput {
    pub title: Option<String>,
    pub app_id: Option<String>,
    pub state: Option<WindowState>,
    pub outputs_added: Vec<Output>,
    pub outputs_removed: Vec<Output>,
    pub parent: Option<Option<ToplevelId>>,
    pub workspace_id: Option<Option<String>>,
    pub icon_name: Option<Option<String>>,
    pub icon_sizes: Option<Vec<IconSize>>,
}

pub struct ProtocolDelegates<BackendData: Backend + 'static> {
    accessibility_state: AccessibilityState<BackendData>,
    _commit_timing_manager_state: CommitTimingManagerState,
    _cursor_shape_manager_state: CursorShapeManagerState,
    data_device_state: DataDeviceState,
    decoration_state: DecorationState,
    ext_data_control_state: ExtDataControlState,
    ext_idle_notifier_state: IdleNotifierState<Xfwl4State<BackendData>>,
    ext_image_capture_source_state: ExtImageCaptureSourceState,
    ext_session_lock_state: ExtSessionLockState,
    _fifo_manager_state: FifoManagerState,
    foreign_toplevel_state: ForeignToplevelState<BackendData>,
    _fractional_scale_manager_state: FractionalScaleManagerState,
    idle_inhibit_surfaces: HashSet<WlSurface>,
    image_copy_capture_state: ImageCopyCaptureState,
    keyboard_shortcuts_inhibit_state: KeyboardShortcutsInhibitState,
    _output_manager_state: OutputManagerState,
    _presentation_state: PresentationState,
    primary_selection_state: PrimarySelectionState,
    seat_state: SeatState<Xfwl4State<BackendData>>,
    session_state: SessionState,
    shm_state: ShmState,
    _single_pixel_buffer_state: SinglePixelBufferState,
    _viewporter_state: ViewporterState,
    wlr_data_control_state: WlrDataControlState,
    wlr_screencopy_state: WlrScreencopyState,
    xdg_activation_state: XdgActivationState,
    xdg_foreign_state: XdgForeignState,
    xdg_toplevel_icon_manager: XdgToplevelIconManager,
}

impl<BackendData: Backend + 'static> ProtocolDelegates<BackendData> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        accessibility_state: AccessibilityState<BackendData>,
        commit_timing_manager_state: CommitTimingManagerState,
        cursor_shape_manager_state: CursorShapeManagerState,
        data_device_state: DataDeviceState,
        decoration_state: DecorationState,
        ext_data_control_state: ExtDataControlState,
        ext_idle_notifier_state: IdleNotifierState<Xfwl4State<BackendData>>,
        ext_image_capture_source_state: ExtImageCaptureSourceState,
        ext_session_lock_state: ExtSessionLockState,
        fifo_manager_state: FifoManagerState,
        foreign_toplevel_state: ForeignToplevelState<BackendData>,
        fractional_scale_manager_state: FractionalScaleManagerState,
        image_copy_capture_state: ImageCopyCaptureState,
        keyboard_shortcuts_inhibit_state: KeyboardShortcutsInhibitState,
        output_manager_state: OutputManagerState,
        presentation_state: PresentationState,
        primary_selection_state: PrimarySelectionState,
        seat_state: SeatState<Xfwl4State<BackendData>>,
        session_state: SessionState,
        shm_state: ShmState,
        single_pixel_buffer_state: SinglePixelBufferState,
        viewporter_state: ViewporterState,
        wlr_data_control_state: WlrDataControlState,
        wlr_screencopy_state: WlrScreencopyState,
        xdg_activation_state: XdgActivationState,
        xdg_foreign_state: XdgForeignState,
        xdg_toplevel_icon_manager: XdgToplevelIconManager,
    ) -> Self {
        Self {
            accessibility_state,
            _commit_timing_manager_state: commit_timing_manager_state,
            _cursor_shape_manager_state: cursor_shape_manager_state,
            data_device_state,
            decoration_state,
            ext_data_control_state,
            ext_idle_notifier_state,
            ext_image_capture_source_state,
            ext_session_lock_state,
            _fifo_manager_state: fifo_manager_state,
            foreign_toplevel_state,
            _fractional_scale_manager_state: fractional_scale_manager_state,
            idle_inhibit_surfaces: HashSet::new(),
            image_copy_capture_state,
            keyboard_shortcuts_inhibit_state,
            _output_manager_state: output_manager_state,
            _presentation_state: presentation_state,
            primary_selection_state,
            seat_state,
            session_state,
            shm_state,
            _single_pixel_buffer_state: single_pixel_buffer_state,
            _viewporter_state: viewporter_state,
            wlr_data_control_state,
            wlr_screencopy_state,
            xdg_activation_state,
            xdg_foreign_state,
            xdg_toplevel_icon_manager,
        }
    }

    #[inline]
    fn output_bound(&self, output: &Output, wl_output: &WlOutput) {
        self.foreign_toplevel_state.output_bound(output, wl_output);
    }

    #[inline]
    pub(super) fn output_locked(&mut self, output: &Output) {
        self.ext_session_lock_state.output_locked(output);
    }

    #[inline]
    pub(super) fn client_disconnected(&mut self, client_id: ClientId) -> bool {
        self.ext_session_lock_state.client_disconnected(client_id)
    }

    pub(in crate::core) fn export_toplevel(&mut self, toplevel: &ToplevelSurface) -> XdgForeignHandle {
        self.xdg_foreign_state.export_toplevel::<Xfwl4State<BackendData>>(toplevel)
    }

    #[inline]
    pub(super) fn session_lock_render_source_for_output(&mut self, output: &Output) -> Option<&mut SessionLockRenderSource> {
        self.ext_session_lock_state.lock_render_source_for_output_mut(output)
    }
}

impl<BackendData: Backend + 'static> Xfwl4Core<BackendData> {
    #[inline]
    pub(super) fn notify_activity(&mut self, seat: &Seat<Xfwl4State<BackendData>>) {
        self.protocol_delegates.ext_idle_notifier_state.notify_activity(seat);
    }

    #[inline]
    pub(super) fn session_lock_is_pending(&self) -> bool {
        self.protocol_delegates.ext_session_lock_state.is_lock_pending()
    }

    #[inline]
    pub(super) fn session_is_locked(&self) -> bool {
        self.protocol_delegates.ext_session_lock_state.is_locked()
    }

    #[inline]
    pub(super) fn is_session_lock_client(&self, client_id: &ClientId) -> bool {
        self.protocol_delegates.ext_session_lock_state.is_lock_client(client_id)
    }

    #[inline]
    pub(super) fn session_lock_wl_surface_for_output(&self, output: &Output) -> Option<&WlSurface> {
        self.protocol_delegates
            .ext_session_lock_state
            .lock_render_source_for_output(output)
            .and_then(|source| source.wl_surface())
    }

    pub(super) fn session_lock_invalidate_fallback_surfaces(&mut self) -> bool {
        self.protocol_delegates.ext_session_lock_state.invalidate_fallback_surfaces()
    }

    #[inline]
    pub(crate) fn update_shm_formats(&mut self, formats: impl IntoIterator<Item = wl_shm::Format>) {
        self.protocol_delegates.shm_state.update_formats(formats);
    }

    #[inline]
    pub fn replace_toplevel_icon_sizes<I: IntoIterator<Item = i32>>(&mut self, icon_sizes: I) {
        self.protocol_delegates.xdg_toplevel_icon_manager.replace_icon_sizes(icon_sizes);
    }

    #[inline]
    pub(super) fn toplevel_created<H>(&mut self, window: &WindowElement)
    where
        H: WlrForeignToplevelHandler
            + Dispatch<ZwlrForeignToplevelHandleV1, ToplevelHandleData>
            + XfceForeignToplevelHandler
            + Dispatch<XfceForeignToplevelHandleV1, ToplevelHandleData>,
    {
        let (workspace_id, outputs, surface_rect) =
            self.workspace_manager
                .workspace_for_window_mut(window)
                .map_or((None, Vec::new(), None), |workspace| {
                    workspace.refresh();
                    let id = workspace.id().to_owned();
                    let outputs = workspace.outputs_for_window(window);
                    let geometry = window.surface_geometry();
                    let surface_rect = workspace
                        .window_location(window)
                        .or_else(|| workspace.minimized_window_geometry(window).map(|geom| geom.loc))
                        .filter(|_| geometry.size.w > 0 && geometry.size.h > 0)
                        .map(|location| Rectangle::new(location + geometry.loc, geometry.size));
                    (Some(id), outputs, surface_rect)
                });

        let outputs = if let Some(rect) = surface_rect {
            outputs
                .into_iter()
                .filter(|output| {
                    self.workspace_manager
                        .output_geometry(output)
                        .is_some_and(|geom| geom.overlaps(rect))
                })
                .collect::<Vec<_>>()
        } else {
            outputs
        };
        let outputs = if outputs.is_empty() {
            self.workspace_manager.outputs().next().cloned().into_iter().collect()
        } else {
            outputs
        };

        self.protocol_delegates
            .foreign_toplevel_state
            .toplevel_created::<H>(window, outputs, workspace_id.map(|id| id.to_string()));
    }

    #[inline]
    pub(super) fn toplevel_changed(&mut self, window: &WindowElement, input: ToplevelChangedInput) {
        self.protocol_delegates
            .foreign_toplevel_state
            .toplevel_changed(window, self.workspace_manager.ext_workspace_state(), input);
    }

    pub(super) fn toplevel_id_for_window(&self, window: &WindowElement) -> Option<ToplevelId> {
        self.protocol_delegates.foreign_toplevel_state.wlr_id_for_window(window)
    }

    pub(super) fn toplevel_destroyed(&mut self, window: &WindowElement) {
        self.protocol_delegates.foreign_toplevel_state.toplevel_destroyed(window);
    }

    pub fn flush_client_workspace_events(&mut self, client: &Client) {
        self.protocol_delegates
            .foreign_toplevel_state
            .flush_client_workspace_events(self.workspace_manager.ext_workspace_state(), client);
    }

    #[inline]
    pub fn request_logout(&mut self) {
        self.protocol_delegates.session_state.request_logout();
    }
}
