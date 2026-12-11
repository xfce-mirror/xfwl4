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

//! This is an implementation of the freedesktop.org icon theme specification.
//!
//! It mathes similarly to how GTK does, even though GTK doesn't exactly follow the algorithm in
//! the spec either.
//!
//! This mostly lazy loads.  On creating the instance or re-setting the theme name, it will search
//! all icon dirs on the system for a matching subdirectory, and gather metadata (existence, mtime)
//! for each one.  It parses the first index.theme it finds (and only the first index.theme it
//! finds, as GTK does).  It parses the metadata for each icon subdirectory listed in index.theme
//! and stores them.
//!
//! When a lookup is requested, it orders the icon subdirectory metadata from best match to worst,
//! and then goes through each directory referenced to see if an icon file is present.  For each
//! failure or success in those subdirectories, it caches the result.  When it hits its first
//! success, it returns.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    path::PathBuf,
    rc::Rc,
    sync::LazyLock,
    time::{Duration, SystemTime},
};

const FALLBACK_THEME_NAME: &str = "hicolor";
const MTIME_RECHECK_TIME: Duration = Duration::from_secs(5);
const INDEX_GROUP_NAME: &str = "Icon Theme";
const DEFAULT_THRESHOLD: u32 = 2;

#[derive(Clone)]
pub struct FdoIconTheme {
    inner: Rc<RefCell<FdoIconThemeInner>>,
}

struct FdoIconThemeInner {
    theme: Theme,
    inherits: Vec<Theme>,
    last_mtime_check: SystemTime,
}

struct Theme {
    metadata: Vec<ThemeMeta>,
    theme_name: String,
    subdirs: ThemedIconSubdirs,
    cached_icons: HashMap<String, HashMap<usize, ThemedIconPath>>,
}

struct ThemeMeta {
    path: PathBuf,
    mtime: Option<SystemTime>,
}

#[derive(Default)]
struct ThemedIconSubdirs(Vec<ThemedIconSubdir>);

struct ThemedIconSubdir {
    dir_index: usize,
    path: PathBuf,
    typ: ThemedIconType,
    size: u32,
    scale: u32,
}

struct ThemedIconPath {
    dir_index: usize,
    path: Option<PathBuf>,
    size: u32,
    scale: u32,
}

#[derive(Clone, Copy)]
enum ThemedIconType {
    Fixed,
    Scalable { max_size: u32, min_size: u32 },
    Threshold(u32),
}

pub struct ThemedIconInfo {
    pub path: PathBuf,
    pub size: u32,
    pub scale: u32,
}

impl FdoIconTheme {
    pub fn new(theme_name: &str) -> Self {
        let icon_theme = Self {
            inner: Rc::new(RefCell::new(FdoIconThemeInner {
                theme: Theme::new(theme_name),
                inherits: Default::default(),
                last_mtime_check: SystemTime::now(),
            })),
        };
        icon_theme.load(&mut icon_theme.inner.borrow_mut());
        icon_theme
    }

    pub fn lookup(&self, icon_name: &str, size: u32, scale: u32) -> Option<ThemedIconInfo> {
        self.lookup_names(std::iter::once(icon_name), size, scale)
    }

    pub fn lookup_names<'a>(&self, icon_names: impl Iterator<Item = &'a str>, size: u32, scale: u32) -> Option<ThemedIconInfo> {
        let mut inner = self.inner.borrow_mut();
        self.ensure_current(&mut inner);

        let icon_names = icon_names.collect::<Vec<_>>();
        inner
            .theme
            .lookup_names(&icon_names, size, scale)
            .or_else(|| {
                inner
                    .inherits
                    .iter_mut()
                    .find_map(|parent| parent.lookup_names(&icon_names, size, scale))
            })
            .or_else(|| Self::lookup_fallback(&icon_names, size * scale))
    }

    pub fn set_theme_name(&mut self, theme_name: &str) {
        let mut inner = self.inner.borrow_mut();
        if theme_name != inner.theme.theme_name {
            inner.theme.theme_name = theme_name.to_owned();
            self.load(&mut inner);
        }
    }

    fn load(&self, inner: &mut FdoIconThemeInner) {
        inner.inherits.clear();
        inner.last_mtime_check = SystemTime::now();

        let mut loaded_themes = HashSet::new();
        let mut inherits = inner.theme.load(&mut loaded_themes);

        if !loaded_themes.contains(FALLBACK_THEME_NAME) {
            let mut fallback = Theme::new(FALLBACK_THEME_NAME);
            let fallback_inherits = fallback.load(&mut loaded_themes);

            inherits.push(fallback);
            inherits.extend(fallback_inherits);
        }

        inner.inherits = inherits;
    }

    fn ensure_current(&self, inner: &mut FdoIconThemeInner) {
        if inner
            .last_mtime_check
            .elapsed()
            .ok()
            .is_none_or(|elapsed| elapsed > MTIME_RECHECK_TIME)
        {
            let mtime_stale = std::iter::once(&mut inner.theme).chain(inner.inherits.iter_mut()).any(|theme| {
                theme.metadata.iter_mut().fold(false, |stale, meta| {
                    if let Some(last_mtime) = meta.mtime {
                        if let Ok(mtime) = meta.path.metadata().and_then(|meta| meta.modified()) {
                            let newer = mtime > last_mtime;
                            meta.mtime = Some(mtime);
                            stale || newer
                        } else {
                            // We had an mtime before but now we can't read one, so the directory has
                            // been deleted since we last loaded from it.
                            true
                        }
                    } else if meta.path.metadata().and_then(|meta| meta.modified()).is_ok() {
                        // We didn't have an mtime before, but now we've read one, so the directory has
                        // been created since we last tried to load from it.
                        true
                    } else {
                        stale
                    }
                })
            });

            if mtime_stale {
                self.load(inner);
            } else {
                inner.last_mtime_check = SystemTime::now();
            }
        }
    }

    fn lookup_fallback(icon_names: &[&str], pixel_size: u32) -> Option<ThemedIconInfo> {
        let search_roots = search_roots();

        icon_names.iter().find_map(|icon_name| {
            search_roots.iter().find_map(|search_root| {
                let mut path = search_root.join(icon_name);

                path.add_extension("svg");
                let svg_metadata = gdk_pixbuf::Pixbuf::file_info(&path);

                path.set_extension("png");
                let found_extension = if let Some((_, width, height)) = gdk_pixbuf::Pixbuf::file_info(&path)
                    && (svg_metadata.is_none() || (width >= pixel_size as i32 && height >= pixel_size as i32))
                {
                    Some(("png", width, height))
                } else if let Some((_, width, height)) = svg_metadata {
                    Some(("svg", width, height))
                } else {
                    path.set_extension("xpm");
                    gdk_pixbuf::Pixbuf::file_info(&path).map(|(_, width, height)| ("xpm", width, height))
                };

                found_extension.map(|(ext, width, height)| {
                    path.set_extension(ext);
                    ThemedIconInfo {
                        path: path.clone(),
                        size: width.max(height) as u32,
                        scale: 1,
                    }
                })
            })
        })
    }
}

impl Theme {
    fn new(theme_name: &str) -> Self {
        Self {
            metadata: Default::default(),
            theme_name: theme_name.to_owned(),
            subdirs: Default::default(),
            cached_icons: Default::default(),
        }
    }

    fn load(&mut self, loaded_themes: &mut HashSet<String>) -> Vec<Theme> {
        loaded_themes.insert(self.theme_name.to_owned());
        self.cached_icons.clear();

        let roots = search_roots();
        let found_theme_dirs = roots
            .iter()
            .map(|root| {
                let theme_dir = root.join(&self.theme_name);
                let mtime = theme_dir.metadata().and_then(|meta| meta.modified()).ok();
                (theme_dir, mtime)
            })
            .collect::<Vec<_>>();

        let mut theme_subdirs = Vec::new();
        let mut inherits = Vec::new();

        let index = found_theme_dirs.iter().find_map(|(theme_dir, _)| {
            let index_path = theme_dir.join("index.theme");
            if index_path.is_file() {
                let index = glib::KeyFile::new();
                if let Err(err) = index.load_from_file(&index_path, glib::KeyFileFlags::NONE).and_then(|_| {
                    if index.has_group(INDEX_GROUP_NAME) {
                        Ok(())
                    } else {
                        Err(glib::Error::new(
                            glib::KeyFileError::GroupNotFound,
                            &format!("missing group {INDEX_GROUP_NAME}"),
                        ))
                    }
                }) {
                    tracing::debug!("Failed to load {}: {err}", index_path.display());
                    None
                } else {
                    index.set_list_separator(b','.into());
                    Some(index)
                }
            } else {
                None
            }
        });

        if let Some(index) = &index {
            let mut next_dir_index = 0;

            for (theme_dir, _) in &found_theme_dirs {
                if !theme_dir.is_dir() {
                    continue;
                }

                for key in ["Directories", "ScaledDirectories"] {
                    match index.string_list(INDEX_GROUP_NAME, key) {
                        Err(err) if key == "ScaledDirectories" && err.matches(glib::KeyFileError::KeyNotFound) => (),
                        Err(err) => tracing::info!("Theme index key \"{key}\" is missing or malformed: {err}"),
                        Ok(subdirs) => {
                            for subdir in subdirs {
                                let subdir_path = theme_dir.join(&*subdir);
                                if index.has_group(&subdir)
                                    && subdir_path.is_dir()
                                    && let Ok(size) = index.integer(&subdir, "Size")
                                    && let Ok(size) = u32::try_from(size)
                                {
                                    let dir_index = next_dir_index;
                                    next_dir_index += 1;

                                    let scale = index
                                        .integer(&subdir, "Scale")
                                        .ok()
                                        .and_then(|i| u32::try_from(i).ok())
                                        .unwrap_or(1);
                                    let typ =
                                        ThemedIconType::from_opt_str(index, &subdir, size, index.string(&subdir, "Type").ok().as_deref());
                                    let icon_path = ThemedIconSubdir {
                                        dir_index,
                                        path: subdir_path,
                                        typ,
                                        size,
                                        scale,
                                    };
                                    theme_subdirs.push(icon_path);
                                }
                            }
                        }
                    }
                }
            }

            for parent_theme_name in index
                .string_list(INDEX_GROUP_NAME, "Inherits")
                .inspect_err(|err| {
                    if !err.matches(glib::KeyFileError::KeyNotFound) {
                        tracing::debug!("Theme index key \"Inherits\" is malformed: {err}");
                    }
                })
                .unwrap_or_default()
            {
                if !loaded_themes.contains(&*parent_theme_name) {
                    let mut parent_theme = Theme::new(&parent_theme_name);
                    let parent_inherits = parent_theme.load(loaded_themes);

                    inherits.push(parent_theme);
                    inherits.extend(parent_inherits);
                }
            }
        }

        self.metadata = found_theme_dirs
            .into_iter()
            .map(|(path, mtime)| ThemeMeta { path, mtime })
            .collect();
        self.subdirs = ThemedIconSubdirs(theme_subdirs);

        if self.subdirs.0.is_empty() {
            tracing::info!("Icon theme {} is empty or missing", self.theme_name);
        }

        inherits
    }

    fn lookup_names(&mut self, icon_names: &[&str], size: u32, scale: u32) -> Option<ThemedIconInfo> {
        icon_names.iter().find_map(|icon_name| {
            self.subdirs.order_subdirs_for_match(size, scale).find_map(|icon_subdir| {
                if let Some(Some(cached_icon_path)) = self.cached_icons.get(*icon_name).map(|cached| cached.get(&icon_subdir.dir_index)) {
                    cached_icon_path.as_themed_icon_info()
                } else {
                    let icon_path = icon_subdir.resolve_icon_path(icon_name);
                    let icon_info = icon_path.as_themed_icon_info();

                    self.cached_icons
                        .entry((*icon_name).to_owned())
                        .or_default()
                        .insert(icon_path.dir_index, icon_path);
                    icon_info
                }
            })
        })
    }
}

impl ThemedIconSubdirs {
    fn order_subdirs_for_match(&self, size: u32, scale: u32) -> impl Iterator<Item = &ThemedIconSubdir> {
        let exact = self.0.iter().find(|icon_subdir| {
            icon_subdir.scale == scale && icon_subdir.size == size && !matches!(icon_subdir.typ, ThemedIconType::Scalable { .. })
        });
        let size_matches = self.0.iter().filter(move |icon_subdir| icon_subdir.size_matches(size, scale));
        let mut by_distance = self
            .0
            .iter()
            .map(|icon_subdir| {
                let distance = icon_subdir.size_distance(size, scale);
                let upscales = icon_subdir.size * icon_subdir.scale < size * scale;
                (upscales, distance, icon_subdir)
            })
            .collect::<Vec<_>>();
        by_distance.sort_by_key(|(upscales, distance, _)| (*upscales, *distance));
        let by_distance = by_distance.into_iter().map(|(_, _, icon_subdir)| icon_subdir);

        exact.into_iter().chain(size_matches).chain(by_distance)
    }
}

impl ThemedIconSubdir {
    fn resolve_icon_path(&self, icon_name: &str) -> ThemedIconPath {
        let mut icon_path = self.path.join(icon_name);
        icon_path.add_extension("xxx");

        ["png", "svg", "xpm"]
            .iter()
            .find_map(|ext| {
                icon_path.set_extension(ext);
                icon_path.is_file().then(|| ThemedIconPath {
                    dir_index: self.dir_index,
                    path: Some(icon_path.clone()),
                    size: self.size,
                    scale: self.scale,
                })
            })
            .unwrap_or(ThemedIconPath {
                dir_index: self.dir_index,
                path: None,
                size: self.size,
                scale: self.scale,
            })
    }

    fn size_matches(&self, size: u32, scale: u32) -> bool {
        if scale != self.scale {
            false
        } else {
            match self.typ {
                ThemedIconType::Fixed => size == self.size,
                ThemedIconType::Scalable { max_size, min_size } => size <= max_size && size >= min_size,
                ThemedIconType::Threshold(threshold) => {
                    self.size as i32 - threshold as i32 <= size as i32 && size as i32 <= self.size as i32 + threshold as i32
                }
            }
        }
    }

    fn size_distance(&self, size: u32, scale: u32) -> u32 {
        let buf_size = size * scale;

        match self.typ {
            ThemedIconType::Fixed => ((self.size * self.scale) as i32).abs_diff(buf_size as i32),
            ThemedIconType::Scalable { max_size, min_size } => {
                if buf_size < min_size * self.scale {
                    min_size * self.scale - buf_size
                } else {
                    buf_size.saturating_sub(max_size * self.scale)
                }
            }
            ThemedIconType::Threshold(threshold) => {
                // This algo is deliberately different than what the spec says, because the spec
                // allows for negative distances, which doesn't really make good sense.  I suspect
                // the algo in the spec is a copy-paste error, because it refers to min and max
                // sizes from index.theme, but above that, it says that min and max are only for
                // scalable icons, not threshold.
                let min_size = self.size.saturating_sub(threshold) * self.scale;
                let max_size = (self.size + threshold) * self.scale;

                if buf_size < min_size {
                    min_size - buf_size
                } else {
                    buf_size.saturating_sub(max_size)
                }
            }
        }
    }
}

impl ThemedIconPath {
    fn as_themed_icon_info(&self) -> Option<ThemedIconInfo> {
        self.path.as_ref().map(|path| ThemedIconInfo {
            path: path.clone(),
            size: self.size,
            scale: self.scale,
        })
    }
}

impl ThemedIconType {
    fn from_opt_str(index: &glib::KeyFile, key: &str, size: u32, s: Option<&str>) -> Self {
        match s {
            Some("Fixed") => Self::Fixed,
            Some("Scalable") => {
                let max_size = index
                    .integer(key, "MaxSize")
                    .ok()
                    .and_then(|i| u32::try_from(i).ok())
                    .unwrap_or(size);
                let min_size = index
                    .integer(key, "MinSize")
                    .ok()
                    .and_then(|i| u32::try_from(i).ok())
                    .unwrap_or(size);
                Self::Scalable { max_size, min_size }
            }
            _ => {
                let threshold = index
                    .integer(key, "Threshold")
                    .ok()
                    .and_then(|i| u32::try_from(i).ok())
                    .unwrap_or(DEFAULT_THRESHOLD);
                Self::Threshold(threshold)
            }
        }
    }
}

#[inline]
fn search_roots() -> Vec<PathBuf> {
    static ROOT_CANDIDATES: LazyLock<Vec<PathBuf>> = LazyLock::new(|| {
        std::iter::once({
            let mut dir = glib::user_data_dir();
            dir.push("icons");
            dir
        })
        .chain(std::iter::once_with(|| {
            let mut dir = glib::home_dir();
            dir.push(".icons");
            dir
        }))
        .chain(glib::system_data_dirs().into_iter().map(|mut dir| {
            dir.push("icons");
            dir
        }))
        .chain(glib::system_data_dirs().into_iter().map(|mut dir| {
            dir.push("pixmaps");
            dir
        }))
        .collect()
    });

    let mut seen = HashSet::new();
    ROOT_CANDIDATES
        .iter()
        .filter_map(|dir| dir.canonicalize().ok())
        .filter(|dir| seen.insert(dir.clone()))
        .collect()
}

mod icon_theme_impl {
    use anyhow::anyhow;
    use smithay::utils::{Logical, Size, Transform};

    use crate::{
        core::util::fdo_icon_theme::FdoIconTheme,
        util::{gdk_pixbuf_ext::GdkPixbufSurfaceExt, icon_theme::IconTheme},
    };

    impl IconTheme for FdoIconTheme {
        fn contains_icon(&self, icon_name: &str, size: u32, scale: u32) -> bool {
            self.lookup(icon_name, size, scale).is_some()
        }

        fn load_icon(&self, icon_name: &str, size: u32, scale: f64) -> anyhow::Result<gtk::cairo::ImageSurface> {
            let icon_info = self
                .lookup(icon_name, size, scale.ceil() as u32)
                .ok_or_else(|| anyhow!("Unable to find icon {icon_name} in icon theme"))
                .inspect_err(|err| tracing::debug!("{err}"))?;

            let render_size = Size::<_, Logical>::new(size, size)
                .to_f64()
                .to_buffer(scale, Transform::Normal)
                .to_i32_floor::<i32>();
            let pixbuf = gdk_pixbuf::Pixbuf::from_file_at_scale(&icon_info.path, render_size.w, render_size.h, true)
                .inspect_err(|err| tracing::debug!("Failed to load icon at {}:  {err}", icon_info.path.display()))?;

            pixbuf.to_surface(scale)
        }
    }
}
