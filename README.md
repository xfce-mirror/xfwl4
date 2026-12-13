[![License](https://img.shields.io/badge/License-GPL%20v3-blue.svg)](https://gitlab.xfce.org/xfce/xfwl4/-/blob/master/LICENSE)

# xfwl4

xfwl4 is Xfce's Wayland compositor.

It is currently heavily under development.  While most xfwm4 (and other
desktop environment) features are implemented, some things are not
implemented yet, and I'm sure there are bugs in what's there.

----

### Homepage

[xfwl4 documentation](https://docs.xfce.org/xfce/xfwl4/start)

### Changelog

See [NEWS](https://gitlab.xfce.org/xfce/xfwl4/-/blob/master/NEWS) for
details on changes and fixes made in the current release.

### Source Code Repository

[xfwl4 source code](https://gitlab.xfce.org/xfce/xfwl4)

### Download a Release Tarball

[xfwl4 archive](https://archive.xfce.org/src/xfce/xfwl4)
    or
[xfwl4 tags](https://gitlab.xfce.org/xfce/xfwl4/-/tags)

### Prerequisites

xfwl4 is written in Rust, targeting compiler version 1.92.0 and above.
If your distro does not provide rustc/cargo packages, or provides
packages that are too old, you can use [rustup](https://rustup.rs/) to
install a current toolchain.

Additionally, you will need the following development packages installed
(names may differ depending on your distro):

* `gettext`
* `libdisplay-info-dev` >= 0.3.0
* `libdrm-dev`
* `libgbm-dev`
* `libgtk-3-dev`
* `libinput-dev` >= 1.28.0
* `libpixman-1-dev`
* `libseat-dev`
* `libudev-dev`
* `libxfce4ui-2-0` >= 4.21.4
* `libxfconf-0-dev` >= 4.21.2
* `libxkbcommon-dev`
* `meson` >= 0.57.0
* `xwayland`

You may not need some of these if you disable some features of the
application.

You will also need these versions of the following Xfce components
installed:

* `xfwm4` (any version)
    * `xfwl4` uses `xfwm4`'s themes and will not start without them.
      You can also use `xfwm4`'s settings dialogs to configure `xfwl4`'s
      window management behavior.
    * Optional: if you'd like the "Workspaces" settings dialog to work,
      you'll need to grab [my `workspaces-dialog-libwindowing` branch of
      xfwm4](https://gitlab.xfce.org/kelnos/xfwm4/-/tree/workspaces-dialog-libwindowing?ref_type=heads).
* `libxfce4windowing` (4.20.7 or newer)
    * Support for a custom protocol around listing and managing other
      apps' windows.  Needed for the panel's tasklist/windowlist and for
      xfdesktop's minimized app icon view.
    * Support for a custom protocol that extends output/monitor
      information.
* `xfce4-settings` (4.21.3 or newer)
    * Wayland-related fixes for Display, Keyboard, and Mouse and
      Touchpad settings.
* `xfdesktop` (4.21.0 or newer)
    * Fixes for the settings dialog while running under Wayland.

If you are using older versions, some functionality may not work, or may
not work properly.

### Installation

The repository makes use of git submodules; make sure you clone with
`--recurse-submodules`, or, if you already have a checkout without the
submodules, run `git submodule update --init`.

From source code repository:

    $ cd xfwl4
    $ meson setup --buildtype=release build
    $ meson compile -C build
    $ meson install -C build

From release tarball:

    $ tar xf xfwl4-<version>.tar.xz
    $ cd xfwl4-<version>
    $ meson setup --buildtype=release build
    $ meson compile -C build
    $ meson install -C build

meson installs to `/usr/local/` by default; pass `--prefix` for
something else.

The default build only builds the `udev` backend, which is suitable to
run as a full session on a TTY or from a display manager.  If you wish
to also build in the nested backends (so you can test xfwl4 inside an
existing X11 or Wayland session), add `-Dbackends=udev,winit,x11`.  The
`winit` backend supports both X11 and Wayland, while the X11 backend
can run with Vulkan rendering.

If you wish to disable XWayland support, build with `-Dxwayland=false`.
Be aware that X11 applications will not be able to run inside xfwl4 if
built that way.

The build system will install a `.desktop` file to register xfwl4 as a
Wayland session (which many display managers should be able to find).
By default, this is installed to the same installation prefix as xfwl4,
but you can change this by passing
`-Dwayland-session-prefix=/some/other/placeIf you wish to disable
XWayland support, build with `-Dxwayland=false`.  Be aware that X11
applications will not be able to run inside xfwl4 if built that way.

The build system will install a `.desktop` file to register xfwl4 as a
Wayland session (which many display managers should be able to find).
By default, this is installed to the same installation prefix as xfwl4,
but you can change this by passing
`-Dwayland-session-prefix=/some/other/place`.

See `meson_options.txt` for a complete list of build configuration.

### Uninstallation

From source code repository or tarball:

    $ ninja uninstall -C build

### Reporting Bugs

Visit the [reporting bugs](https://docs.xfce.org/xfce/xfwl4/bugs) page to
view currently open bug reports and instructions on reporting new bugs or
submitting bugfixes.

If you plan to contribute, read the [contributing
document](CONTRIBUTING.md) first.

### Development

If you are just doing development or testing, you can use the regular
`cargo` commands (`cargo build`, `cargo test`, `cargo run`) directly to
build, test, and run the project inside the source tree.
