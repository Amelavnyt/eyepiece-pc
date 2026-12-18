//! Windows: the goggles as a second monitor. While a session runs, a virtual display from the
//! Parsec Virtual Display Driver (a signed IddCx driver, installed separately) is plugged in, set
//! to the goggles' mode (1920x1080 at 100 Hz) and captured with Desktop Duplication: windows
//! dragged onto it, or a game started on it, show on the goggles pixel for pixel.
//!
//! Control protocol (nomi-san/parsec-vdd: core/parsec-vdd.h, docs/PARSEC_VDD_RE.md, driver 0.45):
//! IOCTLs on the adapter's device interface, which every user may open. The driver removes a
//! display about a second after the last keep-alive, so a crashed eyepiece-pc leaves none behind.
//! Modes other than its presets (1920x1080 at 24/30/60/144/240 Hz) come from up to five registry
//! slots, read when the adapter starts: writing one needs an administrator, once.

use crate::dxgi::DxgiCapture;
use crate::cursor::CursorMode;
use crate::{Capture, Frame};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::core::{GUID, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::CreateEventW;
use windows::Win32::System::IO::*;

const ADAPTER_INTERFACE: GUID = GUID::from_u128(0x00b41627_04c4_429e_a26e_0265cf50c8fa);
const DISPLAY_CLASS: GUID = GUID::from_u128(0x4d36e968_e325_11ce_bfc1_08002be10318);
const HARDWARE_ID: &str = "root\\parsec\\vda";
/// part of the virtual monitor's device ID ("MONITOR\PSCCDD0\...")
const MONITOR_ID: &str = "PSCCDD0";
const IOCTL_ADD: u32 = 0x0022_E004;
const IOCTL_REMOVE: u32 = 0x0022_A008;
const IOCTL_UPDATE: u32 = 0x0022_A00C;
const IOCTL_VERSION: u32 = 0x0022_E010;
/// the driver drops displays ~1 s after the last keep-alive; its own client pings every 100-200 ms
const KEEPALIVE: Duration = Duration::from_millis(100);
/// ADD and REMOVE are held ~3 s after the previous one (RE doc): a shorter wait loses the request
const ADD_REMOVE_TIMEOUT_MS: u32 = 5000;
const MODES_KEY: &str = "SOFTWARE\\Parsec\\vdd";
const MODE_SLOTS: u32 = 5;
/// what the driver offers at 1920x1080 without a registry slot
const PRESET_HZ: [u32; 5] = [24, 30, 60, 144, 240];

pub const DRIVER_URL: &str = "https://builds.parsec.app/vdd/parsec-vdd-0.45.0.0.exe";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn from_wide(s: &[u16]) -> String {
    let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..end])
}

/// An open handle on the driver's adapter.
struct Device(HANDLE);

// the handle is used with overlapped I/O, one OVERLAPPED per call
unsafe impl Send for Device {}
unsafe impl Sync for Device {}

impl Drop for Device {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

impl Device {
    fn open() -> Result<Device, String> {
        let not_installed = || {
            format!("the Parsec Virtual Display Driver is not installed: install it from {DRIVER_URL} (once, as administrator), then start again")
        };
        unsafe {
            let set = SetupDiGetClassDevsW(Some(&ADAPTER_INTERFACE), PCWSTR::null(), None, DIGCF_PRESENT | DIGCF_DEVICEINTERFACE)
                .map_err(|_| not_installed())?;
            let mut result = Err(not_installed());
            for index in 0.. {
                let mut iface = SP_DEVICE_INTERFACE_DATA { cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32, ..Default::default() };
                if SetupDiEnumDeviceInterfaces(set, None, &ADAPTER_INTERFACE, index, &mut iface).is_err() {
                    break;
                }
                let mut need = 0u32;
                let _ = SetupDiGetDeviceInterfaceDetailW(set, &iface, None, 0, Some(&mut need), None);
                if need == 0 {
                    continue;
                }
                // u64s: the detail structure needs its natural alignment
                let mut buf = vec![0u64; (need as usize).div_ceil(8)];
                let detail = buf.as_mut_ptr().cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
                (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
                if SetupDiGetDeviceInterfaceDetailW(set, &iface, Some(detail), need, None, None).is_err() {
                    continue;
                }
                let path = PCWSTR((*detail).DevicePath.as_ptr());
                match CreateFileW(
                    path,
                    (GENERIC_READ | GENERIC_WRITE).0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    None,
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL | FILE_FLAG_NO_BUFFERING | FILE_FLAG_OVERLAPPED | FILE_FLAG_WRITE_THROUGH,
                    None,
                ) {
                    Ok(handle) => {
                        result = Ok(Device(handle));
                        break;
                    }
                    Err(e) => result = Err(format!("Parsec Virtual Display Driver: cannot open its adapter: {e}")),
                }
            }
            let _ = SetupDiDestroyDeviceInfoList(set);
            result
        }
    }

    /// One IOCTL: 32 input bytes, a DWORD back. The driver always completes asynchronously.
    fn ioctl(&self, code: u32, input: [u8; 32], timeout_ms: u32) -> Result<u32, String> {
        unsafe {
            let event = CreateEventW(None, true, false, PCWSTR::null()).map_err(|e| format!("CreateEvent: {e}"))?;
            let mut ov = OVERLAPPED { hEvent: event, ..Default::default() };
            let mut out = 0u32;
            let mut bytes = 0u32;
            let sent = DeviceIoControl(
                self.0,
                code,
                Some(input.as_ptr().cast()),
                input.len() as u32,
                Some((&mut out as *mut u32).cast()),
                size_of::<u32>() as u32,
                None,
                Some(&mut ov),
            );
            let result = match sent {
                Ok(()) => Ok(()),
                Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {
                    match GetOverlappedResultEx(self.0, &ov, &mut bytes, timeout_ms, false) {
                        Ok(()) => Ok(()),
                        Err(e) => {
                            // `ov` and `out` must outlive the request: cancel it and wait for that
                            let _ = CancelIoEx(self.0, Some(&ov));
                            let _ = GetOverlappedResult(self.0, &ov, &mut bytes, true);
                            Err(e)
                        }
                    }
                }
                Err(e) => Err(e),
            };
            let _ = CloseHandle(event);
            result.map(|()| out).map_err(|e| format!("Parsec Virtual Display Driver (IOCTL {code:#x}): {e}"))
        }
    }

    fn version(&self) -> Result<u32, String> {
        self.ioctl(IOCTL_VERSION, [0; 32], 1000)
    }
    fn add(&self) -> Result<u32, String> {
        self.ioctl(IOCTL_ADD, [0; 32], ADD_REMOVE_TIMEOUT_MS)
    }
    fn remove(&self, index: u32) -> Result<(), String> {
        let mut input = [0u8; 32];
        input[1..5].copy_from_slice(&index.to_le_bytes());
        self.ioctl(IOCTL_REMOVE, input, ADD_REMOVE_TIMEOUT_MS).map(drop)
    }
    fn update(&self) -> Result<(), String> {
        self.ioctl(IOCTL_UPDATE, [0; 32], 1000).map(drop)
    }
}

/// A display path's target: the adapter and the target (monitor connector) on it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Target {
    adapter: (u32, i32),
    id: u32,
}

fn luid(l: LUID) -> (u32, i32) {
    (l.LowPart, l.HighPart)
}

/// Every display path Windows knows (active or not), with the mode table its indices refer to.
fn display_config() -> Result<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>), String> {
    unsafe {
        for _ in 0..4 {
            let (mut np, mut nm) = (0u32, 0u32);
            let r = GetDisplayConfigBufferSizes(QDC_ALL_PATHS, &mut np, &mut nm);
            if r != ERROR_SUCCESS {
                return Err(format!("GetDisplayConfigBufferSizes: {}", r.to_hresult().message()));
            }
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
            let r = QueryDisplayConfig(QDC_ALL_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None);
            if r == ERROR_INSUFFICIENT_BUFFER {
                continue; // a display came or went between the two calls
            }
            if r != ERROR_SUCCESS {
                return Err(format!("QueryDisplayConfig: {}", r.to_hresult().message()));
            }
            paths.truncate(np as usize);
            modes.truncate(nm as usize);
            return Ok((paths, modes));
        }
        Err("QueryDisplayConfig: the display configuration kept changing".into())
    }
}

/// The monitor device path of a target ("\\?\DISPLAY#PSCCDD0#...").
fn monitor_path(adapter: LUID, id: u32) -> String {
    let mut name = DISPLAYCONFIG_TARGET_DEVICE_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
            size: size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
            adapterId: adapter,
            id,
        },
        ..Default::default()
    };
    if unsafe { DisplayConfigGetDeviceInfo(&mut name.header) } != 0 {
        return String::new();
    }
    from_wide(&name.monitorDevicePath)
}

/// The GDI name ("\\.\DISPLAY5") of a path's source.
fn source_gdi_name(adapter: LUID, id: u32) -> Option<String> {
    let mut name = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
            size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
            adapterId: adapter,
            id,
        },
        ..Default::default()
    };
    (unsafe { DisplayConfigGetDeviceInfo(&mut name.header) } == 0).then(|| from_wide(&name.viewGdiDeviceName))
}

fn active(p: &DISPLAYCONFIG_PATH_INFO) -> bool {
    p.flags & DISPLAYCONFIG_PATH_ACTIVE != 0
}

fn target_of(p: &DISPLAYCONFIG_PATH_INFO) -> Target {
    Target { adapter: luid(p.targetInfo.adapterId), id: p.targetInfo.id }
}

/// The Parsec driver's monitors that are plugged in now.
fn virtual_targets() -> Vec<Target> {
    let Ok((paths, _)) = display_config() else { return Vec::new() };
    let mut out: Vec<Target> = Vec::new();
    for p in &paths {
        let t = target_of(p);
        if p.targetInfo.targetAvailable.as_bool()
            && !out.contains(&t)
            && monitor_path(p.targetInfo.adapterId, p.targetInfo.id).to_ascii_uppercase().contains(MONITOR_ID)
        {
            out.push(t);
        }
    }
    out
}

/// Make the target part of the desktop (Windows does not always extend to a new monitor by
/// itself) and return its GDI name. The other displays keep their paths and modes.
fn attach(target: Target) -> Result<String, String> {
    let (paths, modes) = display_config()?;
    if let Some(p) = paths.iter().find(|p| active(p) && target_of(p) == target) {
        return source_gdi_name(p.sourceInfo.adapterId, p.sourceInfo.id).ok_or_else(|| "no GDI name for the virtual display".into());
    }
    let busy: Vec<((u32, i32), u32)> =
        paths.iter().filter(|p| active(p)).map(|p| (luid(p.sourceInfo.adapterId), p.sourceInfo.id)).collect();
    let mut path = *paths
        .iter()
        .find(|p| target_of(p) == target && !busy.contains(&(luid(p.sourceInfo.adapterId), p.sourceInfo.id)))
        .ok_or("no free display source for the virtual display")?;
    path.flags |= DISPLAYCONFIG_PATH_ACTIVE;
    // Windows picks the modes (SDC_ALLOW_CHANGES); set_mode sets the one we want afterwards
    path.sourceInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
    path.targetInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
    let mut config: Vec<DISPLAYCONFIG_PATH_INFO> = paths.iter().filter(|p| active(p)).copied().collect();
    config.push(path);
    let r = unsafe {
        SetDisplayConfig(
            Some(&config),
            Some(&modes),
            SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES | SDC_SAVE_TO_DATABASE,
        )
    };
    if r != 0 {
        return Err(format!("could not add the virtual display to the desktop (SetDisplayConfig {r})"));
    }
    wait_for(Duration::from_secs(5), || {
        let (paths, _) = display_config().ok()?;
        let p = paths.iter().find(|p| active(p) && target_of(p) == target)?;
        source_gdi_name(p.sourceInfo.adapterId, p.sourceInfo.id)
    })
    .ok_or_else(|| "the virtual display did not join the desktop".into())
}

fn devmode() -> DEVMODEW {
    DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() }
}

/// The refresh rates a display offers at width x height.
fn rates(gdi_name: &str, width: u32, height: u32) -> Vec<u32> {
    let name = wide(gdi_name);
    let mut out = Vec::new();
    unsafe {
        for i in 0.. {
            let mut dm = devmode();
            if !EnumDisplaySettingsW(PCWSTR(name.as_ptr()), ENUM_DISPLAY_SETTINGS_MODE(i), &mut dm).as_bool() {
                break;
            }
            if (dm.dmPelsWidth, dm.dmPelsHeight) == (width, height) && !out.contains(&dm.dmDisplayFrequency) {
                out.push(dm.dmDisplayFrequency);
            }
        }
    }
    out.sort_unstable();
    out
}

/// The display's current mode (width, height, hz, position), or None while it is not attached
/// to the desktop.
fn current_mode(gdi_name: &str) -> Option<(u32, u32, u32, POINTL)> {
    let name = wide(gdi_name);
    let mut dm = devmode();
    unsafe {
        (EnumDisplaySettingsW(PCWSTR(name.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm).as_bool() && dm.dmPelsWidth != 0)
            .then_some((dm.dmPelsWidth, dm.dmPelsHeight, dm.dmDisplayFrequency, dm.Anonymous1.Anonymous2.dmPosition))
    }
}

/// Switch a display to width x height at hz, attached to the desktop (right of the others if it
/// was not attached yet).
fn set_mode(gdi_name: &str, width: u32, height: u32, hz: u32) -> Result<(), String> {
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_XVIRTUALSCREEN};
    let name = wide(gdi_name);
    let mut last = DISP_CHANGE_SUCCESSFUL;
    let mut was = None;
    // a display just plugged in is sometimes refused for a moment
    for attempt in 0..10 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(300));
        }
        was = current_mode(gdi_name);
        if was.is_some_and(|(w, h, f, _)| (w, h, f) == (width, height, hz)) {
            return Ok(());
        }
        let position = match was {
            Some((.., position)) => position,
            None => unsafe { POINTL { x: GetSystemMetrics(SM_XVIRTUALSCREEN) + GetSystemMetrics(SM_CXVIRTUALSCREEN), y: 0 } },
        };
        let mut want = devmode();
        want.dmPelsWidth = width;
        want.dmPelsHeight = height;
        want.dmDisplayFrequency = hz;
        want.Anonymous1.Anonymous2.dmPosition = position;
        want.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY | DM_POSITION;
        unsafe {
            // an attached display changes in place; attaching one is refused unless the mode goes
            // to the registry and is applied for all displays at once
            last = if was.is_some() {
                ChangeDisplaySettingsExW(PCWSTR(name.as_ptr()), Some(&want), None, CDS_TYPE(0), None)
            } else {
                DISP_CHANGE_FAILED
            };
            if last != DISP_CHANGE_SUCCESSFUL {
                last = ChangeDisplaySettingsExW(PCWSTR(name.as_ptr()), Some(&want), None, CDS_UPDATEREGISTRY | CDS_NORESET, None);
                if last == DISP_CHANGE_SUCCESSFUL {
                    last = ChangeDisplaySettingsExW(PCWSTR::null(), None, None, CDS_TYPE(0), None);
                }
            }
        }
        if last == DISP_CHANGE_SUCCESSFUL && current_mode(gdi_name).is_some_and(|(w, h, f, _)| (w, h, f) == (width, height, hz)) {
            return Ok(());
        }
    }
    let state = match was {
        Some((w, h, f, p)) => format!("it was at {w}x{h} {f} Hz, at {},{}", p.x, p.y),
        None => "it was not attached to the desktop".into(),
    };
    Err(format!("could not set {gdi_name} to {width}x{height} at {hz} Hz (ChangeDisplaySettingsEx {}; {state})", last.0))
}

/// The DXGI adapter and output index of a GDI display name.
fn dxgi_output(gdi_name: &str) -> Option<(u32, u32)> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        for a in 0.. {
            let Ok(adapter) = factory.EnumAdapters1(a) else { break };
            for o in 0.. {
                let Ok(output) = adapter.EnumOutputs(o) else { break };
                if output.GetDesc().is_ok_and(|d| from_wide(&d.DeviceName).eq_ignore_ascii_case(gdi_name)) {
                    return Some((a, o));
                }
            }
        }
    }
    None
}

fn wait_for<T>(timeout: Duration, mut f: impl FnMut() -> Option<T>) -> Option<T> {
    let end = Instant::now() + timeout;
    loop {
        if let Some(v) = f() {
            return Some(v);
        }
        if Instant::now() >= end {
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Whether width x height at hz needs a registry slot (not one of the driver's presets).
pub fn needs_custom_mode(width: u32, height: u32, hz: u32) -> bool {
    !((width, height) == (1920, 1080) && PRESET_HZ.contains(&hz))
}

fn slot_value(slot: u32, value: &str) -> Option<u32> {
    let key = wide(&format!("{MODES_KEY}\\{slot}"));
    let value = wide(value);
    let mut data = 0u32;
    let mut size = size_of::<u32>() as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(key.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_DWORD | RRF_SUBKEY_WOW6464KEY,
            None,
            Some((&mut data as *mut u32).cast()),
            Some(&mut size),
        )
    };
    (r == ERROR_SUCCESS).then_some(data)
}

/// Whether a registry slot holds width x height at hz (no administrator needed to read).
pub fn custom_mode_registered(width: u32, height: u32, hz: u32) -> bool {
    (0..MODE_SLOTS).any(|s| {
        slot_value(s, "width") == Some(width) && slot_value(s, "height") == Some(height) && slot_value(s, "hz") == Some(hz)
    })
}

/// Write width x height at hz into a free registry slot (the last one if none is free) and
/// restart the adapter so the driver reads it. Needs an administrator.
pub fn register_custom_mode(width: u32, height: u32, hz: u32) -> Result<(), String> {
    if !custom_mode_registered(width, height, hz) {
        let slot = (0..MODE_SLOTS).find(|&s| slot_value(s, "width").is_none()).unwrap_or(MODE_SLOTS - 1);
        let key = wide(&format!("{MODES_KEY}\\{slot}"));
        unsafe {
            let mut hkey = HKEY::default();
            let r = RegCreateKeyExW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(key.as_ptr()),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE | KEY_WOW64_64KEY,
                None,
                &mut hkey,
                None,
            );
            if r != ERROR_SUCCESS {
                return Err(format!("cannot write HKLM\\{MODES_KEY}\\{slot} (run as administrator): {}", r.to_hresult().message()));
            }
            for (name, v) in [("width", width), ("height", height), ("hz", hz)] {
                let name = wide(name);
                let r = RegSetValueExW(hkey, PCWSTR(name.as_ptr()), None, REG_DWORD, Some(&v.to_le_bytes()));
                if r != ERROR_SUCCESS {
                    let _ = RegCloseKey(hkey);
                    return Err(format!("cannot write the display mode: {}", r.to_hresult().message()));
                }
            }
            let _ = RegCloseKey(hkey);
        }
    }
    restart_adapter()
}

/// Restart the driver's adapter (pnputil), so it reads the registry slots again.
fn restart_adapter() -> Result<(), String> {
    let id = adapter_instance_id().ok_or("the Parsec Virtual Display Driver is not installed")?;
    let out = std::process::Command::new("pnputil")
        .args(["/restart-device", &id])
        .output()
        .map_err(|e| format!("pnputil: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "pnputil /restart-device {id} failed ({}): {}; restart Windows instead",
            out.status,
            String::from_utf8_lossy(&out.stdout).trim()
        ));
    }
    Ok(())
}

fn adapter_instance_id() -> Option<String> {
    unsafe {
        let set = SetupDiGetClassDevsW(Some(&DISPLAY_CLASS), PCWSTR::null(), None, DIGCF_PRESENT).ok()?;
        let mut found = None;
        for i in 0.. {
            let mut info = SP_DEVINFO_DATA { cbSize: size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
            if SetupDiEnumDeviceInfo(set, i, &mut info).is_err() {
                break;
            }
            let mut ids = [0u16; 512];
            let bytes = std::slice::from_raw_parts_mut(ids.as_mut_ptr().cast::<u8>(), size_of_val(&ids));
            if SetupDiGetDeviceRegistryPropertyW(set, &info, SPDRP_HARDWAREID, None, Some(bytes), None).is_err() {
                continue;
            }
            // REG_MULTI_SZ: NUL-separated
            let matches = String::from_utf16_lossy(&ids)
                .split('\0')
                .any(|id| id.eq_ignore_ascii_case(HARDWARE_ID));
            if !matches {
                continue;
            }
            let mut instance = [0u16; 512];
            if SetupDiGetDeviceInstanceIdW(set, &info, Some(&mut instance), None).is_ok() {
                found = Some(from_wide(&instance));
                break;
            }
        }
        let _ = SetupDiDestroyDeviceInfoList(set);
        found
    }
}

/// A virtual display, plugged in for as long as this lives.
pub struct VirtualDisplay {
    device: Arc<Device>,
    index: u32,
    stop: Arc<AtomicBool>,
    pinger: Option<JoinHandle<()>>,
    /// GDI name, "\\.\DISPLAY5"
    pub gdi_name: String,
    pub driver_version: u32,
}

impl VirtualDisplay {
    /// Plug in a display and set it to width x height at hz. Fails with what to do when the
    /// driver is missing or the mode is not offered.
    pub fn create(width: u32, height: u32, hz: u32) -> Result<VirtualDisplay, String> {
        let device = Arc::new(Device::open()?);
        let driver_version = device.version()?;
        let before = virtual_targets();
        let stop = Arc::new(AtomicBool::new(false));
        let pinger = {
            let (device, stop) = (device.clone(), stop.clone());
            std::thread::Builder::new()
                .name("vdd-keepalive".into())
                .spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        let _ = device.update();
                        std::thread::sleep(KEEPALIVE);
                    }
                })
                .map_err(|e| format!("keep-alive thread: {e}"))?
        };
        let index = match device.add() {
            Ok(index) => index,
            Err(e) => {
                stop.store(true, Ordering::Relaxed);
                let _ = pinger.join();
                return Err(e);
            }
        };
        // from here on, Drop unplugs it
        let mut display =
            VirtualDisplay { device, index, stop, pinger: Some(pinger), gdi_name: String::new(), driver_version };
        let target = wait_for(Duration::from_secs(10), || virtual_targets().into_iter().find(|t| !before.contains(t)))
            .ok_or("the virtual display did not appear within 10 s")?;
        display.gdi_name = attach(target)?;
        let offered = rates(&display.gdi_name, width, height);
        if !offered.contains(&hz) {
            return Err(if needs_custom_mode(width, height, hz) {
                format!(
                    "the virtual display offers {width}x{height} at {offered:?} Hz, not {hz}: register the mode \
                     (eyepiece-pc --virtual-display-setup, as administrator), then start again"
                )
            } else {
                format!("the virtual display offers {width}x{height} at {offered:?} Hz, not {hz}")
            });
        }
        set_mode(&display.gdi_name, width, height, hz)?;
        Ok(display)
    }
}

impl Drop for VirtualDisplay {
    fn drop(&mut self) {
        // if this fails, the driver still drops the display once the keep-alive stops
        let _ = self.device.remove(self.index);
        self.stop.store(true, Ordering::Relaxed);
        if let Some(pinger) = self.pinger.take() {
            let _ = pinger.join();
        }
    }
}

/// Desktop Duplication of a virtual display that exists while this capture does.
pub struct VirtualCapture {
    // declared first: dropped (duplication released) before the display is unplugged
    inner: DxgiCapture,
    display: VirtualDisplay,
    hz: u32,
    desc: String,
}

impl VirtualCapture {
    pub fn open(width: u32, height: u32, hz: u32, fps: f64, cursor: CursorMode) -> Result<VirtualCapture, String> {
        let display = VirtualDisplay::create(width, height, hz)?;
        // the mode change re-creates the output: find it once DXGI lists it
        let (adapter, output) = wait_for(Duration::from_secs(5), || dxgi_output(&display.gdi_name))
            .ok_or_else(|| format!("DXGI does not list {} yet", display.gdi_name))?;
        let inner = DxgiCapture::open(adapter, output, fps, cursor)?;
        let desc = format!(
            "virtual display {} {width}x{height} at {hz} Hz (Parsec VDD 0.{}; {})",
            display.gdi_name,
            display.driver_version,
            inner.describe()
        );
        Ok(VirtualCapture { inner, display, hz, desc })
    }

    pub fn gdi_name(&self) -> &str {
        &self.display.gdi_name
    }

    /// The display's place on the desktop: x, y, width, height.
    pub fn bounds(&self) -> Option<(i32, i32, u32, u32)> {
        current_mode(&self.display.gdi_name).map(|(w, h, _, p)| (p.x, p.y, w, h))
    }
}

impl Capture for VirtualCapture {
    fn next_frame(&mut self, force: bool) -> Result<Option<Frame>, String> {
        self.inner.next_frame(force)
    }
    fn describe(&self) -> String {
        self.desc.clone()
    }
    fn refresh_hz(&self) -> Option<f64> {
        Some(self.hz as f64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_need_no_registry_slot() {
        assert!(!needs_custom_mode(1920, 1080, 60));
        assert!(!needs_custom_mode(1920, 1080, 144));
        assert!(needs_custom_mode(1920, 1080, 100));
        assert!(needs_custom_mode(1920, 1200, 60));
    }

    #[test]
    fn wide_strings_round_trip() {
        assert_eq!(from_wide(&wide("\\\\.\\DISPLAY5")), "\\\\.\\DISPLAY5");
        assert_eq!(from_wide(&[0x41, 0, 0x42]), "A");
    }
}
