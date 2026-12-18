//! Windows: the virtual display's mode (the `virtual` source, [`eyepiece_capture::vdd`]).
//! 1920x1080 at 100 Hz is not one of the driver's presets: it needs a registry slot, written
//! once by an administrator. A start without it runs `eyepiece-pc --virtual-display-setup`
//! elevated (the UAC prompt) and waits for it.

use crate::session::{PANEL_H, PANEL_W};
use eyepiece_capture::vdd;

/// Register the mode and restart the driver's adapter (needs administrator rights).
pub fn setup(hz: u32) -> Result<(), String> {
    vdd::register_custom_mode(PANEL_W, PANEL_H, hz)
}

/// Make sure the virtual display can run at `hz`: nothing to do for the driver's presets or a
/// registered mode; else register it, asking Windows for administrator rights if needed.
pub fn ensure_mode(hz: u32) -> Result<(), String> {
    if !vdd::needs_custom_mode(PANEL_W, PANEL_H, hz) || vdd::custom_mode_registered(PANEL_W, PANEL_H, hz) {
        return Ok(());
    }
    // already elevated: write it directly
    if setup(hz).is_ok() {
        return Ok(());
    }
    run_elevated(&["--virtual-display-setup", "--fps", &hz.to_string()])?;
    if !vdd::custom_mode_registered(PANEL_W, PANEL_H, hz) {
        return Err(format!(
            "the virtual display's 1920x1080 at {hz} Hz mode is not registered: run eyepiece-pc --virtual-display-setup --fps {hz} as administrator"
        ));
    }
    Ok(())
}

/// Run this executable with `args` as administrator (UAC prompt) and wait for it.
fn run_elevated(args: &[&str]) -> Result<(), String> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
    use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;
    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let exe = std::env::current_exe().map_err(|e| format!("current executable: {e}"))?;
    let file = wide(&exe.to_string_lossy());
    let params = wide(&shlex::try_join(args.iter().copied()).map_err(|e| e.to_string())?);
    let verb = wide("runas");
    unsafe {
        let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
        info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC;
        info.lpVerb = verb.as_ptr();
        info.lpFile = file.as_ptr();
        info.lpParameters = params.as_ptr();
        info.nShow = SW_HIDE;
        if ShellExecuteExW(&mut info) == 0 {
            return Err(format!(
                "administrator rights are needed once to add the virtual display's mode ({})",
                std::io::Error::last_os_error()
            ));
        }
        if info.hProcess.is_null() {
            return Err("the elevated setup did not start".into());
        }
        WaitForSingleObject(info.hProcess, INFINITE);
        let mut code = 1u32;
        GetExitCodeProcess(info.hProcess, &mut code);
        CloseHandle(info.hProcess);
        if code != 0 {
            return Err(format!("the virtual display setup failed (exit code {code}); run eyepiece-pc --virtual-display-setup as administrator to see why"));
        }
    }
    Ok(())
}
