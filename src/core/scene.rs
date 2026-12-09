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

use std::ops::ControlFlow;

use smithay::{
    desktop::{LayerMap, LayerSurface, find_popup_root_surface},
    output::Output,
    wayland::{seat::WaylandFocus, shell::wlr_layer::Layer},
};

use crate::core::{
    focus::KeyboardFocusTarget,
    shell::WindowElement,
    util::LayerSurfaceExt,
    workspaces::{WindowStackingLayer, Workspace},
};

pub trait SceneVisitor {
    type Break;

    fn walk_scene(
        &mut self,
        workspace: &Workspace,
        layer_map: &LayerMap,
        output: &Output,
        grabbed_popup_root: Option<&KeyboardFocusTarget>,
    ) -> Option<Self::Break> {
        walk_scene(workspace, layer_map, output, grabbed_popup_root, self)
    }

    fn visit_window_popups(&mut self, window: &WindowElement) -> ControlFlow<Self::Break>;
    fn visit_window_surfaces(&mut self, window: &WindowElement) -> ControlFlow<Self::Break>;
    fn visit_layer_popups(&mut self, surface: &LayerSurface) -> ControlFlow<Self::Break>;
    fn visit_layer_surfaces(&mut self, surface: &LayerSurface) -> ControlFlow<Self::Break>;
    fn visit_cycle_wireframe(&mut self) -> ControlFlow<Self::Break>;
}

enum SceneItem<'a> {
    WindowPopups(&'a WindowElement),
    WindowSurfaces(&'a WindowElement),
    LayerPopups(&'a LayerSurface),
    LayerSurfaces(&'a LayerSurface),
    CycleWireframe,
}

#[derive(Clone, Copy)]
enum WindowStackingLayers<'a> {
    Include(&'a [WindowStackingLayer]),
    Exclude(&'a [WindowStackingLayer]),
}

impl<'a> WindowStackingLayers<'a> {
    fn test(self, window: &WindowElement) -> bool {
        match self {
            WindowStackingLayers::Include(layers) => layers.contains(&window.stacking_layer()),
            WindowStackingLayers::Exclude(layers) => !layers.contains(&window.stacking_layer()),
        }
    }
}

fn list_visible_windows<'a, F>(
    workspace: &'a Workspace,
    stacking_layers: WindowStackingLayers<'_>,
    window_is_visible: &'a F,
) -> impl Iterator<Item = &'a WindowElement>
where
    F: Fn(&WindowElement) -> bool + 'a,
{
    workspace
        .visible_windows()
        .rev()
        .filter(move |window| stacking_layers.test(window) && window_is_visible(window))
}

fn list_visible_layer_surfaces<'a, F>(
    layer_map: &'a LayerMap,
    layer: Option<Layer>,
    layer_surface_is_visible: &'a F,
) -> impl Iterator<Item = &'a LayerSurface>
where
    F: Fn(&LayerSurface) -> bool + 'a,
{
    layer_map
        .layers()
        .rev()
        .filter(move |surface| layer.is_none_or(|layer| layer == surface.layer()) && layer_surface_is_visible(surface))
}

fn walk_scene<V>(
    workspace: &Workspace,
    layer_map: &LayerMap,
    output: &Output,
    grabbed_popup_root: Option<&KeyboardFocusTarget>,
    visitor: &mut V,
) -> Option<V::Break>
where
    V: SceneVisitor + ?Sized,
{
    let fullscreen_window = workspace.foreground_fullscreen_window_for_output(output);
    let window_is_visible =
        |window: &WindowElement| fullscreen_window.as_ref().is_none_or(|fs| fs == window) || window.is_above_fullscreen();
    let layer_surface_is_visible = |surface: &LayerSurface| fullscreen_window.is_none() || surface.is_above_fullscreen();
    let window_is_grabbed_popup_root = |window: &WindowElement| match &grabbed_popup_root {
        Some(KeyboardFocusTarget::Window(grab_window)) => window.0 == *grab_window,
        Some(KeyboardFocusTarget::Popup(popup)) => find_popup_root_surface(popup)
            .ok()
            .is_some_and(|root| window.0.wl_surface().is_some_and(|surface| *surface.as_ref() == root)),
        _ => false,
    };
    let layer_surface_is_grabbed_popup_root = |layer_surface: &LayerSurface| {
        if let Some(KeyboardFocusTarget::LayerSurface(grabbed_layer_surface)) = &grabbed_popup_root {
            layer_surface == grabbed_layer_surface
        } else {
            false
        }
    };

    let grabbed_popup_item = grabbed_popup_root.as_ref().and_then(|root| match root {
        KeyboardFocusTarget::Window(grab_window) => list_visible_windows(workspace, WindowStackingLayers::Exclude(&[]), &window_is_visible)
            .find(|window| window.0 == *grab_window)
            .map(SceneItem::WindowPopups),
        KeyboardFocusTarget::Popup(popup) => find_popup_root_surface(popup).ok().and_then(|root| {
            list_visible_windows(workspace, WindowStackingLayers::Exclude(&[]), &window_is_visible)
                .find(|window| window.0.wl_surface().is_some_and(|surface| *surface.as_ref() == root))
                .map(SceneItem::WindowPopups)
        }),
        KeyboardFocusTarget::LayerSurface(grab_layer_surface) => list_visible_layer_surfaces(layer_map, None, &layer_surface_is_visible)
            .find(|layer_surface| grab_layer_surface == *layer_surface)
            .map(SceneItem::LayerPopups),
        KeyboardFocusTarget::LockSurface(_) => None,
    });

    let system_popups = list_visible_windows(
        workspace,
        WindowStackingLayers::Include(&[WindowStackingLayer::System]),
        &window_is_visible,
    )
    .filter(|window| !window_is_grabbed_popup_root(window))
    .map(SceneItem::WindowPopups);

    let system_windows = list_visible_windows(
        workspace,
        WindowStackingLayers::Include(&[WindowStackingLayer::System]),
        &window_is_visible,
    )
    .filter(|window| !window.is_x11_popup_like())
    .map(SceneItem::WindowSurfaces);

    let toplevel_popups = list_visible_windows(
        workspace,
        WindowStackingLayers::Exclude(&[WindowStackingLayer::System]),
        &window_is_visible,
    )
    .filter(|window| !window_is_grabbed_popup_root(window))
    .map(SceneItem::WindowPopups);

    let toplevel_windows = list_visible_windows(
        workspace,
        WindowStackingLayers::Exclude(&[WindowStackingLayer::System]),
        &window_is_visible,
    )
    .filter(|window| !window.is_x11_popup_like())
    .map(SceneItem::WindowSurfaces);

    let layer_surface_popups = [Layer::Overlay, Layer::Top, Layer::Bottom, Layer::Background]
        .into_iter()
        .flat_map(|layer| list_visible_layer_surfaces(layer_map, Some(layer), &layer_surface_is_visible))
        .filter(|layer_surface| !layer_surface_is_grabbed_popup_root(layer_surface))
        .map(SceneItem::LayerPopups);

    let overlay_layer_surfaces =
        list_visible_layer_surfaces(layer_map, Some(Layer::Overlay), &layer_surface_is_visible).map(SceneItem::LayerSurfaces);
    let top_layer_surfaces =
        list_visible_layer_surfaces(layer_map, Some(Layer::Top), &layer_surface_is_visible).map(SceneItem::LayerSurfaces);
    let bottom_layer_surfaces =
        list_visible_layer_surfaces(layer_map, Some(Layer::Bottom), &layer_surface_is_visible).map(SceneItem::LayerSurfaces);
    let background_layer_surfaces =
        list_visible_layer_surfaces(layer_map, Some(Layer::Background), &layer_surface_is_visible).map(SceneItem::LayerSurfaces);

    let mut items = grabbed_popup_item
        .into_iter()
        .chain(system_popups)
        .chain(system_windows)
        .chain(std::iter::once(SceneItem::CycleWireframe))
        .chain(toplevel_popups)
        .chain(layer_surface_popups)
        .chain(overlay_layer_surfaces)
        .chain(top_layer_surfaces)
        .chain(toplevel_windows)
        .chain(bottom_layer_surfaces)
        .chain(background_layer_surfaces);

    loop {
        if let Some(item) = items.next() {
            let result = match item {
                SceneItem::WindowPopups(window) => visitor.visit_window_popups(window),
                SceneItem::WindowSurfaces(window) => visitor.visit_window_surfaces(window),
                SceneItem::LayerPopups(surface) => visitor.visit_layer_popups(surface),
                SceneItem::LayerSurfaces(surface) => visitor.visit_layer_surfaces(surface),
                SceneItem::CycleWireframe => visitor.visit_cycle_wireframe(),
            };

            if result.is_break() {
                break result.break_value();
            }
        } else {
            break None;
        }
    }
}
