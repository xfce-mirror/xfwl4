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
    env::{self, VarError},
    ffi::OsStr,
    fs,
    io::ErrorKind,
    os::unix::process::CommandExt,
    path::PathBuf,
    process::{Child, Command},
    thread,
    time::{Duration, Instant},
};

use anyhow::Context;
use tracing::warn;
use xfwl4::build_config::{BUILD_BINDIR, BUILD_DATADIR, BUILD_SYSCONFDIR};

use crate::app::mini_dbus::session_bus_running;

/// Initializes some environment variables
///
/// # Safety
///
/// This is only safe if called from a single-threaded environment, or if you can somehow guarantee
/// that no other thread is reading, setting, or removing environment variables.
pub unsafe fn init_environment() -> anyhow::Result<()> {
    // SAFETY: This is safe if the function's safety constraints are met.
    unsafe {
        env::set_var("DESKTOP_SESSION", "xfce");
        env::set_var("XDG_CURRENT_DESKTOP", "XFCE");
        env::set_var("XDG_MENU_PREFIX", "xfce-");
        env::set_var("XDG_SESSION_TYPE", "wayland");
    }

    let home = env::home_dir().context("Unable to determine home directory")?;

    fn set_if_unset<S: AsRef<OsStr>>(varname: &str, val_if_unset: impl FnOnce() -> S) {
        if let Err(VarError::NotPresent) = env::var(varname) {
            let value = val_if_unset();
            // SAFETY: This is safe if the function's safety constraints are met.
            unsafe {
                env::set_var(varname, value);
            }
        }
    }

    set_if_unset("XDG_CONFIG_HOME", || {
        let mut config_home = home.clone();
        config_home.push(".config");
        config_home
    });

    set_if_unset("XDG_CACHE_HOME", || {
        let mut cache_home = home.clone();
        cache_home.push(".cache");
        cache_home
    });

    set_if_unset("XDG_DATA_HOME", || {
        let mut data_home = home.clone();
        data_home.push(".local");
        data_home.push("share");
        data_home
    });

    set_if_unset("XDG_STATE_HOME", || {
        let mut state_home = home.clone();
        state_home.push(".local");
        state_home.push("state");
        state_home
    });

    set_if_unset("XDG_RUNTIME_DIR", || {
        let mut runtime_dir = PathBuf::from("/run/user");
        runtime_dir.push(rustix::process::getuid().as_raw().to_string());

        if !runtime_dir.exists() {
            runtime_dir = glib::user_runtime_dir();
        }

        runtime_dir
    });

    fn reset_var_array(varname: &str, setter: impl FnOnce(Vec<String>) -> Vec<String>) {
        let values = env::var(varname)
            .map(|var| var.split(":").map(ToOwned::to_owned).collect::<Vec<_>>())
            .unwrap_or_default();
        let new_value = setter(values).join(":");
        // SAFETY: This is safe if the function's safety constraints are met.
        unsafe {
            env::set_var(varname, new_value);
        }
    }

    reset_var_array("XDG_CONFIG_DIRS", |mut config_dirs| {
        let sys_config_dir = "/etc/xdg".to_owned();
        if !config_dirs.contains(&sys_config_dir) {
            config_dirs.push(sys_config_dir);
        }

        let sysconfdir_xdg = format!("{BUILD_SYSCONFDIR}/xdg");
        if !config_dirs.contains(&sysconfdir_xdg) {
            config_dirs.insert(0, sysconfdir_xdg);
        }

        config_dirs
    });

    reset_var_array("XDG_DATA_DIRS", |mut data_dirs| {
        let local_sys_data_dir = "/usr/local/share".to_owned();
        if !data_dirs.contains(&local_sys_data_dir) {
            data_dirs.push(local_sys_data_dir);
        }

        let sys_data_dir = "/usr/share".to_owned();
        if !data_dirs.contains(&sys_data_dir) {
            data_dirs.push(sys_data_dir);
        }

        let datadir = BUILD_DATADIR.to_owned();
        if !data_dirs.contains(&datadir) {
            data_dirs.insert(0, datadir);
        }

        let datadir_xfce = format!("{BUILD_DATADIR}/xfce4");
        if !data_dirs.contains(&datadir_xfce) {
            data_dirs.insert(0, datadir_xfce);
        }

        data_dirs
    });

    set_if_unset("GDK_BACKEND", || "wayland,x11");
    set_if_unset("QT_QPA_PLATFORM", || "wayland");
    set_if_unset("CLUTTER_BACKEND", || "gdk");

    let new_xfce4_session_compositor = match env::var("XFCE4_SESSION_COMPOSITOR") {
        Err(_) => Some("xfwl4"),
        Ok(val) => (!val.starts_with("xfwl4") && !val.contains("/xfwl4")).then_some("xfwl4"),
    };
    if let Some(xfce4_session_compositor) = new_xfce4_session_compositor {
        // SAFETY: This is safe if the function's safety constraints are met.
        unsafe {
            env::set_var("XFCE4_SESSION_COMPOSITOR", xfce4_session_compositor);
        }
    }

    Ok(())
}

pub fn run_with_dbus_session_bus<F>(f: F) -> anyhow::Result<()>
where
    F: FnOnce() -> anyhow::Result<()>,
{
    if session_bus_running() {
        f()
    } else {
        let self_exe = std::env::current_exe().unwrap_or_else(|err| {
            tracing::warn!("Unable to determine xfwl4 executable path: {err}");
            let mut self_exe = PathBuf::from(BUILD_BINDIR);
            self_exe.push(env!("CARGO_PKG_NAME"));
            tracing::warn!("Falling back to {}", self_exe.display());
            self_exe
        });

        Err(Command::new("dbus-run-session")
            .arg(self_exe)
            .args(std::env::args_os().skip(1))
            .exec()
            .into())
    }
}

/// Fetch and parse the systemd NOTIFY_FD env var
///
/// This also removes the var from the environment, which we want to do early, before other threads
/// are started.
///
/// # Safety
///
/// This is only safe if called from a single-threaded environment, or if you can somehow guarantee
/// that no other thread is reading, setting, or removing environment variables.
#[cfg(feature = "udev")]
pub unsafe fn extract_notify_fd_from_env() -> anyhow::Result<Option<std::os::fd::RawFd>> {
    use anyhow::anyhow;

    match env::var("NOTIFY_FD") {
        Err(VarError::NotPresent) => Ok(None),
        Err(err) => {
            // SAFETY: This is safe if the function's safety constraints are met.
            unsafe {
                env::remove_var("NOTIFY_FD");
            }
            Err(anyhow!(
                "Unable to notify parent that we have started; env var NOTIFY_FD is not readable: {err}"
            ))
        }
        Ok(notify_fd) => {
            // SAFETY: This is safe if the function's safety constraints are met.
            unsafe {
                env::remove_var("NOTIFY_FD");
            }

            match notify_fd.parse() {
                Err(err) => Err(anyhow!("Failed to parse the value of the NOTIFY_FD env var: {err}")),
                Ok(notify_fd) if notify_fd < 0 => Err(anyhow!("NOTIFY_FD is invalid ({notify_fd})")),
                Ok(notify_fd) => Ok(Some(notify_fd)),
            }
        }
    }
}

// Workaround for https://github.com/canonical/lightdm/issues/63
pub fn wait_for_vt_switch() {
    const ACTIVE_TTY_FILE: &str = "/sys/devices/virtual/tty/tty0/active";
    const MAX_WAIT_TIME: Duration = Duration::from_secs(1);
    const SLEEP_TIME: Duration = Duration::from_millis(10);

    let path = PathBuf::from(ACTIVE_TTY_FILE);

    if let Ok(vt_num) = env::var("XDG_VTNR")
        && let Ok(vt_num) = vt_num.parse::<u32>()
        && path.exists()
    {
        let start = Instant::now();
        while start.elapsed() < MAX_WAIT_TIME {
            if let Ok(active_tty) = fs::read_to_string(&path)
                && active_tty.starts_with("tty")
                && let Ok(active_vt) = active_tty.chars().skip(3).collect::<String>().trim().parse::<u32>()
            {
                if active_vt == vt_num {
                    tracing::debug!("Active VT matches");
                    break;
                } else {
                    tracing::debug!("Active VT is {active_vt}; waiting for {vt_num}",);
                    thread::sleep(SLEEP_TIME);
                }
            } else {
                tracing::debug!("Failed to read from {ACTIVE_TTY_FILE}; continuing anyway");
                break;
            }
        }
    }
}

pub fn import_environment<F>(spawner: F)
where
    F: Fn(&mut Command) -> std::io::Result<Child>,
{
    let env_vars = [
        "DESKTOP_SESSION",
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XDG_CACHE_HOME",
        "XDG_CONFIG_DIRS",
        "XDG_CONFIG_HOME",
        "XDG_CURRENT_DESKTOP",
        "XDG_DATA_DIRS",
        "XDG_DATA_HOME",
        "XDG_MENU_PREFIX",
        "XDG_RUNTIME_DIR",
        "XDG_SESSION_TYPE",
        "XDG_STATE_HOME",
    ];

    maybe_run_command(&spawner, "xdg-user-dirs-update", []);

    let mut args = vec!["--user", "import-environment"];
    args.extend(env_vars.iter());
    maybe_run_command(&spawner, "systemctl", args);

    maybe_run_command(&spawner, "dbus-update-activation-environment", env_vars);
}

#[cfg(feature = "udev")]
pub fn notify_fd(notify_fd: std::os::fd::RawFd) {
    use std::os::fd::BorrowedFd;

    const NOTIFY_READY_DATA: &[u8] = b"READY=1\n";
    const RETRY_ERROR_KINDS: &[ErrorKind] = &[ErrorKind::Interrupted, ErrorKind::WouldBlock];

    if notify_fd >= 0 {
        // SAFETY: No one else is touching this FD, so it will remain open.
        let fd = unsafe { BorrowedFd::borrow_raw(notify_fd) };

        let mut written = 0;
        loop {
            match rustix::io::write(fd, &NOTIFY_READY_DATA[written..]) {
                Ok(new_written) if new_written + written == NOTIFY_READY_DATA.len() => break,
                Ok(new_written) => written += new_written,
                Err(err) if RETRY_ERROR_KINDS.contains(&err.kind()) => (),
                Err(err) => {
                    warn!("Failed to write to notify FD: {err}");
                    break;
                }
            }
        }

        // SAFETY: We can't actually be fully sure that `notify_fd` is valid, but it's at least >= 0,
        // and calling close on an invalid FD actually can't hurt.
        unsafe { rustix::io::close(notify_fd) };
    }
}

fn maybe_run_command<F, I, S>(spawner: &F, command: S, args: I)
where
    F: Fn(&mut Command) -> std::io::Result<Child>,
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let command = command.as_ref();

    let result = spawner(Command::new(command).args(args)).and_then(|mut child| child.wait());
    match result {
        Err(err) if err.kind() != ErrorKind::NotFound => warn!("Failed to run {command:?}: {err}"),
        Ok(status) if !status.success() => warn!("{command:?} exited with failure: {status}"),
        _ => (),
    }
}
