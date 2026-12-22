//! What Spare asks of Windows: starting with it, shortcuts, and a way
//! through the firewall. On other systems (for trying Spare out) these do
//! nothing.

use std::io;
use std::path::{Path, PathBuf};

/// Passed when started with Windows: stay by the clock.
pub const QUIET: &str = "--quiet";
/// Passed when taking over from another copy: wait for it to close.
pub const TAKE_OVER: &str = "--take-over";
/// Passed to a copy run as administrator: let Spare through the firewall.
pub const ALLOW: &str = "--allow-network";

/// Where the program lives once set up, so it doesn't matter what becomes
/// of the download.
pub fn home() -> Option<PathBuf> {
    if !cfg!(windows) || std::env::var_os("SPARE_HOME").is_some() {
        return None;
    }
    Some(
        dirs::data_local_dir()?
            .join("Programs")
            .join("Spare")
            .join("Spare.exe"),
    )
}

/// True if this is the copy in its home, or there's no such thing here.
pub fn at_home() -> bool {
    let (Some(home), Ok(me)) = (home(), std::env::current_exe()) else {
        return true;
    };
    let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.into());
    real(&home) == real(&me)
}

/// Copies this program to its home, with shortcuts, starting with Windows.
pub fn move_in() -> io::Result<()> {
    let Some(home) = home() else { return Ok(()) };
    if !at_home() {
        if let Some(d) = home.parent() {
            std::fs::create_dir_all(d)?;
        }
        std::fs::copy(std::env::current_exe()?, &home)?;
    }
    imp::start_with_windows(&format!("\"{}\" {QUIET}", home.display()))?;
    #[cfg(windows)]
    for s in shortcuts() {
        // Spare works without them.
        if let Ok(l) = mslnk::ShellLink::new(&home) {
            let _ = l.create_lnk(s);
        }
    }
    Ok(())
}

/// Starts the copy at home, once this one has gone.
pub fn go_home(quiet: bool) -> io::Result<()> {
    let Some(home) = home() else { return Ok(()) };
    let mut c = std::process::Command::new(home);
    c.arg(TAKE_OVER);
    if quiet {
        c.arg(QUIET);
    }
    c.spawn().map(|_| ())
}

/// Takes Spare out of Windows' start-up list, and its shortcuts away.
pub fn move_out() {
    if home().is_none() {
        return;
    }
    let _ = imp::stop_starting();
    for s in shortcuts() {
        let _ = std::fs::remove_file(s);
    }
}

fn shortcuts() -> Vec<PathBuf> {
    let menu = dirs::config_dir().map(|d| {
        d.join("Microsoft/Windows/Start Menu/Programs")
            .join("Spare.lnk")
    });
    dirs::desktop_dir()
        .map(|d| d.join("Spare.lnk"))
        .into_iter()
        .chain(menu)
        .collect()
}

/// Asks Windows, with its own permission box, to let Spare through the
/// firewall. Waits for the answer.
pub fn ask_to_be_let_in() -> Result<(), String> {
    imp::run_as_administrator(ALLOW)
}

/// The firewall rule itself, run as administrator: this program only, and
/// only for computers on the same local network.
pub fn let_in() -> bool {
    let Ok(me) = std::env::current_exe() else {
        return false;
    };
    let program = format!("program={}", me.display());
    // Clears any "no" given to Windows' own question before.
    netsh(&["delete", "rule", "name=all", "dir=in", &program]);
    netsh(&[
        "add",
        "rule",
        "name=Spare",
        "dir=in",
        "action=allow",
        &program,
        "enable=yes",
        "profile=any",
        "remoteip=localsubnet",
    ])
}

fn netsh(args: &[&str]) -> bool {
    let dir = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    let mut c = std::process::Command::new(Path::new(&dir).join("System32").join("netsh.exe"));
    c.args(["advfirewall", "firewall"]).args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(NO_WINDOW);
    }
    c.status().is_ok_and(|s| s.success())
}

/// Shows a folder in Explorer.
pub fn open_folder(p: &Path) {
    let _ = std::fs::create_dir_all(p);
    let opener = if cfg!(windows) {
        "explorer"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(opener).arg(p).spawn();
}

#[cfg(windows)]
mod imp {
    use std::io;

    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        RegDeleteKeyValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, WaitForSingleObject, INFINITE,
    };
    use windows_sys::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    };

    const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const NAME: &str = "Spare";

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn start_with_windows(command: &str) -> io::Result<()> {
        let (key, name, value) = (wide(KEY), wide(NAME), wide(command));
        let r = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                REG_SZ,
                value.as_ptr().cast(),
                (value.len() * 2) as u32,
            )
        };
        if r == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(r as i32))
        }
    }

    pub fn stop_starting() -> io::Result<()> {
        let (key, name) = (wide(KEY), wide(NAME));
        match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) } {
            ERROR_SUCCESS => Ok(()),
            r => Err(io::Error::from_raw_os_error(r as i32)),
        }
    }

    pub fn run_as_administrator(arg: &str) -> Result<(), String> {
        let me = std::env::current_exe().map_err(|e| e.to_string())?;
        let (verb, file, arg) = (wide("runas"), wide(&me.to_string_lossy()), wide(arg));
        unsafe {
            let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
            info.fMask = SEE_MASK_NOCLOSEPROCESS;
            info.lpVerb = verb.as_ptr();
            info.lpFile = file.as_ptr();
            info.lpParameters = arg.as_ptr();
            if ShellExecuteExW(&mut info) == 0 || info.hProcess.is_null() {
                return Err(
                    "Windows needs a Yes there before the main computer can reach this laptop."
                        .into(),
                );
            }
            WaitForSingleObject(info.hProcess, INFINITE);
            let mut code = 1u32;
            GetExitCodeProcess(info.hProcess, &mut code);
            CloseHandle(info.hProcess);
            if code == 0 {
                Ok(())
            } else {
                Err("Windows' firewall wouldn't take the change. If another security program is installed, let Spare through there.".into())
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn start_with_windows(_: &str) -> std::io::Result<()> {
        Ok(())
    }

    pub fn stop_starting() -> std::io::Result<()> {
        Ok(())
    }

    pub fn run_as_administrator(_: &str) -> Result<(), String> {
        Ok(())
    }
}
