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
    borrow::Cow,
    cell::{Cell, RefCell},
    collections::VecDeque,
    sync::MutexGuard,
    time::Duration,
};

use smithay::{
    backend::{
        input::{ButtonState, InputTime, TabletToolDescriptor},
        renderer::{
            ImportAll, ImportMem, Renderer, RendererSuper, Texture,
            element::{
                AsRenderElements, Kind,
                surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree},
                texture::TextureRenderElement,
            },
            gles::{GlesRenderer, GlesTexture, element::TextureShaderElement},
            utils::RendererSurfaceStateUserData,
        },
    },
    desktop::{
        PopupManager, Window, WindowSurface, WindowSurfaceType,
        space::{RenderZindex, SpaceElement},
        utils::OutputPresentationFeedback,
    },
    input::{
        Seat,
        pointer::{
            AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent, GesturePinchEndEvent,
            GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent, MotionEvent, PointerTarget,
            RelativeMotionEvent,
        },
        tablet::{
            Tablet,
            tool::{self as tablet_tool, TabletToolTarget},
        },
        touch::TouchTarget,
    },
    output::Output,
    reexports::{
        calloop::channel::Sender,
        wayland_protocols::{
            wp::presentation_time::server::wp_presentation_feedback,
            xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode,
        },
        wayland_server::{Resource, protocol::wl_surface::WlSurface},
    },
    utils::{IsAlive, Logical, Monotonic, Physical, Point, Rectangle, Scale, Serial, Size, Time, user_data::UserDataMap},
    wayland::{
        compositor::{self, SurfaceData as WlSurfaceData},
        dmabuf::DmabufFeedback,
        seat::WaylandFocus,
        shell::xdg::{SurfaceCachedState, XdgToplevelSurfaceData, dialog::ToplevelDialogHint},
    },
};

use super::ssd::{DecorationInput, DecorationRenderElement};
use crate::{
    backend::{AsGlesRenderer, Backend, FromGlesError},
    core::{
        config::{DoubleClickAction, Xfwl4Config},
        drawing::shadows::{ShadowCache, ShadowKey},
        focus::PointerFocusTarget,
        placement::FillMode,
        shell::{
            SurfaceData, TileMode, WindowCapabilities, WindowLayout, WindowProps, WindowPropsInner, WindowState, WorkspaceLocation,
            grabs::{ResizeEdge, ResizeState},
            xdg::{app_id_for_xdg_toplevel, window_title_for_xdg_toplevel},
        },
        state::Xfwl4State,
        util::BTN_LEFT,
        workspaces::{WindowOutputChangeEvent, WindowStackingLayer},
    },
};

const MAX_PARENT_DEPTH: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WindowElement(pub Window);

#[derive(Debug, Clone, Copy)]
pub struct SizeIncrementHints {
    pub base: Size<f64, Logical>,
    pub increment: Size<f64, Logical>,
}

impl Default for SizeIncrementHints {
    fn default() -> Self {
        Self {
            base: Size::from((0.0, 0.0)),
            increment: Size::from((1.0, 1.0)),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct WindowId(u32);

#[derive(Debug, Default, PartialEq, Eq)]
struct ActivatedState(Cell<bool>);
#[derive(Debug, Default, PartialEq, Eq)]
struct IsMoving(Cell<bool>);
#[derive(Debug, Default, PartialEq, Eq)]
struct IsResizing(Cell<bool>);
#[derive(Debug, PartialEq, Eq)]
struct UserOpacity(Cell<u8>);

#[derive(Debug, Default)]
struct ParentWindow(pub RefCell<Option<WindowElement>>);
#[derive(Debug, Default)]
struct ChildWindows(pub RefCell<Vec<WindowElement>>);

impl WindowElement {
    pub fn new(window: Window, id: u32, config: &Xfwl4Config) -> Self {
        let window = Self(window);
        let user_data = window.0.user_data();
        user_data.insert_if_missing(|| WindowId(id));
        user_data.insert_if_missing(ActivatedState::default);
        user_data.insert_if_missing(IsMoving::default);
        user_data.insert_if_missing(IsResizing::default);
        user_data.insert_if_missing(|| UserOpacity(Cell::new(u8::MAX)));
        user_data.insert_if_missing(|| config.clone());
        window
    }

    pub fn surface_under(
        &self,
        location: Point<f64, Logical>,
        window_type: WindowSurfaceType,
        scale: f64,
    ) -> Option<(PointerFocusTarget, Point<i32, Logical>)> {
        let decorations = self.decorations();

        if window_type.contains(WindowSurfaceType::TOPLEVEL)
            && let Some(window_decorations) = &decorations
            && window_decorations.point_is_in_decorations(location, scale)
        {
            Some((PointerFocusTarget::SSD(SSD(self.clone())), Point::default()))
        } else {
            let offset = if let Some(window_decorations) = decorations {
                window_decorations
                    .decorations_offset_physical()
                    .to_f64()
                    .to_logical(scale)
                    .to_i32_round()
            } else {
                Point::default()
            };

            let surface_under = self.0.surface_under(location - offset.to_f64(), window_type);
            let (under, loc) = match self.0.underlying_surface() {
                WindowSurface::Wayland(_) => surface_under.map(|(surface, loc)| (PointerFocusTarget::WlSurface(surface), loc)),
                #[cfg(feature = "xwayland")]
                WindowSurface::X11(s) => surface_under.map(|(_, loc)| (PointerFocusTarget::X11Surface(s.clone()), loc)),
            }?;
            Some((under, loc + offset))
        }
    }

    pub fn with_surfaces<F>(&self, processor: F)
    where
        F: FnMut(&WlSurface, &WlSurfaceData),
    {
        self.0.with_surfaces(processor);
    }

    pub fn send_frame<T, F>(&self, output: &Output, time: T, throttle: Option<Duration>, primary_scan_out_output: F)
    where
        T: Into<Duration>,
        F: FnMut(&WlSurface, &WlSurfaceData) -> Option<Output> + Copy,
    {
        self.0.send_frame(output, time, throttle, primary_scan_out_output)
    }

    pub fn send_dmabuf_feedback<'a, P, F>(&self, output: &Output, primary_scan_out_output: P, select_dmabuf_feedback: F)
    where
        P: FnMut(&WlSurface, &WlSurfaceData) -> Option<Output> + Copy,
        F: Fn(&WlSurface, &WlSurfaceData) -> &'a DmabufFeedback + Copy,
    {
        self.0.send_dmabuf_feedback(output, primary_scan_out_output, select_dmabuf_feedback)
    }

    pub fn take_presentation_feedback<F1, F2>(
        &self,
        output_feedback: &mut OutputPresentationFeedback,
        primary_scan_out_output: F1,
        presentation_feedback_flags: F2,
    ) where
        F1: FnMut(&WlSurface, &WlSurfaceData) -> Option<Output> + Copy,
        F2: FnMut(&WlSurface, &WlSurfaceData) -> wp_presentation_feedback::Kind + Copy,
    {
        self.0
            .take_presentation_feedback(output_feedback, primary_scan_out_output, presentation_feedback_flags)
    }

    pub fn window_id(&self) -> u32 {
        self.0
            .user_data()
            .get::<WindowId>()
            .expect("all windows need to be created with a window ID")
            .0
    }

    #[cfg(feature = "xwayland")]
    pub fn x11_client_id(&self) -> Option<&crate::core::shell::x11::X11ClientId> {
        self.0.user_data().get::<crate::core::shell::x11::X11ClientId>()
    }

    // Smithay's WindowFocus::same_client_as() is only about the *Wayland* client; for X11 windows,
    // they all share the same Wayland client (the XWayland server's connection).  Smithay needs
    // same_client_as() to work this way or many things break.  But sometimes we need to know the
    // difference.
    pub(in crate::core) fn same_client_as(&self, other: &WindowElement) -> bool {
        match (self.0.underlying_surface(), other.0.underlying_surface()) {
            (WindowSurface::Wayland(_), WindowSurface::Wayland(other_surface)) => self.0.same_client_as(&other_surface.wl_surface().id()),
            #[cfg(feature = "xwayland")]
            (WindowSurface::X11(_), WindowSurface::X11(_)) => {
                if let (Some(win_client_id), Some(other_client_id)) = (self.x11_client_id(), other.x11_client_id()) {
                    win_client_id == other_client_id
                } else {
                    false
                }
            }
            #[cfg(feature = "xwayland")]
            _ => false,
        }
    }

    // Wayland has nothing like WM_CLIENT_LEADER or the WM_HINTS window group, so the client
    // connection has to stand in for both.  That alone is too narrow, though: an application
    // launched twice gets two connections, so a shared app_id or a transient relationship counts
    // as the same application as well.
    pub(in crate::core) fn same_application_as(&self, other: &WindowElement) -> bool {
        self.same_client_as(other)
            || matches!(
                (self.app_id(), other.app_id()),
                (Some(app_id), Some(other_app_id)) if !app_id.is_empty() && app_id == other_app_id
            )
            || self.root_ancestor() == other.root_ancestor()
    }

    // A dialog that never declared a parent still belongs to its application rather than floating
    // free, so it is kept above that application's other windows.
    pub(in crate::core) fn is_group_transient(&self) -> bool {
        !self.has_parent()
            && (self.dialog()
                || self.modal()
                || match self.0.underlying_surface() {
                    WindowSurface::Wayland(_) => false,
                    #[cfg(feature = "xwayland")]
                    WindowSurface::X11(surface) => {
                        use smithay::xwayland::xwm::WmWindowType;

                        surface.window_type() == Some(WmWindowType::Utility)
                    }
                })
    }

    // Wayland has no window types, so a toplevel counts as an application's main window unless it
    // has a parent or carries the xdg-dialog hint.  X11 windows declare a type directly, and only
    // an explicit "normal" (or an absent type, which a parentless window is treated as) qualifies;
    // modality is carried separately from the type, so it has to be checked on its own.
    pub(in crate::core) fn is_main_window(&self) -> bool {
        !self.has_parent()
            && !self.dialog()
            && !self.modal()
            && match self.0.underlying_surface() {
                WindowSurface::Wayland(_) => true,
                #[cfg(feature = "xwayland")]
                WindowSurface::X11(surface) => {
                    use smithay::xwayland::xwm::WmWindowType;

                    surface.window_type().is_none_or(|window_type| window_type == WmWindowType::Normal)
                }
            }
    }

    #[cfg_attr(not(feature = "xwayland"), allow(unused))]
    pub(in crate::core) fn last_user_interaction(&self) -> Option<Time<Monotonic>> {
        self.props().last_user_interaction
    }

    pub fn props(&self) -> MutexGuard<'_, WindowPropsInner> {
        self.0.user_data().get_or_insert(WindowProps::default).0.lock().unwrap()
    }

    pub(in crate::core) fn stacking_layer(&self) -> WindowStackingLayer {
        self.z_index().try_into().unwrap_or(WindowStackingLayer::Normal)
    }

    pub(in crate::core) fn is_above_fullscreen(&self) -> bool {
        self.stacking_layer() >= WindowStackingLayer::Overlay
    }

    pub(in crate::core) fn is_system_ui(&self) -> bool {
        matches!(
            self.stacking_layer(),
            WindowStackingLayer::System | WindowStackingLayer::SystemDialog
        )
    }

    pub(in crate::core) fn active(&self) -> bool {
        self.0.user_data().get::<ActivatedState>().is_some_and(|s| s.0.get())
    }

    pub(in crate::core) fn is_override_redirect(&self) -> bool {
        match self.0.underlying_surface() {
            WindowSurface::Wayland(_) => false,
            #[cfg(feature = "xwayland")]
            WindowSurface::X11(surface) => surface.is_override_redirect(),
        }
    }

    pub(in crate::core) fn title(&self) -> Option<String> {
        match self.0.underlying_surface() {
            WindowSurface::Wayland(surface) => window_title_for_xdg_toplevel(surface),
            #[cfg(feature = "xwayland")]
            WindowSurface::X11(surface) => (!surface.title().is_empty()).then(|| surface.title()),
        }
    }

    pub(in crate::core) fn app_id(&self) -> Option<String> {
        match self.0.underlying_surface() {
            WindowSurface::Wayland(surface) => app_id_for_xdg_toplevel(surface),
            #[cfg(feature = "xwayland")]
            WindowSurface::X11(surface) => (!surface.class().is_empty()).then(|| surface.class()),
        }
    }

    pub(in crate::core) fn maximized(&self) -> bool {
        matches!(self.props().window_layout, WindowLayout::Maximized(_))
    }

    pub(in crate::core) fn maximized_with_fill(&self, fill_mode: FillMode) -> bool {
        matches!(self.props().window_layout, WindowLayout::Maximized(mode) if mode == fill_mode)
    }

    pub(in crate::core) fn maximized_mode(&self) -> Option<FillMode> {
        match self.props().window_layout {
            WindowLayout::Maximized(mode) => Some(mode),
            _ => None,
        }
    }

    pub fn minimized(&self) -> bool {
        self.props().is_minimized
    }

    // What may be done to this window *now*: the intrinsic limits (what the client permits, what
    // its size hints allow) masked by the states that make an action inapplicable.  A maximized
    // window still reports MAXIMIZE, since un-maximizing is the same capability.
    pub(in crate::core) fn capabilities(&self) -> WindowCapabilities {
        let (real_toplevel, regular_focusable) = match self.0.underlying_surface() {
            WindowSurface::Wayland(_) => (true, true),
            #[cfg(feature = "xwayland")]
            WindowSurface::X11(surface) => {
                use super::x11::{x11_is_real_toplevel, x11_is_regular_focusable};

                (x11_is_real_toplevel(surface), x11_is_regular_focusable(surface))
            }
        };

        let (min, max) = self.min_max_sizes();
        let minimized = self.minimized();
        // Nothing geometric applies to a window that is not on screen at a size of its own.
        let geometry_changeable = real_toplevel && !self.fullscreened() && !minimized;
        let resizable = geometry_changeable && (max == (0, 0).into() || min != max);
        let shadeable = self.has_decorations() && !minimized;
        // Minimizing is only meaningful for a window the user can get back to, which means one
        // with a taskbar entry of its own.  A dialog belonging to another window has none, and is
        // restored along with its parent anyway.
        let minimizable = !(self.has_parent() && (self.dialog() || self.modal()))
            && match self.0.underlying_surface() {
                WindowSurface::Wayland(_) => true,
                #[cfg(feature = "xwayland")]
                WindowSurface::X11(surface) => !surface.is_skip_taskbar(),
            };

        let mut capabilities = WindowCapabilities::CLOSE;
        capabilities.set(WindowCapabilities::FULLSCREEN, !minimized);
        capabilities.set(WindowCapabilities::ABOVE | WindowCapabilities::BELOW, regular_focusable);
        capabilities.set(
            WindowCapabilities::CHANGE_WORKSPACE | WindowCapabilities::PIN | WindowCapabilities::WINDOW_MENU,
            real_toplevel,
        );
        capabilities.set(WindowCapabilities::MOVE, geometry_changeable);
        capabilities.set(WindowCapabilities::MAXIMIZE, resizable);
        // A shaded window is drawn as its titlebar alone, so resizing it would change the size of
        // content nobody can see.
        capabilities.set(WindowCapabilities::RESIZE, resizable && !self.shaded());
        capabilities.set(WindowCapabilities::MINIMIZE, real_toplevel && minimizable);
        capabilities.set(WindowCapabilities::SHADE, shadeable);

        #[cfg(feature = "xwayland")]
        if let WindowSurface::X11(surface) = self.0.underlying_surface() {
            use super::x11::x11_motif_restrict_capabilities;

            capabilities = x11_motif_restrict_capabilities(surface, capabilities);
        }

        capabilities
    }

    // Motif's decorations hint says which parts to draw, which is independent of what the window
    // permits: an application may well allow minimizing while not wanting a minimize button.  A
    // button is never shown for something the functions hint disallows, though.
    pub(in crate::core) fn titlebar_buttons(&self) -> WindowCapabilities {
        #[cfg_attr(not(feature = "xwayland"), allow(unused_mut))]
        let mut buttons = self.capabilities();

        #[cfg(feature = "xwayland")]
        if let WindowSurface::X11(surface) = self.0.underlying_surface() {
            use super::x11::x11_motif_restrict_buttons;

            buttons = x11_motif_restrict_buttons(surface, buttons);
        }

        buttons
    }

    pub(in crate::core) fn wants_decorations(&self) -> bool {
        match self.0.underlying_surface() {
            WindowSurface::Wayland(surface) => compositor::with_states(surface.wl_surface(), |states| {
                states
                    .data_map
                    .get::<XdgToplevelSurfaceData>()
                    .and_then(|data| data.lock().unwrap().current_server_state().decoration_mode)
                    == Some(DecorationMode::ServerSide)
            }),

            #[cfg(feature = "xwayland")]
            WindowSurface::X11(surface) => super::x11::x11_motif_wants_decorations(surface),
        }
    }

    pub(in crate::core) fn update_user_opacity(&self, step_delta: i32) {
        const USER_OPACITY_MIN: u8 = 63;
        const USER_OPACITY_STEP_WIDTH: i32 = 22;

        let cur = self.0.user_data().get_or_insert(|| UserOpacity(Cell::new(u8::MAX)));
        let val = cur.0.get() as u16;
        let val = val.saturating_add_signed((step_delta * USER_OPACITY_STEP_WIDTH).clamp(i16::MIN as i32, i16::MAX as i32) as i16);
        cur.0.set(val.clamp(USER_OPACITY_MIN as u16, u8::MAX as u16) as u8);
    }

    pub fn shaded(&self) -> bool {
        self.props().is_shaded
    }

    pub fn pinned(&self) -> bool {
        self.props().workspace_loc == WorkspaceLocation::All
    }

    pub fn can_tile(&self) -> bool {
        self.capabilities().contains(WindowCapabilities::RESIZE) && !self.modal() && !self.dialog()
    }

    pub fn tile_mode(&self) -> Option<TileMode> {
        match self.props().window_layout {
            WindowLayout::Tiled(mode) => Some(mode),
            _ => None,
        }
    }

    pub fn current_layout(&self) -> WindowLayout {
        self.props().window_layout
    }

    pub fn always_on_top(&self) -> bool {
        self.z_index() == RenderZindex::Top as u8
    }

    pub fn always_on_bottom(&self) -> bool {
        self.z_index() == RenderZindex::Bottom as u8
    }

    pub fn normal_stacking(&self) -> bool {
        self.z_index() == RenderZindex::Shell as u8
    }

    pub fn dialog(&self) -> bool {
        match self.0.underlying_surface() {
            WindowSurface::Wayland(surface) => compositor::with_states(surface.wl_surface(), |states| {
                states
                    .data_map
                    .get::<XdgToplevelSurfaceData>()
                    .map(|role| {
                        matches!(
                            role.lock().unwrap().dialog_hint,
                            ToplevelDialogHint::Dialog | ToplevelDialogHint::Modal
                        )
                    })
                    .unwrap_or(false)
            }),

            #[cfg(feature = "xwayland")]
            WindowSurface::X11(surface) => {
                use smithay::xwayland::xwm::WmWindowType;
                surface.window_type().is_some_and(|ty| ty == WmWindowType::Dialog)
            }
        }
    }

    // A WM_HINTS input flag of false means the client either takes focus on its own or never wants
    // it; a modal window is focused regardless, since nothing else in its group can be.
    pub(in crate::core) fn accepts_focus(&self) -> bool {
        match self.0.underlying_surface() {
            WindowSurface::Wayland(_) => true,
            #[cfg(feature = "xwayland")]
            WindowSurface::X11(surface) => surface.hints().and_then(|hints| hints.input).unwrap_or(true) || self.modal(),
        }
    }

    pub fn modal(&self) -> bool {
        match self.0.underlying_surface() {
            WindowSurface::Wayland(surface) => compositor::with_states(surface.wl_surface(), |states| {
                states
                    .data_map
                    .get::<XdgToplevelSurfaceData>()
                    .map(|role| role.lock().unwrap().dialog_hint == ToplevelDialogHint::Modal)
                    .unwrap_or(false)
            }),

            #[cfg(feature = "xwayland")]
            WindowSurface::X11(surface) => {
                use super::x11::x11_motif_is_modal;

                surface.is_modal() || x11_motif_is_modal(surface)
            }
        }
    }

    pub fn fullscreened(&self) -> bool {
        self.props().is_fullscreened
    }

    pub fn min_max_sizes(&self) -> (Size<i32, Logical>, Size<i32, Logical>) {
        match self.0.underlying_surface() {
            WindowSurface::Wayland(surface) => compositor::with_states(surface.wl_surface(), |states| {
                let mut guard = states.cached_state.get::<SurfaceCachedState>();
                let data = guard.current();
                (data.min_size, data.max_size)
            }),

            #[cfg(feature = "xwayland")]
            WindowSurface::X11(surface) => surface
                .size_hints()
                .map(|size_hints| {
                    (
                        size_hints.min_size.unwrap_or((0, 0)).into(),
                        size_hints.max_size.unwrap_or((0, 0)).into(),
                    )
                })
                .unwrap_or_else(|| ((0, 0).into(), (0, 0).into())),
        }
    }

    pub fn size_increment_hints<BackendData: Backend + 'static>(&self, state: &Xfwl4State<BackendData>) -> SizeIncrementHints {
        match self.0.underlying_surface() {
            WindowSurface::Wayland(_) => {
                #[cfg(not(feature = "xwayland"))]
                let _ = state;
                SizeIncrementHints::default()
            }

            #[cfg(feature = "xwayland")]
            WindowSurface::X11(surface) => surface
                .size_hints()
                .and_then(|hints| {
                    let (inc_x, inc_y) = hints.size_increment.filter(|(w, h)| *w > 0 || *h > 0)?;
                    let (base_x, base_y) = hints.base_size.or(hints.min_size).unwrap_or((0, 0));
                    let scale = state.xwayland_client_scale(surface);
                    Some(SizeIncrementHints {
                        base: Size::from((base_x as f64 / scale, base_y as f64 / scale)),
                        increment: Size::from((inc_x.max(1) as f64 / scale, inc_y.max(1) as f64 / scale)),
                    })
                })
                .unwrap_or_default(),
        }
    }

    pub fn state(&self) -> WindowState {
        let mut state = WindowState::empty();

        if self.active() {
            state |= WindowState::ACTIVATED;
        }

        let props = self.props();
        if props.is_minimized {
            state |= WindowState::MINIMIZED;
        }
        if props.is_shaded {
            state |= WindowState::SHADED;
        }
        if props.workspace_loc == WorkspaceLocation::All {
            state |= WindowState::PINNED;
        }
        if props.urgent.demands_attention {
            state |= WindowState::DEMANDS_ATTENTION;
        }
        if props.is_fullscreened {
            state |= WindowState::FULLSCREEN;
        }
        state |= match props.pre_fullscreen_layout.unwrap_or(props.window_layout) {
            WindowLayout::Maximized(FillMode::Both) => WindowState::MAXIMIZED_FULL,
            WindowLayout::Maximized(FillMode::Vertical) => WindowState::MAXIMIZED_VERTICAL,
            WindowLayout::Maximized(FillMode::Horizontal) => WindowState::MAXIMIZED_HORIZONTAL,
            WindowLayout::Tiled(TileMode::Up) => WindowState::TILED_UP,
            WindowLayout::Tiled(TileMode::Down) => WindowState::TILED_DOWN,
            WindowLayout::Tiled(TileMode::Left) => WindowState::TILED_LEFT,
            WindowLayout::Tiled(TileMode::Right) => WindowState::TILED_RIGHT,
            WindowLayout::Tiled(TileMode::UpLeft) => WindowState::TILED_UP_LEFT,
            WindowLayout::Tiled(TileMode::UpRight) => WindowState::TILED_UP_RIGHT,
            WindowLayout::Tiled(TileMode::DownLeft) => WindowState::TILED_DOWN_LEFT,
            WindowLayout::Tiled(TileMode::DownRight) => WindowState::TILED_DOWN_RIGHT,
            WindowLayout::Normal => WindowState::empty(),
        };
        drop(props);

        state |= match self.stacking_layer() {
            WindowStackingLayer::AlwaysOnTop => WindowState::KEEP_ABOVE,
            WindowStackingLayer::AlwaysOnBottom => WindowState::KEEP_BELOW,
            _ => WindowState::empty(),
        };

        #[cfg(feature = "xwayland")]
        if let Some(x11_surface) = self.0.x11_surface() {
            if x11_surface.is_skip_taskbar() {
                state |= WindowState::SKIP_TASKBAR;
            }
            if x11_surface.is_skip_pager() {
                state |= WindowState::SKIP_PAGER;
            }
            if x11_surface.is_above() {
                state |= WindowState::KEEP_ABOVE;
            }
            if x11_surface.is_below() {
                state |= WindowState::KEEP_BELOW;
            }
        }

        state
    }

    pub fn set_moving_state(&self, is_moving: bool) {
        self.0.user_data().get_or_insert(IsMoving::default).0.set(is_moving);
    }

    pub fn moving(&self) -> bool {
        self.0.user_data().get::<IsMoving>().map(|v| v.0.get()).unwrap_or(false)
    }

    pub fn set_resizing_state(&self, is_resizing: bool) {
        self.0.user_data().get_or_insert(IsResizing::default).0.set(is_resizing);
    }

    pub fn resizing(&self) -> bool {
        self.0.user_data().get::<IsResizing>().map(|v| v.0.get()).unwrap_or(false)
    }

    pub fn set_parent(&self, parent: Option<WindowElement>) -> bool {
        let mut pw = self.0.user_data().get_or_insert(ParentWindow::default).0.borrow_mut();
        if pw.as_ref() != parent.as_ref() {
            *pw = parent;
            true
        } else {
            false
        }
    }

    pub fn parent(&self) -> Option<WindowElement> {
        self.0.user_data().get::<ParentWindow>().and_then(|pw| pw.0.borrow().clone())
    }

    pub fn has_parent(&self) -> bool {
        self.0
            .user_data()
            .get::<ParentWindow>()
            .map(|pw| pw.0.borrow().is_some())
            .unwrap_or(false)
    }

    // This window, then each parent in turn.  Depth-limited because X11 clients can form a
    // WM_TRANSIENT_FOR cycle; xdg-shell cannot, as smithay rejects a set_parent that would
    // introduce a loop.
    pub fn ancestry(&self) -> impl Iterator<Item = WindowElement> {
        std::iter::successors(Some(self.clone()), |window| window.parent()).take(MAX_PARENT_DEPTH)
    }

    pub fn root_ancestor(&self) -> WindowElement {
        self.ancestry().last().unwrap_or_else(|| self.clone())
    }

    pub fn add_child(&self, child: WindowElement) {
        self.0.user_data().get_or_insert(ChildWindows::default).0.borrow_mut().push(child);
    }

    pub fn remove_child(&self, child: &WindowElement) {
        if let Some(cw) = self.0.user_data().get::<ChildWindows>() {
            let mut list = cw.0.borrow_mut();
            if let Some(pos) = list.iter().position(|a_child| a_child == child) {
                list.remove(pos);
            }
        }
    }

    pub fn has_children(&self) -> bool {
        !self
            .0
            .user_data()
            .get::<ChildWindows>()
            .map(|cw| cw.0.borrow().is_empty())
            .unwrap_or(false)
    }

    pub fn children(&self) -> Vec<WindowElement> {
        self.0
            .user_data()
            .get::<ChildWindows>()
            .map(|cw| cw.0.borrow().clone())
            .unwrap_or_default()
    }

    // A modal window holds focus for its whole tree, not just for its own parent, so a sibling
    // dialog cannot take focus away from it either.  The deepest modal wins, so that a modal
    // stacked on top of another modal is the one that ends up focused.
    pub(in crate::core) fn modal_blocker(&self) -> Option<WindowElement> {
        let mut blocker = None;
        let mut queue = VecDeque::new();
        queue.push_back(self.root_ancestor());
        while let Some(window) = queue.pop_front() {
            if window.modal() && &window != self {
                blocker = Some(window.clone());
            }
            queue.extend(window.children());
        }
        blocker
    }

    pub fn has_modal_child(&self) -> bool {
        let mut queue = VecDeque::new();
        queue.extend(self.children());
        loop {
            if let Some(window) = queue.pop_front() {
                if window.modal() {
                    break true;
                }
                queue.extend(window.children());
            } else {
                break false;
            }
        }
    }

    pub fn handle_destroyed(&self) {
        let children = self.children();
        let parent = self.parent();

        for child in &children {
            child.set_parent(parent.clone());
        }

        if let Some(parent) = parent {
            for child in children {
                parent.add_child(child);
            }
        }
    }

    #[cfg(feature = "xwayland")]
    #[inline]
    pub fn is_x11(&self) -> bool {
        self.0.is_x11()
    }

    #[inline]
    pub fn is_wayland(&self) -> bool {
        self.0.is_wayland()
    }

    #[inline]
    pub fn wl_surface(&self) -> Option<Cow<'_, WlSurface>> {
        self.0.wl_surface()
    }

    #[inline]
    pub fn user_data(&self) -> &UserDataMap {
        self.0.user_data()
    }

    pub fn is_x11_popup_like(&self) -> bool {
        match self.0.underlying_surface() {
            WindowSurface::Wayland(_) => false,
            #[cfg(feature = "xwayland")]
            WindowSurface::X11(surface) => {
                use smithay::xwayland::xwm::WmWindowType;
                surface.window_type().is_some_and(|ty| {
                    matches!(
                        ty,
                        WmWindowType::Menu
                            | WmWindowType::PopupMenu
                            | WmWindowType::DropdownMenu
                            | WmWindowType::Tooltip
                            | WmWindowType::Combo
                    )
                })
            }
        }
    }

    /// Abandons an in-flight resize the client has not finished applying, so that a window the
    /// compositor is about to place itself is not dragged back to where the resize left it.
    pub(in crate::core) fn clear_resize_state(&self) {
        if let Some(wl_surface) = self.wl_surface() {
            compositor::with_states(&wl_surface, |states| {
                if let Some(data) = states.data_map.get::<RefCell<SurfaceData>>() {
                    data.borrow_mut().resize_state = ResizeState::NotResizing;
                }
            });
        }
    }

    /// Adjusts a window's location so the edge being dragged stays anchored during an in-flight
    /// top or left resize.
    ///
    /// The client's committed size and the window's location in the workspace only agree again
    /// once the commit handler has relocated the window; until then the anchored edge would
    /// visibly drift by the difference between the two sizes.
    pub(in crate::core) fn anchor_location_for_resize(&self, location: Point<i32, Logical>) -> Point<i32, Logical> {
        let resize_data = self
            .wl_surface()
            .and_then(|wl_surface| {
                compositor::with_states(&wl_surface, |states| {
                    states
                        .data_map
                        .get::<RefCell<SurfaceData>>()
                        .and_then(|data| match data.borrow().resize_state {
                            ResizeState::Resizing(resize_data) | ResizeState::WaitingForCommit(resize_data, _) => Some(resize_data),
                            ResizeState::NotResizing => None,
                        })
                })
            })
            .filter(|resize_data| resize_data.edges.intersects(ResizeEdge::TOP_LEFT));

        match resize_data {
            Some(resize_data) => {
                let decorations_offset = self
                    .decorations()
                    .map(|decorations| decorations.decorations_offset())
                    .unwrap_or_default();
                let content_size = SpaceElement::geometry(&self.0).size;

                let x = if resize_data.edges.intersects(ResizeEdge::LEFT) {
                    resize_data.initial_window_location.x + (resize_data.initial_window_size.w - content_size.w) - decorations_offset.x
                } else {
                    location.x
                };
                let y = if resize_data.edges.intersects(ResizeEdge::TOP) {
                    resize_data.initial_window_location.y + (resize_data.initial_window_size.h - content_size.h) - decorations_offset.y
                } else {
                    location.y
                };

                Point::from((x, y))
            }
            None => location,
        }
    }

    /// Render this window's nested wayland popups (and their popup-shadow elements), front-to-back
    /// (first element = topmost). `location` is the window's render origin in physical coords —
    /// the same value passed to `<WindowElement as AsRenderElements<R>>::render_elements` (i.e.
    /// the SSD top-left for SSD windows, or the surface top-left for CSD). The method internally
    /// shifts past the decoration offset when SSDs are present.
    ///
    /// X11 windows have no nested wayland popups (popup-type X11 windows are independent
    /// toplevels managed elsewhere), so this returns an empty vec for them.
    pub fn popup_render_elements<R, C>(&self, renderer: &mut R, location: Point<i32, Physical>, scale: Scale<f64>, alpha: f32) -> Vec<C>
    where
        R: Renderer + ImportAll + ImportMem + AsGlesRenderer,
        R::TextureId: Clone + Texture + 'static,
        <R as RendererSuper>::Error: FromGlesError,
        C: From<WindowRenderElement<R>>,
    {
        match self.0.underlying_surface() {
            WindowSurface::Wayland(s) => {
                let surface = s.wl_surface().clone();
                let config = self.0.user_data().get::<Xfwl4Config>();
                let popup_opacity = config.map(|config| config.popup_opacity()).unwrap_or(100);
                let popup_alpha = alpha * (popup_opacity as f32 / 100.).clamp(0., 1.);

                let mut surface_location = location;
                if let Some(window_decorations) = self.decorations() {
                    surface_location += window_decorations.decorations_offset().to_f64().to_physical(scale).to_i32_round();
                }

                PopupManager::popups_for_surface(&surface)
                    .flat_map(|(popup, popup_offset)| {
                        let offset = (self.0.geometry().loc + popup_offset - popup.geometry().loc).to_physical_precise_round(scale);
                        let popup_location = surface_location + offset;

                        let popup_elements: Vec<WindowRenderElement<R>> = render_elements_from_surface_tree(
                            renderer,
                            popup.wl_surface(),
                            popup_location,
                            scale,
                            popup_alpha,
                            Kind::Unspecified,
                        );

                        let surface_size = compositor::with_states(popup.wl_surface(), |states| {
                            states
                                .data_map
                                .get::<RendererSurfaceStateUserData>()
                                .and_then(|state| state.lock().ok().and_then(|state| state.surface_size()))
                        });
                        let geometry = popup.geometry();

                        // If a client insets its popup's window geometry by a wide margin, it's
                        // likely that it is drawing it's own drop shadow, so we shouldn't draw one
                        // ourselves.
                        let client_draws_shadow = match surface_size {
                            Some(size) => {
                                const CLIENT_SHADOW_INSET_THRESHOLD: i32 = 10;

                                !geometry.is_empty()
                                    && geometry.loc.x >= CLIENT_SHADOW_INSET_THRESHOLD
                                    && geometry.loc.y >= CLIENT_SHADOW_INSET_THRESHOLD
                                    && size.w - geometry.loc.x - geometry.size.w >= CLIENT_SHADOW_INSET_THRESHOLD
                                    && size.h - geometry.loc.y - geometry.size.h >= CLIENT_SHADOW_INSET_THRESHOLD
                            }
                            None => false,
                        };

                        let shadow_key = config
                            .filter(|config| config.show_popup_shadow() && !client_draws_shadow)
                            .and_then(|config| {
                                let geom_size = if geometry.is_empty() { surface_size? } else { geometry.size };
                                let frame_size = geom_size.to_f64().to_physical(scale).to_i32_round();
                                Some((ShadowKey::for_undecorated(config), frame_size))
                            });

                        let shadow_location = popup_location + popup.geometry().loc.to_f64().to_physical(scale).to_i32_round();
                        let shadow_elem = shadow_key.and_then(|(key, frame_size)| {
                            compositor::with_states(popup.wl_surface(), |states| {
                                let cache = states.data_map.get_or_insert(ShadowCache::new);
                                cache.render_element(
                                    key,
                                    renderer.gles_renderer_mut(),
                                    shadow_location.to_f64(),
                                    scale,
                                    popup_alpha,
                                    frame_size,
                                )
                            })
                        });

                        popup_elements
                            .into_iter()
                            .chain(shadow_elem.map(WindowRenderElement::Shadow))
                            .collect::<Vec<_>>()
                    })
                    .map(C::from)
                    .collect()
            }
            #[cfg(feature = "xwayland")]
            WindowSurface::X11(_) => Vec::new(),
        }
    }

    fn surface_bbox(&self) -> Rectangle<i32, Logical> {
        let mut bbox = SpaceElement::bbox(&self.0);
        bbox.loc += self.decorations_offset();
        bbox
    }

    pub(in crate::core) fn surface_geometry(&self) -> Rectangle<i32, Logical> {
        let geometry = SpaceElement::geometry(&self.0);
        match self.0.underlying_surface() {
            WindowSurface::Wayland(_) => Rectangle::new(geometry.loc + self.decorations_offset(), geometry.size),
            #[cfg(feature = "xwayland")]
            WindowSurface::X11(_) => Rectangle::new(self.decorations_offset(), geometry.size),
        }
    }
}

impl IsAlive for WindowElement {
    #[inline]
    fn alive(&self) -> bool {
        self.0.alive()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SSD(pub WindowElement);

impl IsAlive for SSD {
    #[inline]
    fn alive(&self) -> bool {
        self.0.alive()
    }
}

impl WaylandFocus for SSD {
    #[inline]
    fn wl_surface(&self) -> Option<Cow<'_, WlSurface>> {
        self.0.wl_surface()
    }
}

impl<BackendData: Backend> PointerTarget<Xfwl4State<BackendData>> for SSD {
    fn enter(&self, seat: &Seat<Xfwl4State<BackendData>>, data: &mut Xfwl4State<BackendData>, event: &MotionEvent) {
        if let Some(mut window_decorations) = self.0.decorations_mut() {
            window_decorations.pointer_motion(seat, data, &self.0, event.location);
        }
    }
    fn motion(&self, seat: &Seat<Xfwl4State<BackendData>>, data: &mut Xfwl4State<BackendData>, event: &MotionEvent) {
        if let Some(mut window_decorations) = self.0.decorations_mut() {
            window_decorations.pointer_motion(seat, data, &self.0, event.location);
        }
    }
    fn relative_motion(&self, _seat: &Seat<Xfwl4State<BackendData>>, _data: &mut Xfwl4State<BackendData>, _event: &RelativeMotionEvent) {}
    fn button(&self, seat: &Seat<Xfwl4State<BackendData>>, data: &mut Xfwl4State<BackendData>, event: &ButtonEvent) {
        if let Some(mut window_decorations) = self.0.decorations_mut() {
            if event.state == ButtonState::Pressed {
                window_decorations.button_press(seat, data, &self.0, event.button, event.serial);
            } else if event.state == ButtonState::Released {
                window_decorations.button_release(seat, data, &self.0, event.button, event.serial, event.time);
            }
        }
    }
    fn axis(&self, seat: &Seat<Xfwl4State<BackendData>>, data: &mut Xfwl4State<BackendData>, frame: AxisFrame) {
        if let Some(mut window_decorations) = self.0.decorations_mut() {
            window_decorations.pointer_axis(seat, data, &self.0, frame.time, frame.axis);
        }
    }
    fn frame(&self, _seat: &Seat<Xfwl4State<BackendData>>, _data: &mut Xfwl4State<BackendData>) {}
    fn leave(&self, _seat: &Seat<Xfwl4State<BackendData>>, data: &mut Xfwl4State<BackendData>, _serial: Serial, _time: InputTime) {
        if let Some(mut window_decorations) = self.0.decorations_mut() {
            window_decorations.pointer_leave(data);
        }
    }
    fn gesture_swipe_begin(
        &self,
        _seat: &Seat<Xfwl4State<BackendData>>,
        _data: &mut Xfwl4State<BackendData>,
        _event: &GestureSwipeBeginEvent,
    ) {
    }
    fn gesture_swipe_update(
        &self,
        _seat: &Seat<Xfwl4State<BackendData>>,
        _data: &mut Xfwl4State<BackendData>,
        _event: &GestureSwipeUpdateEvent,
    ) {
    }
    fn gesture_swipe_end(&self, _seat: &Seat<Xfwl4State<BackendData>>, _data: &mut Xfwl4State<BackendData>, _event: &GestureSwipeEndEvent) {
    }
    fn gesture_pinch_begin(
        &self,
        _seat: &Seat<Xfwl4State<BackendData>>,
        _data: &mut Xfwl4State<BackendData>,
        _event: &GesturePinchBeginEvent,
    ) {
    }
    fn gesture_pinch_update(
        &self,
        _seat: &Seat<Xfwl4State<BackendData>>,
        _data: &mut Xfwl4State<BackendData>,
        _event: &GesturePinchUpdateEvent,
    ) {
    }
    fn gesture_pinch_end(&self, _seat: &Seat<Xfwl4State<BackendData>>, _data: &mut Xfwl4State<BackendData>, _event: &GesturePinchEndEvent) {
    }
    fn gesture_hold_begin(
        &self,
        _seat: &Seat<Xfwl4State<BackendData>>,
        _data: &mut Xfwl4State<BackendData>,
        _event: &GestureHoldBeginEvent,
    ) {
    }
    fn gesture_hold_end(&self, _seat: &Seat<Xfwl4State<BackendData>>, _data: &mut Xfwl4State<BackendData>, _event: &GestureHoldEndEvent) {}
}

impl<BackendData: Backend> TouchTarget<Xfwl4State<BackendData>> for SSD {
    fn down(&self, seat: &Seat<Xfwl4State<BackendData>>, data: &mut Xfwl4State<BackendData>, event: &smithay::input::touch::DownEvent) {
        if let Some(mut window_decorations) = self.0.decorations_mut() {
            window_decorations.pointer_motion(seat, data, &self.0, event.location);
            // TODO: pick button based on number of fingers?
            window_decorations.touch_down(seat, data, &self.0, BTN_LEFT, event.serial);
        }
    }

    fn up(&self, seat: &Seat<Xfwl4State<BackendData>>, data: &mut Xfwl4State<BackendData>, event: &smithay::input::touch::UpEvent) {
        if let Some(mut window_decorations) = self.0.decorations_mut() {
            // TODO: pick button based on number of fingers?
            window_decorations.button_release(seat, data, &self.0, BTN_LEFT, event.serial, event.time);
        }
    }

    fn motion(&self, seat: &Seat<Xfwl4State<BackendData>>, data: &mut Xfwl4State<BackendData>, event: &smithay::input::touch::MotionEvent) {
        if let Some(mut window_decorations) = self.0.decorations_mut() {
            window_decorations.pointer_motion(seat, data, &self.0, event.location);
        }
    }

    fn frame(
        &self,
        _seat: &Seat<Xfwl4State<BackendData>>,
        _data: &mut Xfwl4State<BackendData>,
        _marker: smithay::input::touch::FrameMarker,
    ) {
    }

    fn cancel(
        &self,
        _seat: &Seat<Xfwl4State<BackendData>>,
        _data: &mut Xfwl4State<BackendData>,
        _marker: smithay::input::touch::FrameMarker,
    ) {
    }

    fn shape(
        &self,
        _seat: &Seat<Xfwl4State<BackendData>>,
        _data: &mut Xfwl4State<BackendData>,
        _event: &smithay::input::touch::ShapeEvent,
    ) {
    }

    fn orientation(
        &self,
        _seat: &Seat<Xfwl4State<BackendData>>,
        _data: &mut Xfwl4State<BackendData>,
        _event: &smithay::input::touch::OrientationEvent,
    ) {
    }

    fn last_frame(
        &self,
        _seat: &Seat<Xfwl4State<BackendData>>,
        _data: &mut Xfwl4State<BackendData>,
    ) -> Option<smithay::input::touch::FrameMarker> {
        None
    }
}

impl<BackendData: Backend> TabletToolTarget<Xfwl4State<BackendData>> for SSD {
    fn proximity_in(
        &self,
        _seat: &Seat<Xfwl4State<BackendData>>,
        _data: &mut Xfwl4State<BackendData>,
        _tool_descriptor: &TabletToolDescriptor,
        _tablet: &Tablet,
        _serial: Serial,
    ) {
    }

    fn proximity_out(
        &self,
        _seat: &Seat<Xfwl4State<BackendData>>,
        _data: &mut Xfwl4State<BackendData>,
        _tool_descriptor: &TabletToolDescriptor,
    ) {
        // The pointer does not leave with the tool, so the decoration state it tracks is still
        // live and must not be torn down here.
    }

    fn down(
        &self,
        seat: &Seat<Xfwl4State<BackendData>>,
        data: &mut Xfwl4State<BackendData>,
        _tool_descriptor: &TabletToolDescriptor,
        event: &tablet_tool::DownEvent,
    ) {
        if let Some(mut window_decorations) = self.0.decorations_mut() {
            window_decorations.button_press(seat, data, &self.0, BTN_LEFT, event.serial);
        }
    }

    fn up(
        &self,
        seat: &Seat<Xfwl4State<BackendData>>,
        data: &mut Xfwl4State<BackendData>,
        _tool_descriptor: &TabletToolDescriptor,
        event: &tablet_tool::UpEvent,
    ) {
        if let Some(mut window_decorations) = self.0.decorations_mut() {
            window_decorations.button_release(seat, data, &self.0, BTN_LEFT, event.serial, event.time);
        }
    }

    fn motion(
        &self,
        _seat: &Seat<Xfwl4State<BackendData>>,
        _data: &mut Xfwl4State<BackendData>,
        _tool_descriptor: &TabletToolDescriptor,
        _event: &tablet_tool::MotionEvent,
    ) {
        // Tablet motion warps the pointer to the tool's position and dispatches to the same target
        // first, so the decorations' hover state, cursor, and last-known location are already up to
        // date by the time this runs.  Handling it again here would only repeat the hit test, and
        // would do so even while a pointer grab has taken the pointer's focus elsewhere.
    }

    fn axis(
        &self,
        _seat: &Seat<Xfwl4State<BackendData>>,
        _data: &mut Xfwl4State<BackendData>,
        _tool_descriptor: &TabletToolDescriptor,
        _frame: tablet_tool::AxisFrame,
    ) {
    }

    fn button(
        &self,
        seat: &Seat<Xfwl4State<BackendData>>,
        data: &mut Xfwl4State<BackendData>,
        _tool_descriptor: &TabletToolDescriptor,
        event: &tablet_tool::ButtonEvent,
    ) {
        if let Some(mut window_decorations) = self.0.decorations_mut() {
            if event.state == ButtonState::Pressed {
                window_decorations.button_press(seat, data, &self.0, event.button, event.serial);
            } else {
                window_decorations.button_release(seat, data, &self.0, event.button, event.serial, event.time);
            }
        }
    }

    fn frame(
        &self,
        _seat: &Seat<Xfwl4State<BackendData>>,
        _data: &mut Xfwl4State<BackendData>,
        _tool_descriptor: &TabletToolDescriptor,
        _time: InputTime,
    ) {
    }
}

impl SpaceElement for WindowElement {
    fn geometry(&self) -> Rectangle<i32, Logical> {
        let mut geo = SpaceElement::geometry(&self.0);

        if let Some(decorations) = self.decorations() {
            let e = decorations.decorations_extents();
            geo.size.w += e.left + e.right;
            geo.size.h += e.top + e.bottom;
        }

        geo
    }

    fn bbox(&self) -> Rectangle<i32, Logical> {
        let mut bbox = SpaceElement::bbox(&self.0);
        if let Some(decorations) = self.decorations() {
            let e = decorations.max_decorations_extents();
            bbox.size.w += e.left + e.right;
            bbox.size.h += e.top + e.bottom;
            let shadow = decorations.max_shadow_extents();
            bbox.loc.x -= shadow.left;
            bbox.loc.y -= shadow.top;
            bbox.size.w += shadow.left + shadow.right;
            bbox.size.h += shadow.top + shadow.bottom;
        }
        bbox
    }
    fn is_in_input_region(&self, point: &Point<f64, Logical>) -> bool {
        if let Some(decorations) = self.decorations() {
            let offset = decorations.decorations_offset();
            decorations.point_is_in_any_decorations(*point)
                || SpaceElement::is_in_input_region(&self.0, &(*point - Point::from((offset.x as f64, offset.y as f64))))
        } else {
            SpaceElement::is_in_input_region(&self.0, point)
        }
    }
    fn z_index(&self) -> u8 {
        SpaceElement::z_index(&self.0)
    }

    fn set_activate(&self, activated: bool) {
        SpaceElement::set_activate(&self.0, activated);
        if let Some(state) = self.0.user_data().get::<ActivatedState>() {
            state.0.set(activated);
        }
        if let Some(mut window_decorations) = self.decorations_mut() {
            window_decorations.update(DecorationInput::Active(activated));
        }
    }
    fn output_enter(&self, output: &Output, overlap: Rectangle<i32, Logical>) {
        let outer_bbox = self.bbox();
        let output_rect = Rectangle::new(overlap.loc + outer_bbox.loc, overlap.size);
        let surface_bbox = self.surface_bbox();

        if let Some(surface_overlap) = output_rect.intersection(surface_bbox) {
            let inner_overlap = Rectangle::new(surface_overlap.loc - surface_bbox.loc, surface_overlap.size);
            SpaceElement::output_enter(&self.0, output, inner_overlap);
        } else {
            SpaceElement::output_leave(&self.0, output);
        }

        let message = if output_rect.intersection(self.surface_geometry()).is_some() {
            WindowOutputChangeEvent::Added {
                window: self.clone(),
                outputs: vec![output.clone()],
            }
        } else {
            WindowOutputChangeEvent::Removed {
                window: self.clone(),
                outputs: vec![output.clone()],
            }
        };

        if let Some(tx) = self.0.user_data().get::<Sender<WindowOutputChangeEvent>>() {
            let _ = tx.send(message);
        }
    }
    fn output_leave(&self, output: &Output) {
        SpaceElement::output_leave(&self.0, output);
        if let Some(tx) = self.0.user_data().get::<Sender<WindowOutputChangeEvent>>() {
            let _ = tx.send(WindowOutputChangeEvent::Removed {
                window: self.clone(),
                outputs: vec![output.clone()],
            });
        }
    }
    #[profiling::function]
    fn refresh(&self) {
        SpaceElement::refresh(&self.0);
    }
}

// I'd like to write this:
//
//render_elements! {
//    pub WindowRenderElement<R> where R: ImportAll + ImportMem;
//    Window=WaylandSurfaceRenderElement<R>,
//    Decoration=DecorationRenderElement as <GlesRenderer>,
//}
//
// ... but there are several bugs in render_elements! that makes this syntax not work, even though
// it seems like it should be supported.  The macro is a bit beyond my understanding, but I might
// have the LLM take a crack at fixing it at some point, assuming it can fix it without breaking
// other uses.  For now I'll have to define the enum and the impls manually (the latter of which
// I've put in element_impls.rs in order to avoid clutter).
pub enum WindowRenderElement<R: Renderer> {
    Window(WaylandSurfaceRenderElement<R>),
    Decoration(DecorationRenderElement),
    Shadow(TextureShaderElement),
    Wireframe(TextureRenderElement<GlesTexture>),
}

impl<R: Renderer> std::fmt::Debug for WindowRenderElement<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WindowRenderElement::Window(arg0) => f.debug_tuple("Window").field(arg0).finish(),
            WindowRenderElement::Decoration(arg0) => f.debug_tuple("Decoration").field(arg0).finish(),
            WindowRenderElement::Shadow(arg0) => f.debug_tuple("Shadow").field(arg0).finish(),
            WindowRenderElement::Wireframe(arg0) => f.debug_tuple("Wireframe").field(arg0).finish(),
        }
    }
}

impl<R> AsRenderElements<R> for WindowElement
where
    R: Renderer + ImportAll + ImportMem + AsGlesRenderer,
    R::TextureId: Clone + Texture + 'static,
    <R as RendererSuper>::Error: FromGlesError,
{
    type RenderElement = WindowRenderElement<R>;

    fn render_elements<C: From<Self::RenderElement>>(
        &self,
        renderer: &mut R,
        mut location: Point<i32, Physical>,
        scale: Scale<f64>,
        alpha: f32,
    ) -> Vec<C> {
        fn window_render_elements<R>(
            window: &Window,
            renderer: &mut R,
            location: Point<i32, Physical>,
            scale: Scale<f64>,
            window_alpha: f32,
            popup_alpha: f32,
        ) -> Vec<WindowRenderElement<R>>
        where
            R: Renderer + ImportAll + ImportMem + AsGlesRenderer,
            R::TextureId: Clone + Texture + 'static,
            <R as RendererSuper>::Error: FromGlesError,
        {
            #[cfg(not(feature = "xwayland"))]
            let _ = popup_alpha;

            match window.underlying_surface() {
                WindowSurface::Wayland(s) => render_elements_from_surface_tree::<_, WindowRenderElement<R>>(
                    renderer,
                    s.wl_surface(),
                    location,
                    scale,
                    window_alpha,
                    Kind::Unspecified,
                ),
                #[cfg(feature = "xwayland")]
                WindowSurface::X11(s) => {
                    use smithay::xwayland::xwm::WmWindowType;

                    let (is_dock, is_popup) = s
                        .window_type()
                        .map(|window_type| {
                            (
                                window_type == WmWindowType::Dock,
                                matches!(
                                    window_type,
                                    WmWindowType::Menu
                                        | WmWindowType::PopupMenu
                                        | WmWindowType::DropdownMenu
                                        | WmWindowType::Tooltip
                                        | WmWindowType::Combo
                                ),
                            )
                        })
                        .unwrap_or((false, false));
                    let alpha = if is_popup { popup_alpha } else { window_alpha };

                    let x11_elements =
                        AsRenderElements::<R>::render_elements::<WindowRenderElement<R>>(s, renderer, location, scale, alpha);

                    let shadow_key = window
                        .user_data()
                        .get::<Xfwl4Config>()
                        .filter(|config| (is_popup && config.show_popup_shadow()) || (is_dock && config.show_dock_shadow()))
                        .map(|config| {
                            let frame_size = s.geometry().size.to_f64().to_physical(scale).to_i32_round();
                            (ShadowKey::for_undecorated(config), frame_size)
                        });

                    let shadow_elem = shadow_key.and_then(|(key, frame_size)| {
                        let cache = s.user_data().get_or_insert(ShadowCache::new);
                        cache.render_element(key, renderer.gles_renderer_mut(), location.to_f64(), scale, alpha, frame_size)
                    });

                    x11_elements
                        .into_iter()
                        .chain(shadow_elem.map(WindowRenderElement::Shadow))
                        .collect()
                }
            }
        }

        profiling::scope!("WindowElement::render_elements");
        let window_bbox = SpaceElement::bbox(&self.0);
        let opacity_locked = self.props().is_opacity_locked;

        let config = self.0.user_data().get::<Xfwl4Config>();

        let alpha_modifier = if opacity_locked {
            100
        } else if self.moving() {
            config.map(|config| config.move_opacity()).unwrap_or(100)
        } else if self.resizing() {
            config.map(|config| config.resize_opacity()).unwrap_or(100)
        } else if !self.active() {
            config.map(|config| config.inactive_opacity()).unwrap_or(100)
        } else {
            100
        };

        let user_opacity = if opacity_locked {
            255
        } else {
            self.user_data().get::<UserOpacity>().map(|o| o.0.get()).unwrap_or(u8::MAX)
        };
        let window_alpha = alpha * (alpha_modifier as f32 / 100.).clamp(0., 1.) * (user_opacity as f32 / 256.).clamp(0., 1.);

        let popup_opacity = config.map(|config| config.popup_opacity()).unwrap_or(100);
        let popup_alpha = alpha * (popup_opacity as f32 / 100.).clamp(0., 1.);

        let window_geo = SpaceElement::geometry(&self.0);

        if let Some(mut window_decorations) = self.decorations_mut()
            && !window_bbox.is_empty()
        {
            // For SSD Wayland, `window_geo.size` comes from xdg's set_window_geometry,
            // which tracks the committed buffer.  For SSD X11, smithay's inner geometry
            // reflects `state.geometry` (our latest configure), not the committed buffer
            // size.  The SSD frame's rendered size needs to reference the committed size
            // (not the latest configure) for X11 -- otherwise the frame and content
            // disagree during the commit lag.
            let decorated_size = {
                #[cfg_attr(not(feature = "xwayland"), allow(unused_mut))]
                let mut size = window_geo.size;

                #[cfg(feature = "xwayland")]
                if self.0.is_x11()
                    && let Some(wl_surface) = self.wl_surface()
                    && let Some(surface_size) = compositor::with_states(&wl_surface, |states| {
                        states
                            .data_map
                            .get::<smithay::backend::renderer::utils::RendererSurfaceStateUserData>()
                            .and_then(|s| s.lock().ok().and_then(|s| s.surface_size()))
                    })
                {
                    size = surface_size;
                }

                size
            };

            window_decorations.update(DecorationInput::WindowSize(decorated_size));
            window_decorations.ensure_scaled_icon(scale.x, &self.props().window_icon);
        }

        let window_elements = if let Some(window_decorations) = self.decorations()
            && !window_bbox.is_empty()
        {
            let decorations_elements: Vec<WindowRenderElement<R>> =
                AsRenderElements::<GlesRenderer>::render_elements::<DecorationRenderElement>(
                    &*window_decorations,
                    renderer.gles_renderer_mut(),
                    location,
                    scale,
                    window_alpha,
                )
                .into_iter()
                .map(WindowRenderElement::Decoration)
                .collect();

            if !self.shaded() {
                let popup_elements: Vec<WindowRenderElement<R>> = self.popup_render_elements(renderer, location, scale, alpha);
                location += window_decorations.decorations_offset_physical();
                let window_elements = window_render_elements(&self.0, renderer, location, scale, window_alpha, popup_alpha);
                popup_elements
                    .into_iter()
                    .chain(window_elements)
                    .chain(decorations_elements)
                    .collect::<Vec<_>>()
            } else {
                decorations_elements
            }
        } else {
            let popup_elements: Vec<WindowRenderElement<R>> = self.popup_render_elements(renderer, location, scale, alpha);
            let window_elements = window_render_elements(&self.0, renderer, location, scale, window_alpha, popup_alpha);
            popup_elements.into_iter().chain(window_elements).collect::<Vec<_>>()
        };

        window_elements.into_iter().map(C::from).collect()
    }
}

impl<BackendData: Backend + 'static> Xfwl4State<BackendData> {
    pub(in crate::core) fn window_for_pointer_focus_target(&self, target: &PointerFocusTarget) -> Option<WindowElement> {
        match target {
            PointerFocusTarget::WlSurface(surface) => self.core.workspace_manager.active_workspace().window_for_surface(surface),
            #[cfg(feature = "xwayland")]
            PointerFocusTarget::X11Surface(surface) => surface
                .wl_surface()
                .and_then(|surface| self.core.workspace_manager.active_workspace().window_for_surface(&surface)),
            PointerFocusTarget::SSD(window) => Some(window.0.clone()),
        }
    }

    pub(in crate::core) fn perform_double_click_action(&mut self, window: &WindowElement) {
        let action = self.core.config.double_click_action();
        if action != DoubleClickAction::None {
            let window = window.clone();

            // Use an idle function here because we otherwise end up recursively trying to mutably
            // borrow the RefCell that WindowDecorations is in, and crash.
            self.core.loop_handle.insert_idle(move |state| match action {
                DoubleClickAction::Hide => state.set_window_minimized(&window),
                DoubleClickAction::Shade => state.set_window_shaded(&window, !window.shaded()),
                DoubleClickAction::Above => {
                    if window.always_on_top() {
                        state.set_window_normal_stacking(&window);
                    } else {
                        state.set_window_always_on_top(&window);
                    }
                }
                DoubleClickAction::Maximize => {
                    if !window.maximized() {
                        state.set_window_maximized(&window, FillMode::Both, None);
                    } else {
                        state.set_window_unmaximized(&window, None);
                    }
                }
                DoubleClickAction::Fill => state.fill_window(&window, FillMode::Both),
                DoubleClickAction::None => (),
            });
        }
    }

    pub(in crate::core) fn close_window(&self, window: &WindowElement) {
        match window.0.underlying_surface() {
            WindowSurface::Wayland(toplevel_surface) => {
                toplevel_surface.send_close();
            }
            #[cfg(feature = "xwayland")]
            WindowSurface::X11(x11_surface) => {
                let _ = x11_surface.close();
            }
        }
        self.core.ping_window(window);
    }
}
