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

use std::collections::HashMap;

use cairo::FontOptions;
use gettextrs::gettext;
use pango::{FontMap, prelude::FontMapExt};
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            ImportAll, ImportMem, RendererSuper,
            element::{
                Kind,
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree},
            },
        },
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    render_elements,
    utils::{Buffer, Logical, Physical, Point, Rectangle, Size, Transform},
    wayland::session_lock::LockSurface,
};

use crate::{
    backend::{AsGlesRenderer, FromGlesError},
    core::{
        config::{UiSettings, Xfwl4Config},
        drawing::decorations::DecorationResources,
        util::PhysicalSizeExt,
    },
};

const MIN_FONT_SIZE: i32 = 14;

pub struct SessionLockRenderSource {
    data: RenderSourceData,
}

render_elements! {
    pub SessionLockRenderElements<R> where
        R: ImportAll + ImportMem + AsGlesRenderer,
        <R as RendererSuper>::Error: FromGlesError;
    Surface=WaylandSurfaceRenderElement<R>,
    Memory=MemoryRenderBufferRenderElement<R>,
}

enum RenderSourceData {
    LockSurface(LockSurface),
    Orphaned {
        session_id: Option<String>,
    },
    RenderBuffer {
        buffer: MemoryRenderBuffer,
        buffer_size: Size<i32, Buffer>,
        size: Size<i32, Logical>,
        session_id: Option<String>,
    },
}

impl SessionLockRenderSource {
    pub fn new_lock_surface(lock_surface: LockSurface) -> Self {
        Self {
            data: RenderSourceData::LockSurface(lock_surface),
        }
    }

    pub fn new_orphaned(session_id: Option<String>) -> Self {
        Self {
            data: RenderSourceData::Orphaned { session_id },
        }
    }

    pub fn wl_surface(&self) -> Option<&WlSurface> {
        if let RenderSourceData::LockSurface(lock_surface) = &self.data {
            Some(lock_surface.wl_surface())
        } else {
            None
        }
    }

    pub fn holds_wl_surface(&self, surface: &WlSurface) -> bool {
        matches!(&self.data, RenderSourceData::LockSurface(lock_surface) if lock_surface.wl_surface() == surface)
    }

    pub fn invalidate_placeholder(&mut self) -> bool {
        if let RenderSourceData::RenderBuffer { session_id, .. } = &mut self.data {
            self.data = RenderSourceData::Orphaned {
                session_id: session_id.take(),
            };
            true
        } else {
            false
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render_elements<R>(
        &mut self,
        renderer: &mut R,
        location: Point<i32, Physical>,
        size: Size<i32, Logical>,
        scale: f64,
        config: &Xfwl4Config,
        ui_settings: &UiSettings,
        decorations_resources: &DecorationResources,
    ) -> Vec<SessionLockRenderElements<R>>
    where
        R: ImportAll + ImportMem + AsGlesRenderer,
        R::TextureId: Clone + Send + 'static,
        <R as RendererSuper>::Error: FromGlesError,
    {
        let buffer_size = size.to_physical_precise_round(scale).to_buffer();

        let mut create_renderbuffer_element = |buffer: &MemoryRenderBuffer| {
            Vec::from_iter(
                MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    location.to_f64(),
                    buffer,
                    None,
                    Some(Rectangle::from_size(buffer_size.to_logical(1, Transform::Normal).to_f64())),
                    Some(size),
                    Kind::Unspecified,
                )
                .map(SessionLockRenderElements::Memory)
                .ok(),
            )
        };

        let mut replace_placeholder_surface = |data: &mut RenderSourceData, session_id: Option<String>| match draw_placeholder_surface(
            size,
            buffer_size,
            scale,
            &ui_settings.font_name(),
            &ui_settings.monospace_font_name(),
            decorations_resources.font_map(),
            decorations_resources.font_options(),
            &config.resolved_theme_colors(),
            session_id.as_deref(),
        ) {
            Err(err) => {
                tracing::debug!("Failed to draw fallback lock screen: {err}");
                vec![]
            }
            Ok(buffer) => {
                let elements = create_renderbuffer_element(&buffer);
                *data = RenderSourceData::RenderBuffer {
                    buffer,
                    buffer_size,
                    size,
                    session_id,
                };
                elements
            }
        };

        match &mut self.data {
            RenderSourceData::LockSurface(lock_surface) => render_elements_from_surface_tree::<_, WaylandSurfaceRenderElement<R>>(
                renderer,
                lock_surface.wl_surface(),
                location,
                scale,
                1.,
                Kind::Unspecified,
            )
            .into_iter()
            .map(SessionLockRenderElements::Surface)
            .collect::<Vec<_>>(),

            RenderSourceData::Orphaned { session_id } => {
                let session_id = session_id.take();
                replace_placeholder_surface(&mut self.data, session_id)
            }

            RenderSourceData::RenderBuffer {
                buffer,
                buffer_size: cur_buffer_size,
                size: cur_size,
                session_id,
            } => {
                if *cur_size != size || *cur_buffer_size != buffer_size {
                    let session_id = session_id.take();
                    replace_placeholder_surface(&mut self.data, session_id)
                } else {
                    create_renderbuffer_element(buffer)
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_placeholder_surface(
    size: Size<i32, Logical>,
    buffer_size: Size<i32, Buffer>,
    scale: f64,
    font_name: &str,
    monospace_font_name: &str,
    font_map: &FontMap,
    font_options: &FontOptions,
    theme_colors: &HashMap<String, [u16; 4]>,
    session_id: Option<&str>,
) -> anyhow::Result<MemoryRenderBuffer> {
    let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, buffer_size.w, buffer_size.h)?;
    surface.set_device_scale(scale, scale);

    let cr = cairo::Context::new(&surface)?;

    let bg_color = theme_color(theme_colors, "active_color_2").unwrap_or((0., 0., 0.));
    let fg_color = theme_color(theme_colors, "active_text_color_2").unwrap_or((1., 1., 1.));

    cr.set_operator(cairo::Operator::Source);
    cr.set_source_rgba(bg_color.0, bg_color.1, bg_color.2, 1.);
    cr.paint()?;

    let context = font_map.create_context();
    pangocairo::functions::context_set_font_options(&context, Some(font_options));

    let message_layout = {
        let mut font_desc = pango::FontDescription::from_string(font_name);
        ensure_min_font_size(&mut font_desc, MIN_FONT_SIZE);

        let layout = pango::Layout::new(&context);
        layout.set_font_description(Some(&font_desc));
        layout.set_width(size.w * pango::SCALE);
        layout.set_alignment(pango::Alignment::Center);
        layout.set_wrap(pango::WrapMode::Word);

        let text = if session_id.is_some() {
            gettext("The session lock application has crashed. To unlock your session, from a different terminal, run:")
        } else {
            gettext("The session lock application has crashed. Your session is now permanently locked.")
        };
        layout.set_text(&text);
        layout
    };

    let command_layout = if let Some(session_id) = session_id {
        let mut font_desc = pango::FontDescription::from_string(monospace_font_name);
        ensure_min_font_size(&mut font_desc, MIN_FONT_SIZE);

        let layout = pango::Layout::new(&context);
        layout.set_font_description(Some(&font_desc));
        layout.set_width(size.w * pango::SCALE);
        layout.set_alignment(pango::Alignment::Center);
        layout.set_wrap(pango::WrapMode::Word);

        layout.set_text(&format!("loginctl unlock-session {session_id}"));

        Some(layout)
    } else {
        None
    };

    cr.set_operator(cairo::Operator::Over);
    cr.set_source_rgba(fg_color.0, fg_color.1, fg_color.2, 1.);

    let message_height = message_layout.extents().1.height();
    let command_height = command_layout.as_ref().map(|layout| layout.extents().1.height());
    let text_height = message_height + command_height.unwrap_or(0);

    cr.save()?;
    let message_y = (size.h * pango::SCALE - text_height) / 2;
    cr.translate(0., message_y as f64 / pango::SCALE as f64);
    pangocairo::functions::show_layout(&cr, &message_layout);
    cr.restore()?;

    if let Some(command_layout) = command_layout {
        cr.save()?;
        let command_y = message_y + message_height;
        cr.translate(0., command_y as f64 / pango::SCALE as f64);
        pangocairo::functions::show_layout(&cr, &command_layout);
        cr.restore()?;
    }

    drop(cr);

    let pixels = surface.take_data()?;
    let buffer = MemoryRenderBuffer::from_slice(
        &pixels,
        Fourcc::Argb8888,
        buffer_size,
        1,
        Transform::Normal,
        Some(vec![Rectangle::from_size(buffer_size)]),
    );

    Ok(buffer)
}

fn ensure_min_font_size(font_desc: &mut pango::FontDescription, min_size_points: i32) {
    let min_size = min_size_points as f64
        * pango::SCALE as f64
        * if font_desc.is_size_absolute() {
            // pango's internal preferred DPI is 96, but there are 72 dots to a point.
            96. / 72.
        } else {
            1.
        };

    if (font_desc.size() as f64) < min_size {
        if font_desc.is_size_absolute() {
            font_desc.set_absolute_size(min_size);
        } else {
            font_desc.set_size(min_size as i32);
        }
    }
}

fn theme_color(theme_colors: &HashMap<String, [u16; 4]>, name: &str) -> Option<(f64, f64, f64)> {
    theme_colors.get(name).map(|[r, g, b, _]| {
        (
            *r as f64 / u16::MAX as f64,
            *g as f64 / u16::MAX as f64,
            *b as f64 / u16::MAX as f64,
        )
    })
}
